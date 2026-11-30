-- Physical facts have exactly one authoritative payload: inline or a checked archive slot.
CREATE TABLE archive_chunks(
 id INTEGER PRIMARY KEY, origin TEXT NOT NULL, day TEXT NOT NULL, version INTEGER NOT NULL CHECK(version=1),
 row_count INTEGER NOT NULL CHECK(row_count BETWEEN 1 AND 256), raw_bytes INTEGER NOT NULL,
 digest BLOB NOT NULL CHECK(length(digest)=32), data BLOB NOT NULL
);
CREATE TABLE local_facts(
 device_id TEXT NOT NULL,id TEXT NOT NULL,revision INTEGER NOT NULL,payload TEXT,
 caps INTEGER NOT NULL DEFAULT 0, path_id INTEGER NOT NULL REFERENCES source_paths(id),chunk_id INTEGER REFERENCES archive_chunks(id),slot INTEGER,
 occurred_at INTEGER GENERATED ALWAYS AS (json_extract(payload,'$.occurredAt')) VIRTUAL,
 PRIMARY KEY(device_id,id),CHECK((payload IS NOT NULL AND chunk_id IS NULL AND slot IS NULL)
 OR (payload IS NULL AND chunk_id IS NOT NULL AND slot IS NOT NULL AND slot BETWEEN 0 AND 255))
);
CREATE TABLE mirror_facts(
 device_id TEXT NOT NULL,id TEXT NOT NULL,revision INTEGER NOT NULL,payload TEXT,
 chunk_id INTEGER REFERENCES archive_chunks(id),slot INTEGER,
 occurred_at INTEGER GENERATED ALWAYS AS (json_extract(payload,'$.occurredAt')) VIRTUAL,
 PRIMARY KEY(device_id,id),CHECK((payload IS NOT NULL AND chunk_id IS NULL AND slot IS NULL)
 OR (payload IS NULL AND chunk_id IS NOT NULL AND slot IS NOT NULL AND slot BETWEEN 0 AND 255))
);
INSERT OR IGNORE INTO source_paths(path) SELECT DISTINCT source_path FROM records;
INSERT INTO local_facts(device_id,id,revision,payload,caps,path_id)
 SELECT r.device_id,r.id,r.revision,r.payload,usage_caps(r.payload),p.id FROM records r JOIN source_paths p ON p.path=r.source_path;
INSERT INTO mirror_facts(device_id,id,revision,payload) SELECT device_id,id,revision,payload FROM remote_records;
CREATE INDEX local_archive_age ON local_facts(occurred_at) WHERE payload IS NOT NULL;
CREATE INDEX mirror_archive_age ON mirror_facts(occurred_at) WHERE payload IS NOT NULL;
CREATE INDEX local_chunk ON local_facts(chunk_id) WHERE chunk_id IS NOT NULL;
CREATE INDEX mirror_chunk ON mirror_facts(chunk_id) WHERE chunk_id IS NOT NULL;
CREATE INDEX local_path ON local_facts(path_id);

CREATE TABLE pending_usage(id TEXT PRIMARY KEY,revision INTEGER NOT NULL,caps INTEGER NOT NULL,fallback TEXT);
INSERT INTO pending_usage SELECT o.id,o.revision,usage_caps(o.payload),
 CASE WHEN o.payload=r.payload AND o.revision=r.revision THEN NULL ELSE o.payload END
 FROM outbox o LEFT JOIN records r ON r.device_id=(SELECT json_extract(value,'$') FROM meta WHERE key='device_id') AND r.id=o.id;

CREATE TABLE timing_names(id INTEGER PRIMARY KEY,name TEXT UNIQUE NOT NULL);
CREATE TABLE timing_rows(device_id TEXT NOT NULL,id TEXT NOT NULL,duration_ms INTEGER,first_ms INTEGER,
 duration_source INTEGER REFERENCES timing_names(id), first_source INTEGER REFERENCES timing_names(id), extra TEXT,
 PRIMARY KEY(device_id,id)) WITHOUT ROWID;
CREATE TEMP TABLE old_timings AS SELECT device_id,id,payload FROM record_timings;
DROP TABLE record_timings;
DROP TRIGGER IF EXISTS usage_timing_INSERT;
DROP TRIGGER IF EXISTS usage_timing_UPDATE;
DROP TRIGGER IF EXISTS usage_timing_DELETE;
CREATE VIEW record_timings AS SELECT t.device_id,t.id,coalesce(t.extra,json_object('durationMs',t.duration_ms,'firstTokenMs',t.first_ms,
 'durationSource',(SELECT name FROM timing_names WHERE id=t.duration_source),
 'firstTokenSource',(SELECT name FROM timing_names WHERE id=t.first_source))) AS payload FROM timing_rows t;
CREATE TRIGGER timing_insert INSTEAD OF INSERT ON record_timings BEGIN
 INSERT OR IGNORE INTO timing_names(name) SELECT json_extract(NEW.payload,'$.durationSource') WHERE json_valid(NEW.payload);
 INSERT OR IGNORE INTO timing_names(name) SELECT json_extract(NEW.payload,'$.firstTokenSource') WHERE json_valid(NEW.payload);
 INSERT INTO timing_rows SELECT NEW.device_id,NEW.id,
 CASE WHEN json_valid(NEW.payload) THEN json_extract(NEW.payload,'$.durationMs') END,
 CASE WHEN json_valid(NEW.payload) THEN json_extract(NEW.payload,'$.firstTokenMs') END,
 (SELECT id FROM timing_names WHERE name=CASE WHEN json_valid(NEW.payload) THEN json_extract(NEW.payload,'$.durationSource') END),
 (SELECT id FROM timing_names WHERE name=CASE WHEN json_valid(NEW.payload) THEN json_extract(NEW.payload,'$.firstTokenSource') END),
 CASE WHEN timing_is_standard(NEW.payload)=0 THEN NEW.payload END
 WHERE true ON CONFLICT(device_id,id) DO UPDATE SET duration_ms=excluded.duration_ms, first_ms=excluded.first_ms,
 duration_source=excluded.duration_source,first_source=excluded.first_source,extra=excluded.extra
 WHERE (duration_ms,first_ms,duration_source,first_source,extra) IS NOT
 (excluded.duration_ms,excluded.first_ms,excluded.duration_source,excluded.first_source,excluded.extra);
END;
CREATE TRIGGER timing_delete INSTEAD OF DELETE ON record_timings BEGIN DELETE FROM timing_rows WHERE device_id=OLD.device_id AND id=OLD.id; END;
INSERT INTO record_timings SELECT device_id,id,payload FROM old_timings;
DROP TABLE old_timings;

ALTER TABLE usage_index ADD COLUMN cache_write_1h INTEGER NOT NULL DEFAULT 0;
CREATE TABLE list_prices(id INTEGER PRIMARY KEY, payload TEXT UNIQUE NOT NULL);
ALTER TABLE usage_index ADD COLUMN list_price INTEGER REFERENCES list_prices(id);
ALTER TABLE usage_index ADD COLUMN reasoning INTEGER NOT NULL DEFAULT 0;
DROP TABLE outbox;
DROP TABLE records;
DROP TABLE remote_records;
CREATE VIEW records AS SELECT r.device_id,r.id,r.revision,
 coalesce(r.payload,archive_payload(c.data,c.digest,c.raw_bytes,c.row_count,r.slot,r.device_id,r.id,r.revision)) AS payload,
 p.path AS source_path FROM local_facts r JOIN source_paths p ON p.id=r.path_id LEFT JOIN archive_chunks c ON c.id=r.chunk_id AND c.origin='local';
CREATE VIEW remote_records AS SELECT r.device_id,r.id,r.revision,
 coalesce(r.payload,archive_payload(c.data,c.digest,c.raw_bytes,c.row_count,r.slot,r.device_id,r.id,r.revision)) AS payload
 FROM mirror_facts r LEFT JOIN archive_chunks c ON c.id=r.chunk_id AND c.origin='remote';
-- Keep resolution correlated to the selected page; materializing the facts view
-- for a LEFT JOIN would unpack the entire local history before every upload.
CREATE VIEW outbox AS SELECT q.id,q.revision,coalesce(q.fallback,(
 SELECT r.payload FROM records r WHERE r.device_id=(SELECT json_extract(value,'$') FROM meta WHERE key='device_id')
 AND r.id=q.id AND r.revision=q.revision)) AS payload FROM pending_usage q;
CREATE TRIGGER outbox_delete INSTEAD OF DELETE ON outbox BEGIN DELETE FROM pending_usage WHERE id=OLD.id; END;
CREATE TRIGGER records_delete INSTEAD OF DELETE ON records BEGIN DELETE FROM local_facts WHERE device_id=OLD.device_id AND id=OLD.id; END;
CREATE TRIGGER mirror_delete INSTEAD OF DELETE ON remote_records BEGIN DELETE FROM mirror_facts WHERE device_id=OLD.device_id AND id=OLD.id; END;
CREATE TRIGGER mirror_insert INSTEAD OF INSERT ON remote_records BEGIN
 INSERT INTO mirror_facts(device_id,id,revision,payload) VALUES(NEW.device_id,NEW.id,NEW.revision,NEW.payload);
END;
DROP INDEX IF EXISTS usage_time;
DROP INDEX IF EXISTS usage_local_time;
DROP INDEX IF EXISTS usage_app_time;
DROP INDEX IF EXISTS usage_provider_time;
DROP INDEX IF EXISTS usage_model_time;
DROP INDEX IF EXISTS usage_request;
CREATE INDEX usage_time ON usage_index(occurred_at DESC) WHERE deleted=0;
CREATE INDEX usage_local_time ON usage_index(origin,occurred_at DESC,grain) WHERE deleted=0;
CREATE INDEX usage_app_time ON usage_index(harness,occurred_at DESC) WHERE deleted=0;
CREATE INDEX usage_model_time ON usage_index(model,occurred_at DESC) WHERE deleted=0;
CREATE INDEX usage_request_suffix ON usage_index(substr(device_id||'|'||id,-16)) WHERE deleted=0;

CREATE INDEX account_archive_age ON provider_account_observations(observed_at_ms) WHERE typeof(payload)='text';
CREATE INDEX subscription_archive_age ON subscription_observations(CASE WHEN typeof(payload)='text' THEN json_extract(payload,'$.observedAtMs') END) WHERE typeof(payload)='text';
