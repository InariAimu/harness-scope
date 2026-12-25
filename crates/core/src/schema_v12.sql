-- Server only. The explicit INTEGER PRIMARY KEY survives VACUUM and revisions.
CREATE TABLE server_facts(
    rid INTEGER PRIMARY KEY, device_id TEXT NOT NULL, id TEXT NOT NULL,
    revision INTEGER NOT NULL, occurred_at INTEGER NOT NULL, payload TEXT,
    chunk_id INTEGER REFERENCES archive_chunks(id), slot INTEGER,
    UNIQUE(device_id,id),
    CHECK((payload IS NOT NULL AND chunk_id IS NULL AND slot IS NULL)
       OR (payload IS NULL AND chunk_id IS NOT NULL AND slot IS NOT NULL AND slot BETWEEN 0 AND 255))
);
INSERT INTO server_facts(rid,device_id,id,revision,occurred_at,payload)
SELECT rowid,device_id,id,revision,json_extract(payload,'$.occurredAt'),payload FROM server_records;

-- Do not silently discard an orphan or reset the high-water mark of an empty queue.
CREATE TEMP TABLE v12_changes(seq INTEGER PRIMARY KEY,rid INTEGER NOT NULL UNIQUE);
INSERT INTO v12_changes SELECT c.seq,f.rid FROM server_changes c
    LEFT JOIN server_facts f USING(device_id,id);
CREATE TEMP TABLE v12_sequence AS SELECT seq FROM sqlite_sequence WHERE name='server_changes';
DROP TABLE server_changes;
CREATE TABLE server_changes(
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    rid INTEGER NOT NULL UNIQUE REFERENCES server_facts(rid)
);
INSERT INTO server_changes SELECT seq,rid FROM v12_changes ORDER BY seq;
INSERT INTO sqlite_sequence(name,seq) SELECT 'server_changes',seq FROM v12_sequence
    WHERE NOT EXISTS(SELECT 1 FROM sqlite_sequence WHERE name='server_changes');
UPDATE sqlite_sequence SET seq=max(seq,coalesce((SELECT seq FROM v12_sequence),0))
    WHERE name='server_changes';
DELETE FROM sqlite_sequence WHERE name='server_changes' AND seq=0 AND NOT EXISTS(SELECT 1 FROM v12_sequence);
DROP TABLE v12_changes;
DROP TABLE v12_sequence;

DROP TABLE server_records;
CREATE INDEX server_archive_age ON server_facts(occurred_at) WHERE payload IS NOT NULL;
CREATE INDEX server_chunk ON server_facts(chunk_id) WHERE chunk_id IS NOT NULL;
CREATE INDEX display_usage_time ON server_facts(occurred_at);
CREATE VIEW server_records AS
    SELECT f.device_id,f.id,f.revision,
        coalesce(f.payload,archive_payload(c.data,c.digest,c.raw_bytes,c.row_count,
            f.slot,f.device_id,f.id,f.revision)) AS payload,f.rid,f.occurred_at
    FROM server_facts f LEFT JOIN archive_chunks c ON c.id=f.chunk_id AND c.origin='server';
