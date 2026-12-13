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
    -- Distinguishes a recreated service when SQLite reuses its row ID.
    incarnation        TEXT NOT NULL DEFAULT '',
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
    current_transcript_id INTEGER,
    -- group mode: how many people stream together (2–8); 0 is a single streamer
    group_speakers        INTEGER NOT NULL DEFAULT 0
);

-- Subtitle versions: imported files and local recognition runs never overwrite each other.
CREATE TABLE IF NOT EXISTS transcripts (
    id           INTEGER PRIMARY KEY,
    recording_id INTEGER NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    source       TEXT NOT NULL,
    label        TEXT NOT NULL,
    model        TEXT NOT NULL DEFAULT '',
    language     TEXT NOT NULL DEFAULT '',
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

-- Externally prepared group subtitles are immutable and never replace ordinary subtitles.
-- Random version IDs travel with a project marker and stay within the JSON safe integer range.
CREATE TABLE IF NOT EXISTS group_versions (
    id             INTEGER PRIMARY KEY,
    recording_id   INTEGER NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    manifest_hash  TEXT NOT NULL,
    label          TEXT NOT NULL,
    source         TEXT NOT NULL,
    created_at     INTEGER NOT NULL,
    cue_count      INTEGER NOT NULL CHECK (cue_count > 0),
    assigned_count INTEGER NOT NULL CHECK (assigned_count BETWEEN 0 AND cue_count),
    speaker_count  INTEGER NOT NULL CHECK (speaker_count BETWEEN 0 AND 8),
    max_cue_ms     INTEGER NOT NULL CHECK (max_cue_ms > 0),
    UNIQUE (recording_id, id),
    UNIQUE (recording_id, manifest_hash)
);

CREATE TABLE IF NOT EXISTS group_current (
    recording_id INTEGER PRIMARY KEY,
    version_id   INTEGER NOT NULL,
    FOREIGN KEY (recording_id, version_id) REFERENCES group_versions(recording_id, id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS group_cues (
    recording_id INTEGER NOT NULL,
    version_id   INTEGER NOT NULL,
    cue_id       INTEGER NOT NULL,
    start_ms     INTEGER NOT NULL CHECK (start_ms >= 0),
    end_ms       INTEGER NOT NULL CHECK (end_ms > start_ms),
    text         TEXT NOT NULL CHECK (length(text) > 0),
    speaker      INTEGER CHECK (speaker BETWEEN 1 AND 8),
    PRIMARY KEY (recording_id, version_id, cue_id),
    FOREIGN KEY (recording_id, version_id) REFERENCES group_versions(recording_id, id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS group_cues_time ON group_cues (recording_id, version_id, start_ms, end_ms, cue_id);

-- Local group recognition is staged independently of the visible subtitle versions.
CREATE TABLE IF NOT EXISTS group_runs (
    recording_id INTEGER NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    run_id INTEGER NOT NULL,
    recipe TEXT NOT NULL,
    text_key TEXT NOT NULL,
    duration_samples INTEGER NOT NULL CHECK (duration_samples > 0),
    attempt INTEGER NOT NULL CHECK (attempt > 0),
    state TEXT NOT NULL CHECK (state IN ('running','cancelled','failed','complete')),
    stage TEXT NOT NULL CHECK (stage IN ('audio','text','diarization','alignment','publish')),
    text_samples INTEGER NOT NULL DEFAULT 0 CHECK (text_samples BETWEEN 0 AND duration_samples),
    text_digest TEXT,
    turns_digest TEXT,
    version_id INTEGER,
    error TEXT,
    updated_ms INTEGER NOT NULL,
    PRIMARY KEY (recording_id, run_id),
    UNIQUE (recording_id, version_id),
    FOREIGN KEY (recording_id, version_id) REFERENCES group_versions(recording_id, id),
    CHECK ((state = 'complete') = (version_id IS NOT NULL))
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS group_runs_recipe ON group_runs(recording_id, recipe, updated_ms);
CREATE INDEX IF NOT EXISTS group_runs_text ON group_runs(recording_id, text_key) WHERE text_digest IS NOT NULL;

CREATE TABLE IF NOT EXISTS group_run_chunks (
    recording_id INTEGER NOT NULL,
    run_id INTEGER NOT NULL,
    start_sample INTEGER NOT NULL CHECK (start_sample >= 0),
    end_sample INTEGER NOT NULL CHECK (end_sample > start_sample),
    skipped_samples INTEGER NOT NULL CHECK (skipped_samples BETWEEN 0 AND end_sample - start_sample),
    attempt INTEGER NOT NULL,
    PRIMARY KEY (recording_id, run_id, start_sample),
    FOREIGN KEY (recording_id, run_id) REFERENCES group_runs(recording_id, run_id) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS group_run_cues (
    recording_id INTEGER NOT NULL,
    run_id INTEGER NOT NULL,
    cue_id INTEGER NOT NULL CHECK (cue_id > 0),
    start_ms INTEGER NOT NULL CHECK (start_ms >= 0),
    end_ms INTEGER NOT NULL CHECK (end_ms > start_ms),
    text TEXT NOT NULL CHECK (length(text) > 0),
    speaker INTEGER CHECK (speaker BETWEEN 1 AND 8),
    PRIMARY KEY (recording_id, run_id, cue_id),
    FOREIGN KEY (recording_id, run_id) REFERENCES group_runs(recording_id, run_id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS group_run_cues_time ON group_run_cues(recording_id, run_id, start_ms, end_ms, cue_id);

CREATE TABLE IF NOT EXISTS group_speakers (
    recording_id INTEGER NOT NULL,
    run_id INTEGER NOT NULL,
    speaker_no INTEGER NOT NULL CHECK (speaker_no BETWEEN 1 AND 8),
    PRIMARY KEY (recording_id, run_id, speaker_no),
    FOREIGN KEY (recording_id, run_id) REFERENCES group_runs(recording_id, run_id) ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS group_turns (
    recording_id INTEGER NOT NULL,
    run_id INTEGER NOT NULL,
    turn_id INTEGER NOT NULL,
    label TEXT NOT NULL,
    start_ms INTEGER NOT NULL CHECK (start_ms >= 0),
    end_ms INTEGER NOT NULL CHECK (end_ms > start_ms),
    speaker INTEGER,
    PRIMARY KEY (recording_id, run_id, turn_id),
    FOREIGN KEY (recording_id, run_id) REFERENCES group_runs(recording_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (recording_id, run_id, speaker) REFERENCES group_speakers(recording_id, run_id, speaker_no)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS group_turns_time ON group_turns(recording_id, run_id, start_ms, end_ms, turn_id);

CREATE TABLE IF NOT EXISTS group_run_attribution (
    recording_id INTEGER NOT NULL,
    run_id INTEGER NOT NULL,
    cue_id INTEGER NOT NULL,
    speaker INTEGER,
    source TEXT NOT NULL CHECK (source IN ('auto','import','unknown')),
    overlap TEXT NOT NULL CHECK (overlap IN ('yes','none','uncertain')),
    PRIMARY KEY (recording_id, run_id, cue_id),
    FOREIGN KEY (recording_id, run_id, cue_id) REFERENCES group_run_cues(recording_id, run_id, cue_id) ON DELETE CASCADE,
    FOREIGN KEY (recording_id, run_id, speaker) REFERENCES group_speakers(recording_id, run_id, speaker_no)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS group_run_current (
    recording_id INTEGER PRIMARY KEY,
    version_id INTEGER NOT NULL,
    FOREIGN KEY (recording_id, version_id) REFERENCES group_runs(recording_id, version_id) ON DELETE CASCADE
);

-- Corrections use the original cue IDs and store only values that differ from the root version.
-- Keeping a separate current pointer lets older applications continue to read and write v1 data.
CREATE TABLE IF NOT EXISTS group_derived_versions (
    id INTEGER PRIMARY KEY CHECK (id BETWEEN 4503599627370497 AND 9007199254740991),
    recording_id INTEGER NOT NULL,
    root_version_id INTEGER NOT NULL,
    parent_derived_id INTEGER,
    label TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'Speaker correction',
    created_at INTEGER NOT NULL,
    assigned_count INTEGER NOT NULL,
    speaker_count INTEGER NOT NULL,
    UNIQUE(recording_id, id),
    UNIQUE(recording_id, root_version_id, id),
    FOREIGN KEY(recording_id, root_version_id) REFERENCES group_versions(recording_id, id) ON DELETE CASCADE,
    FOREIGN KEY(recording_id, root_version_id, parent_derived_id) REFERENCES group_derived_versions(recording_id, root_version_id, id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS group_derived_parent ON group_derived_versions(recording_id, root_version_id, parent_derived_id);

CREATE TABLE IF NOT EXISTS group_cue_edits (
    recording_id INTEGER NOT NULL,
    root_version_id INTEGER NOT NULL,
    version_id INTEGER NOT NULL,
    cue_id INTEGER NOT NULL,
    speaker INTEGER CHECK(speaker BETWEEN 1 AND 8),
    text TEXT,
    PRIMARY KEY(recording_id, root_version_id, version_id, cue_id),
    FOREIGN KEY(recording_id, root_version_id, version_id) REFERENCES group_derived_versions(recording_id, root_version_id, id) ON DELETE CASCADE,
    FOREIGN KEY(recording_id, root_version_id, cue_id) REFERENCES group_cues(recording_id, version_id, cue_id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS group_cue_edits_root_cue ON group_cue_edits(recording_id, root_version_id, cue_id);

CREATE TABLE IF NOT EXISTS group_derived_current (
    recording_id INTEGER PRIMARY KEY,
    version_id INTEGER NOT NULL,
    FOREIGN KEY(recording_id, version_id) REFERENCES group_derived_versions(recording_id, id) ON DELETE CASCADE
);

-- A plan is immutable. A new execution of the same plan claims a fresh generation so a late
-- response can never overwrite results committed by its replacement.
CREATE TABLE IF NOT EXISTS group_analysis_runs (
    id INTEGER PRIMARY KEY CHECK(id BETWEEN 1 AND 4503599627370496),
    recording_id INTEGER NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    version_id INTEGER NOT NULL,
    plan TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation > 0),
    UNIQUE(recording_id, version_id, plan)
);

CREATE TABLE IF NOT EXISTS group_analysis_windows (
    analysis_id INTEGER NOT NULL REFERENCES group_analysis_runs(id) ON DELETE CASCADE,
    window INTEGER NOT NULL CHECK(window >= 0),
    input TEXT NOT NULL,
    output TEXT CHECK(output IS NULL OR length(CAST(output AS BLOB)) <= 65536),
    PRIMARY KEY(analysis_id, window)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS group_proofread_suggestions (
    recording_id INTEGER NOT NULL REFERENCES recordings(id) ON DELETE CASCADE,
    version_id INTEGER NOT NULL,
    cue_id INTEGER NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    original TEXT NOT NULL,
    text TEXT NOT NULL,
    reason TEXT NOT NULL CHECK(reason IN ('typo','homophone','duplicate')),
    state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','accepted','ignored')),
    PRIMARY KEY(recording_id, version_id, cue_id)
) WITHOUT ROWID;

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
