//! Bring an existing database in step with `schema.sql`.
//!
//! `schema.sql` is compiled into the program; it is never a file next to the user's database, and
//! installing, upgrading or reinstalling the program never replaces the database. When the
//! database opens, the schema is built in a scratch in-memory database and compared table by table:
//! - a missing table or index is created;
//! - a missing column that has a default (or may be NULL) is added in place;
//! - a column only the database has (written by a newer version, or no longer used) is kept when
//!   new rows may leave it out, so going back to an older version loses nothing;
//! - any other difference in the columns (a changed type, NOT NULL or default, a new NOT NULL
//!   column without default) rebuilds the table, copying the rows through the columns both share. The whole database is
//!   copied next to itself first (`<file>.<time>.bak`), and everything runs in one transaction:
//!   if a row does not fit, nothing changes and opening fails.
//!
//! Tables the schema no longer lists are left alone: dropping data is never automatic.

use rusqlite::{Connection, OptionalExtension};

use crate::SCHEMA;

/// What [`align`] changed, for the log.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Aligned {
    pub created: Vec<String>,
    pub added_columns: Vec<String>,
    pub rebuilt: Vec<String>,
    /// The copy taken before a rebuild.
    pub backup: Option<String>,
}

impl Aligned {
    pub fn is_empty(&self) -> bool {
        self.created.is_empty() && self.added_columns.is_empty() && self.rebuilt.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Column {
    name: String,
    kind: String,
    not_null: bool,
    default: Option<String>,
    pk: i64,
}

impl Column {
    /// New rows may leave it out, so it can be added with `ALTER TABLE … ADD COLUMN` (or kept
    /// when the schema does not know it).
    fn optional(&self) -> bool {
        self.pk == 0 && (!self.not_null || self.default.is_some())
    }
    fn definition(&self) -> String {
        let mut d = format!("\"{}\" {}", self.name, self.kind);
        if self.not_null {
            d.push_str(" NOT NULL");
        }
        if let Some(v) = &self.default {
            d.push_str(" DEFAULT ");
            d.push_str(v);
        }
        d
    }
}

enum Change {
    Create,
    Add(Vec<Column>),
    Rebuild { want: Vec<Column>, have: Vec<Column> },
}

fn columns(conn: &Connection, table: &str) -> rusqlite::Result<Vec<Column>> {
    let mut stmt = conn.prepare("SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1)")?;
    let rows = stmt.query_map([table], |r| Ok(Column { name: r.get(0)?, kind: r.get(1)?, not_null: r.get(2)?, default: r.get(3)?, pk: r.get(4)? }))?;
    rows.collect()
}

/// `(name, table, sql)` of the schema objects of one type, without SQLite's own.
fn objects(conn: &Connection, kind: &str) -> rusqlite::Result<Vec<(String, String, String)>> {
    let mut stmt =
        conn.prepare("SELECT name, tbl_name, sql FROM sqlite_master WHERE type = ?1 AND sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY rowid")?;
    let rows = stmt.query_map([kind], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    rows.collect()
}

fn sql_of(conn: &Connection, kind: &str, name: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT sql FROM sqlite_master WHERE type = ?1 AND name = ?2", [kind, name], |r| r.get(0)).optional()
}

/// What each table needs, without changing anything.
fn plan(reference: &Connection, conn: &Connection) -> rusqlite::Result<Vec<(String, String, Change)>> {
    let mut out = Vec::new();
    for (table, _, sql) in objects(reference, "table")? {
        if sql_of(conn, "table", &table)?.is_none() {
            out.push((table, sql, Change::Create));
            continue;
        }
        let (want, have) = (columns(reference, &table)?, columns(conn, &table)?);
        let missing: Vec<Column> = want.iter().filter(|c| !have.iter().any(|h| h.name == c.name)).cloned().collect();
        let kept = have.iter().all(|h| want.iter().find(|w| w.name == h.name).map_or(h.optional(), |w| w == h));
        if kept && missing.iter().all(Column::optional) {
            if !missing.is_empty() {
                out.push((table, sql, Change::Add(missing)));
            }
        } else {
            out.push((table, sql, Change::Rebuild { want, have }));
        }
    }
    Ok(out)
}

/// Align `conn` with [`SCHEMA`], in one transaction.
pub fn align(conn: &mut Connection) -> rusqlite::Result<Aligned> {
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(SCHEMA)?;
    let steps = plan(&reference, conn)?;
    let mut out = Aligned::default();
    if steps.iter().any(|(_, _, c)| matches!(c, Change::Rebuild { .. })) {
        out.backup = backup(conn)?;
    }
    // a rebuild drops and recreates a table that others reference
    conn.pragma_update(None, "foreign_keys", false)?;
    conn.pragma_update(None, "legacy_alter_table", true)?;
    let tx = conn.transaction()?;
    for (table, sql, change) in steps {
        match change {
            Change::Create => {
                tx.execute_batch(&sql)?;
                out.created.push(table);
            }
            Change::Add(missing) => {
                for c in missing {
                    tx.execute_batch(&format!("ALTER TABLE \"{table}\" ADD COLUMN {}", c.definition()))?;
                    out.added_columns.push(format!("{table}.{}", c.name));
                }
            }
            Change::Rebuild { want, have } => {
                rebuild(&tx, &table, &sql, &want, &have)?;
                out.rebuilt.push(table);
            }
        }
    }
    align_indexes(&reference, &tx)?;
    // Older builds could leave an unfinished transcript in use. Preserve its resume data.
    tx.execute(
        "UPDATE recordings SET current_transcript_id = (SELECT max(id) FROM transcripts WHERE recording_id = recordings.id AND complete = 1)
         WHERE current_transcript_id IN (SELECT id FROM transcripts WHERE complete = 0)",
        [],
    )?;
    tx.commit()?;
    conn.pragma_update(None, "legacy_alter_table", false)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    Ok(out)
}

/// Copy a database file next to itself before a rebuild. Nothing to copy for one in memory.
fn backup(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let Some(path) = conn.path().filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    let copy = format!("{path}.{}.bak", crate::now_ms());
    conn.execute("VACUUM INTO ?1", [&copy])?;
    Ok(Some(copy))
}

fn rebuild(tx: &Connection, table: &str, sql: &str, want: &[Column], have: &[Column]) -> rusqlite::Result<()> {
    let old = format!("_old_{table}");
    tx.execute_batch(&format!("DROP TABLE IF EXISTS \"{old}\"; ALTER TABLE \"{table}\" RENAME TO \"{old}\";"))?;
    tx.execute_batch(sql)?;
    let shared: Vec<String> = want.iter().filter(|c| have.iter().any(|h| h.name == c.name)).map(|c| format!("\"{}\"", c.name)).collect();
    if !shared.is_empty() {
        let list = shared.join(", ");
        tx.execute_batch(&format!("INSERT INTO \"{table}\" ({list}) SELECT {list} FROM \"{old}\""))?;
    }
    tx.execute_batch(&format!("DROP TABLE \"{old}\""))
}

fn align_indexes(reference: &Connection, tx: &Connection) -> rusqlite::Result<()> {
    let want = objects(reference, "index")?;
    for (name, _, sql) in &want {
        match sql_of(tx, "index", name)? {
            Some(have) if have == *sql => {}
            Some(_) => tx.execute_batch(&format!("DROP INDEX \"{name}\"; {sql}"))?,
            None => tx.execute_batch(sql)?,
        }
    }
    let tables: Vec<String> = objects(reference, "table")?.into_iter().map(|(name, _, _)| name).collect();
    for (name, table, _) in objects(tx, "index")? {
        if tables.contains(&table) && !want.iter().any(|(w, _, _)| *w == name) {
            tx.execute_batch(&format!("DROP INDEX \"{name}\""))?;
        }
    }
    Ok(())
}
