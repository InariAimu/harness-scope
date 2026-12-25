-- Copy the projection itself. Archived facts have NULL payloads and must never
-- be used to rebuild this table. Do not fire usage/version triggers on copy.
DROP TRIGGER IF EXISTS usage_index_local_facts_INSERT;
DROP TRIGGER IF EXISTS usage_index_local_facts_UPDATE;
DROP TRIGGER IF EXISTS usage_index_local_facts_DELETE;
DROP TRIGGER IF EXISTS usage_index_mirror_facts_INSERT;
DROP TRIGGER IF EXISTS usage_index_mirror_facts_UPDATE;
DROP TRIGGER IF EXISTS usage_index_mirror_facts_DELETE;

CREATE TABLE usage_sessions(id INTEGER PRIMARY KEY, value TEXT NOT NULL UNIQUE);
CREATE TABLE usage_metadata(id INTEGER PRIMARY KEY, value TEXT NOT NULL UNIQUE);
INSERT INTO usage_sessions(value) SELECT DISTINCT session_id FROM usage_index WHERE session_id IS NOT NULL;
INSERT INTO usage_metadata(value) SELECT DISTINCT request_metadata FROM usage_index WHERE request_metadata IS NOT NULL;

CREATE TABLE usage_rows(
    origin TEXT NOT NULL, device_id TEXT NOT NULL, id TEXT NOT NULL,
    harness TEXT NOT NULL, provider TEXT, model TEXT NOT NULL, occurred_at INTEGER NOT NULL,
    grain TEXT NOT NULL, request_count INTEGER NOT NULL, input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL, cache_read INTEGER NOT NULL, cache_write INTEGER NOT NULL,
    amount_usd TEXT, status_code INTEGER, record_source TEXT NOT NULL, legacy_date TEXT,
    legacy_timezone TEXT, cost_converted INTEGER NOT NULL, billing_basis TEXT,
    session_key INTEGER REFERENCES usage_sessions(id), cost_method TEXT NOT NULL, deleted INTEGER NOT NULL,
    metadata_key INTEGER REFERENCES usage_metadata(id), model_usage TEXT,
    cache_write_1h INTEGER NOT NULL DEFAULT 0, list_price INTEGER REFERENCES list_prices(id),
    reasoning INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(origin,device_id,id)
);
INSERT INTO usage_rows
SELECT origin,device_id,id,harness,provider,model,occurred_at,grain,request_count,
       input_tokens,output_tokens,cache_read,cache_write,amount_usd,status_code,record_source,
       legacy_date,legacy_timezone,cost_converted,billing_basis,
       (SELECT id FROM usage_sessions WHERE value=u.session_id),cost_method,deleted,
       (SELECT id FROM usage_metadata WHERE value=u.request_metadata),model_usage,
       cache_write_1h,list_price,reasoning
FROM usage_index u;
