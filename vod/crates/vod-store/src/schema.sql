-- VOD Scout work database: the complete current structure. Change the structure only here;
-- an existing database is brought in step when it opens (see align.rs). A column added later
-- needs a DEFAULT so it can be added to existing rows.

-- Key / value settings that are not interface preferences (download mirror, inference device,
-- thanks rules). Values are JSON.
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- AI services. The sealed key lives with its service, so removing the service removes the key.
CREATE TABLE IF NOT EXISTS ai_services (
    id                 INTEGER PRIMARY KEY,
    name               TEXT NOT NULL,
    provider           TEXT NOT NULL DEFAULT 'custom',
    base_url           TEXT NOT NULL,
    model              TEXT NOT NULL DEFAULT '',
    format             TEXT NOT NULL,
    auth               TEXT NOT NULL DEFAULT 'apiKey',
    region             TEXT NOT NULL DEFAULT '',
    secret             BLOB,
    -- +1 whenever the address, model, protocol or key changes; a send confirmation names one
    revision           INTEGER NOT NULL DEFAULT 1,
    active             INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    confirmed_revision INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS ai_services_one_active ON ai_services (active) WHERE active = 1;

-- Recordings, one row each, matched by file identity (size + content fingerprint), not path.
CREATE TABLE IF NOT EXISTS recordings (
    id                    INTEGER PRIMARY KEY,
    identity              TEXT NOT NULL UNIQUE,
    name                  TEXT NOT NULL,
    duration_ms           INTEGER NOT NULL DEFAULT 0,
    last_path             TEXT NOT NULL DEFAULT '',
    last_used             INTEGER NOT NULL DEFAULT 0,
    -- the subtitle version in use; only the user changes it once one exists
    current_transcript_id INTEGER
);

-- Subtitle versions: imported files and local recognition runs never overwrite each other.
CREATE TABLE IF NOT EXISTS transcripts (
    id           INTEGER PRIMARY KEY,
    recording_id INTEGER NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    source       TEXT NOT NULL,
    label        TEXT NOT NULL,
    model        TEXT NOT NULL DEFAULT '',
    created_at   INTEGER NOT NULL,
    -- how far recognition got, for resuming; an imported file is complete at once
    done_ms      INTEGER NOT NULL DEFAULT 0,
    complete     INTEGER NOT NULL DEFAULT 0 CHECK (complete IN (0, 1))
);
CREATE INDEX IF NOT EXISTS transcripts_recording ON transcripts (recording_id, id);

CREATE TABLE IF NOT EXISTS cues (
    id            INTEGER PRIMARY KEY,
    transcript_id INTEGER NOT NULL REFERENCES transcripts(id) ON DELETE CASCADE,
    start_ms      INTEGER NOT NULL CHECK (start_ms >= 0),
    end_ms        INTEGER NOT NULL CHECK (end_ms > start_ms),
    text          TEXT NOT NULL,
    speaker       TEXT,
    emotion       TEXT,
    event         TEXT
);
CREATE INDEX IF NOT EXISTS cues_time ON cues (transcript_id, start_ms);

-- AI proofreading: a corrected line suggested for a cue of one subtitle version, waiting for the
-- user to accept or ignore it. Accepted ones go into a new version; the old one is never changed.
CREATE TABLE IF NOT EXISTS suggestions (
    id            INTEGER PRIMARY KEY,
    transcript_id INTEGER NOT NULL REFERENCES transcripts(id) ON DELETE CASCADE,
    cue_id        INTEGER NOT NULL REFERENCES cues(id) ON DELETE CASCADE,
    text          TEXT NOT NULL,
    reason        TEXT NOT NULL DEFAULT '',
    state         TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'accepted', 'ignored'))
);
CREATE INDEX IF NOT EXISTS suggestions_transcript ON suggestions (transcript_id, cue_id);

-- The chat log imported for a recording; the same content digest is the same data set.
CREATE TABLE IF NOT EXISTS danmaku_sources (
    recording_id INTEGER PRIMARY KEY REFERENCES recordings(id) ON DELETE CASCADE,
    digest       TEXT NOT NULL,
    path         TEXT NOT NULL,
    -- media time = raw_ms + offset_ms
    offset_ms    INTEGER NOT NULL DEFAULT 0,
    events       INTEGER NOT NULL DEFAULT 0,
    super_chats  INTEGER NOT NULL DEFAULT 0
);

-- Chat events. kind: 0 message, 1 Super Chat, 2 gift, 3 membership. user_key: a stable sender id
-- (uid, or a hash of the name), 0 when anonymous. price in yuan.
CREATE TABLE IF NOT EXISTS danmaku (
    id           INTEGER PRIMARY KEY,
    recording_id INTEGER NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    raw_ms       INTEGER NOT NULL CHECK (raw_ms >= 0),
    kind         INTEGER NOT NULL CHECK (kind BETWEEN 0 AND 3),
    user_key     INTEGER NOT NULL DEFAULT 0,
    user_name    TEXT NOT NULL DEFAULT '',
    text         TEXT NOT NULL,
    price        INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS danmaku_time ON danmaku (recording_id, raw_ms);
CREATE INDEX IF NOT EXISTS danmaku_paid ON danmaku (recording_id, raw_ms) WHERE kind IN (1, 3);

-- Ten-second activity buckets, summed when the chat log is imported.
CREATE TABLE IF NOT EXISTS danmaku_buckets (
    recording_id INTEGER NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    bucket       INTEGER NOT NULL,
    events       INTEGER NOT NULL,
    users        INTEGER NOT NULL,
    super_chats  INTEGER NOT NULL,
    PRIMARY KEY (recording_id, bucket)
) WITHOUT ROWID;

-- Moments worth a look: thanks for a Super Chat / gift / membership, laughter, applause, chat
-- peaks. Found again whenever the subtitles or the chat log change; times are media time.
CREATE TABLE IF NOT EXISTS signals (
    id           INTEGER PRIMARY KEY,
    recording_id INTEGER NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    at_ms        INTEGER NOT NULL,
    end_ms       INTEGER NOT NULL DEFAULT 0,
    kind         TEXT NOT NULL,
    source       TEXT NOT NULL,
    cue_id       INTEGER REFERENCES cues(id) ON DELETE SET NULL,
    danmaku_id   INTEGER REFERENCES danmaku(id) ON DELETE SET NULL,
    strength     REAL NOT NULL DEFAULT 0,
    detail       TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS signals_time ON signals (recording_id, at_ms);

-- Background work (recognition, thanks detection, AI analysis, export). Work still queued or
-- running when the app starts is marked interrupted.
CREATE TABLE IF NOT EXISTS jobs (
    id           INTEGER PRIMARY KEY,
    recording_id INTEGER REFERENCES recordings(id) ON DELETE CASCADE,
    kind         TEXT NOT NULL,
    state        TEXT NOT NULL CHECK (state IN ('queued', 'running', 'done', 'failed', 'cancelled', 'interrupted')),
    progress     REAL NOT NULL DEFAULT 0 CHECK (progress BETWEEN 0 AND 1),
    detail       TEXT NOT NULL DEFAULT '',
    error        TEXT,
    started_at   INTEGER NOT NULL DEFAULT 0,
    finished_at  INTEGER
);
CREATE INDEX IF NOT EXISTS jobs_recording ON jobs (recording_id, kind, id DESC);
