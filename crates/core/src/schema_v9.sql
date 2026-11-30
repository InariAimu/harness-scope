CREATE TABLE IF NOT EXISTS source_paths(id INTEGER PRIMARY KEY,path TEXT NOT NULL UNIQUE);
CREATE TABLE IF NOT EXISTS record_sources(
    device_id TEXT NOT NULL,record_id TEXT NOT NULL,path_id INTEGER NOT NULL REFERENCES source_paths(id),
    PRIMARY KEY(device_id,record_id,path_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS record_sources_path ON record_sources(path_id,device_id);
CREATE TABLE IF NOT EXISTS codex_event_sources(
    event_id TEXT NOT NULL,path_id INTEGER NOT NULL REFERENCES source_paths(id),
    PRIMARY KEY(event_id,path_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS codex_event_sources_path ON codex_event_sources(path_id);
CREATE TABLE IF NOT EXISTS record_timings(
    device_id TEXT NOT NULL,id TEXT NOT NULL,payload TEXT NOT NULL,PRIMARY KEY(device_id,id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS codex_event_bindings(
    event_id TEXT PRIMARY KEY,record_id TEXT NOT NULL UNIQUE
) WITHOUT ROWID;
