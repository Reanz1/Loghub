-- Schema version 1. Applied when PRAGMA user_version = 0; sets it to 1.
--
-- Integer mappings (stable; never renumber):
--   log_lines.level:  0 error, 1 warn, 2 info, 3 debug, 4 unknown
--   log_lines.stream: 0 stdout, 1 stderr, 2 journal, 3 file
--   metric_*.origin:  0 collector, 1 proxmox
--   metric_*.owner_kind: 'host' (owner_id = hosts.id) or 'source' (owner_id = sources.id)

CREATE TABLE hosts (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN ('qemu', 'lxc', 'standalone')),
    proxmox_node  TEXT,
    proxmox_vmid  INTEGER,
    status        TEXT NOT NULL DEFAULT 'unknown',
    color_tag     TEXT,
    UNIQUE (proxmox_node, proxmox_vmid)
);

CREATE TABLE collectors (
    id            TEXT PRIMARY KEY,
    host_id       TEXT NOT NULL REFERENCES hosts(id),
    token_hash    BLOB NOT NULL UNIQUE,
    created_ms    INTEGER NOT NULL,
    last_seen_ms  INTEGER,
    version       TEXT,
    cipher        TEXT
);

CREATE TABLE sources (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    host_id             TEXT NOT NULL REFERENCES hosts(id),
    key                 TEXT NOT NULL,
    name                TEXT NOT NULL,
    kind                TEXT NOT NULL,
    stack               TEXT,
    logs_available      INTEGER NOT NULL,
    unavailable_reason  TEXT,
    state               TEXT NOT NULL,
    UNIQUE (host_id, key)
);

CREATE TABLE log_lines (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id  INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    ts_ms      INTEGER NOT NULL,
    level      INTEGER NOT NULL,
    stream     INTEGER NOT NULL,
    text       TEXT NOT NULL
);
CREATE INDEX idx_log_lines_source_id ON log_lines (source_id, id);

CREATE TABLE metric_latest (
    owner_kind      TEXT NOT NULL CHECK (owner_kind IN ('host', 'source')),
    owner_id        TEXT NOT NULL,
    origin          INTEGER NOT NULL,
    ts_ms           INTEGER NOT NULL,
    cpu_pct         REAL NOT NULL,
    mem_pct         REAL NOT NULL,
    cpu_docker_pct  REAL,
    PRIMARY KEY (owner_kind, owner_id, origin)
);

CREATE TABLE metric_samples (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_kind       TEXT NOT NULL CHECK (owner_kind IN ('host', 'source')),
    owner_id         TEXT NOT NULL,
    origin           INTEGER NOT NULL,
    ts_ms            INTEGER NOT NULL,
    cpu_pct          REAL NOT NULL,
    mem_pct          REAL NOT NULL,
    cpu_docker_pct   REAL,
    mem_used_bytes   INTEGER NOT NULL,
    mem_total_bytes  INTEGER NOT NULL
);
CREATE INDEX idx_metric_samples_owner_ts ON metric_samples (owner_kind, owner_id, ts_ms);

CREATE TABLE settings (
    key        TEXT PRIMARY KEY,
    value_json TEXT NOT NULL
);

CREATE TABLE admin (
    id             INTEGER PRIMARY KEY CHECK (id = 1),
    username       TEXT NOT NULL,
    password_hash  TEXT NOT NULL
);

CREATE TABLE sessions (
    id_hash       BLOB PRIMARY KEY,
    csrf          TEXT NOT NULL,
    created_ms    INTEGER NOT NULL,
    expires_ms    INTEGER NOT NULL,
    last_seen_ms  INTEGER NOT NULL
);
