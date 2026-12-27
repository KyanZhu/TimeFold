PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS folders (
    id           INTEGER PRIMARY KEY,
    path         TEXT    NOT NULL UNIQUE,
    display_name TEXT    NOT NULL,
    config_json  TEXT    NOT NULL,
    active       INTEGER NOT NULL DEFAULT 1,
    created_at   INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS files (
    id            INTEGER PRIMARY KEY,
    folder_id     INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    rel_path      TEXT    NOT NULL,
    is_binary     INTEGER NOT NULL DEFAULT 0,
    current_hash  TEXT,
    last_modified INTEGER NOT NULL,
    UNIQUE(folder_id, rel_path)
);

CREATE TABLE IF NOT EXISTS snapshots (
    id           INTEGER PRIMARY KEY,
    file_id      INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    content_hash TEXT    NOT NULL,
    size_bytes   INTEGER NOT NULL,
    delta_bytes  INTEGER NOT NULL,
    source       TEXT    NOT NULL,
    created_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_snapshots_file_created
    ON snapshots(file_id, created_at DESC);

CREATE TABLE IF NOT EXISTS rename_events (
    id          INTEGER PRIMARY KEY,
    file_id     INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    old_rel_path TEXT   NOT NULL,
    new_rel_path TEXT   NOT NULL,
    at          INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS cas_refs (
    content_hash TEXT    PRIMARY KEY,
    size_bytes   INTEGER NOT NULL,
    ref_count    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS app_settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- File deletion can also cascade from a folder removal. Release each pin
-- exactly once, in the same statement as the deletion.
CREATE INDEX IF NOT EXISTS idx_snapshot_hash ON snapshots(content_hash);
CREATE TRIGGER IF NOT EXISTS unpin_snapshot AFTER DELETE ON snapshots BEGIN
    UPDATE cas_refs SET ref_count = MAX(0, ref_count - 1) WHERE content_hash = OLD.content_hash;
END;

-- Only committed scans create points. Never infer membership from files,
-- rename_events or per-file snapshots, which have different lifetimes.
CREATE TABLE IF NOT EXISTS folder_points (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    source TEXT NOT NULL,
    manifest TEXT NOT NULL,
    checksum TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_folder_points ON folder_points(folder_id, id DESC);

-- Editable metadata stays outside the immutable manifest checksum.
CREATE TABLE IF NOT EXISTS folder_point_notes (
    point_id INTEGER PRIMARY KEY REFERENCES folder_points(id) ON DELETE CASCADE,
    note TEXT NOT NULL
);

-- One pin per distinct object in a point, even when multiple paths share it.
CREATE TABLE IF NOT EXISTS point_objects (
    point_id INTEGER NOT NULL REFERENCES folder_points(id) ON DELETE CASCADE,
    content_hash TEXT NOT NULL REFERENCES cas_refs(content_hash),
    PRIMARY KEY (point_id, content_hash)
);
CREATE INDEX IF NOT EXISTS idx_point_objects ON point_objects(content_hash);
CREATE TRIGGER IF NOT EXISTS pin_point AFTER INSERT ON point_objects BEGIN
    UPDATE cas_refs SET ref_count = ref_count + 1 WHERE content_hash = NEW.content_hash;
END;
CREATE TRIGGER IF NOT EXISTS unpin_point AFTER DELETE ON point_objects BEGIN
    UPDATE cas_refs SET ref_count = MAX(0, ref_count - 1) WHERE content_hash = OLD.content_hash;
END;
