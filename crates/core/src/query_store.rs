//! Device-local query projection. Original JSON remains the revision/sync authority.
use crate::{
    model::{RequestMetadata, Tokens, UsageTiming},
    store::Store,
};
use anyhow::Result;
use rusqlite::{params_from_iter, types::Value as SqlValue, Connection};
use serde_json::Value;

pub(crate) const COLUMNS: &str = "origin,device_id,id,harness,provider,model,occurred_at,grain,request_count,input_tokens,output_tokens,cache_read,cache_write,amount_usd,status_code,record_source,legacy_date,legacy_timezone,cost_converted,billing_basis,session_id,cost_method,deleted,request_metadata,model_usage";

pub(crate) fn install(conn: &Connection, old_version: i64) -> Result<()> {
    if old_version < 3 {
        conn.execute_batch("ALTER TABLE usage_index ADD COLUMN request_metadata TEXT;")?;
    }
    if old_version < 8 {
        let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('usage_index') WHERE name='model_usage')", [], |r| r.get(0))?;
        if !exists {
            conn.execute_batch("ALTER TABLE usage_index ADD COLUMN model_usage TEXT;")?;
        }
    }
    install_projections(conn, Some(old_version))
}

pub(crate) fn install_v11(conn: &Connection, backfill_prices: bool) -> Result<()> {
    conn.execute_batch(include_str!("schema_v11.sql"))?;
    // Check both missing keys and NULL-safe equality before dropping the old
    // projection. The enclosing schema transaction rolls back on any error.
    // Keep the v10 read contract for offline tools. Avoid ALTER TABLE RENAME:
    // it reparses unrelated indexes, including optional collations.
    let logical =
        "SELECT origin,device_id,id,harness,provider,model,occurred_at,grain,request_count,
       input_tokens,output_tokens,cache_read,cache_write,amount_usd,status_code,record_source,
       legacy_date,legacy_timezone,cost_converted,billing_basis,
       (SELECT value FROM usage_sessions WHERE id=u.session_key) AS session_id,cost_method,deleted,
       (SELECT value FROM usage_metadata WHERE id=u.metadata_key) AS request_metadata,model_usage,
       cache_write_1h,list_price,reasoning
FROM usage_rows u";
    let fields = format!("{COLUMNS},cache_write_1h,list_price,reasoning");
    let tuple = |alias: &str| {
        fields
            .split(',')
            .map(|f| format!("{alias}.{f}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let matches: bool = conn.query_row(
        &format!(
            "SELECT (SELECT count(*) FROM usage_index)=(SELECT count(*) FROM usage_rows)
         AND NOT EXISTS(SELECT 1 FROM usage_index a LEFT JOIN ({logical}) b
         USING(origin,device_id,id) WHERE ({}) IS NOT ({}))",
            tuple("a"),
            tuple("b")
        ),
        [],
        |r| r.get(0),
    )?;
    anyhow::ensure!(
        matches,
        "Usage projection changed during dictionary migration"
    );
    conn.execute_batch(&format!(
        "DROP TABLE usage_index; CREATE VIEW usage_index AS {logical};"
    ))?;
    conn.execute_batch("
        CREATE INDEX usage_time ON usage_rows(occurred_at DESC) WHERE deleted=0;
        CREATE INDEX usage_local_time ON usage_rows(origin,occurred_at DESC,grain) WHERE deleted=0;
        CREATE INDEX usage_app_time ON usage_rows(harness,occurred_at DESC) WHERE deleted=0;
        CREATE INDEX usage_model_time ON usage_rows(model,occurred_at DESC) WHERE deleted=0;
        CREATE INDEX usage_session ON usage_rows(session_key,harness,occurred_at) WHERE deleted=0;
        CREATE INDEX usage_request_suffix ON usage_rows(substr(device_id||'|'||id,-16)) WHERE deleted=0;
        CREATE INDEX usage_price_candidates ON usage_rows(model,provider,amount_usd)
          WHERE origin='local' AND deleted=0 AND record_source='session' AND cost_method<>'reported';")?;
    if backfill_prices {
        // Only pre-v10 databases have all facts inline.
        for (table, origin) in [("local_facts", "local"), ("mirror_facts", "remote")] {
            conn.execute_batch(&format!("INSERT OR IGNORE INTO list_prices(payload) SELECT DISTINCT {} FROM {table};
                UPDATE usage_rows AS u SET (cache_write_1h,reasoning,list_price)=(SELECT {} FROM {table} f WHERE f.device_id=u.device_id AND f.id=u.id) WHERE origin='{origin}';",price("payload"),extras("f.payload")))?;
        }
    }
    install_projections(conn, None)
}

fn price(p: &str) -> String {
    format!("json_remove(json_extract({p},'$.cost'),'$.amountUsd','$.pricedAt')")
}

fn extras(p: &str) -> String {
    format!("coalesce(json_extract({p},'$.tokens.cacheWrite1h'),0),coalesce(json_extract({p},'$.tokens.reasoning'),0),(SELECT id FROM list_prices WHERE payload={})",price(p))
}

fn install_projections(conn: &Connection, legacy_version: Option<i64>) -> Result<()> {
    let archived = legacy_version.is_none();
    let rebuild = legacy_version.is_some_and(|v| v < 8);
    let target = if archived {
        "usage_rows"
    } else {
        "usage_index"
    };
    for (logical, origin, facts) in [
        ("records", "local", "local_facts"),
        ("remote_records", "remote", "mirror_facts"),
    ] {
        let table = if archived { facts } else { logical };
        let values = |p: &str, device: &str, id: &str| {
            let field = |key: &str, dictionary: &str| {
                let raw = format!("json_extract({p},'$.{key}')");
                if archived {
                    format!("(SELECT id FROM {dictionary} WHERE value={raw})")
                } else {
                    raw
                }
            };
            let session = field("sessionId", "usage_sessions");
            let metadata = field("requestMetadata", "usage_metadata");
            format!("'{origin}',{device},{id},json_extract({p},'$.harness'),json_extract({p},'$.provider'),json_extract({p},'$.model'),json_extract({p},'$.occurredAt'),json_extract({p},'$.grain'),json_extract({p},'$.count'),json_extract({p},'$.tokens.input'),json_extract({p},'$.tokens.output'),json_extract({p},'$.tokens.cacheRead'),json_extract({p},'$.tokens.cacheWrite'),json_extract({p},'$.cost.amountUsd'),json_extract({p},'$.statusCode'),json_extract({p},'$.recordSource'),json_extract({p},'$.legacyDate'),json_extract({p},'$.legacyTimezone'),json_extract({p},'$.cost.conversion.unitsPerUsd') IS NOT NULL,json_extract({p},'$.cost.billingBasis'),{session},json_extract({p},'$.cost.method'),json_extract({p},'$.deleted'),{metadata},json_extract({p},'$.modelUsage')")
        };
        let mut columns = COLUMNS.to_owned();
        let mut new = values("NEW.payload", "NEW.device_id", "NEW.id");
        let mut prep = String::new();
        let mut guard = "";
        if archived {
            columns = columns
                .replace("session_id", "session_key")
                .replace("request_metadata", "metadata_key");
            columns.push_str(",cache_write_1h,reasoning,list_price");
            new.push(',');
            new.push_str(&extras("NEW.payload"));
            prep = format!(
                "INSERT INTO list_prices(payload) VALUES({}) ON CONFLICT(payload) DO NOTHING;
                 INSERT INTO usage_sessions(value) SELECT json_extract(NEW.payload,'$.sessionId')
                   WHERE json_extract(NEW.payload,'$.sessionId') IS NOT NULL ON CONFLICT(value) DO NOTHING;
                 INSERT INTO usage_metadata(value) SELECT json_extract(NEW.payload,'$.requestMetadata')
                   WHERE json_extract(NEW.payload,'$.requestMetadata') IS NOT NULL ON CONFLICT(value) DO NOTHING;",
                price("NEW.payload")
            );
            guard = "WHEN NEW.payload IS NOT NULL";
        }
        for (operation, remove) in [("INSERT", "".to_owned()), ("UPDATE", format!("DELETE FROM {target} WHERE origin='{origin}' AND device_id=OLD.device_id AND id=OLD.id;"))] {
            if rebuild { conn.execute_batch(&format!("DROP TRIGGER IF EXISTS usage_index_{table}_{operation};"))?; }
            conn.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS usage_index_{table}_{operation} AFTER {operation} ON {table} {guard} BEGIN {remove} {prep} INSERT OR REPLACE INTO {target}({columns}) SELECT {new}; UPDATE usage_state SET version=version+1 WHERE id=1; END;"))?;
        }
        conn.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS usage_index_{table}_DELETE AFTER DELETE ON {table} BEGIN DELETE FROM {target} WHERE origin='{origin}' AND device_id=OLD.device_id AND id=OLD.id; UPDATE usage_state SET version=version+1 WHERE id=1; END;"))?;
        if rebuild {
            conn.execute_batch(&format!(
                "INSERT OR REPLACE INTO usage_index({COLUMNS}) SELECT {} FROM {table};",
                values("payload", "device_id", "id")
            ))?;
        }
    }
    if rebuild {
        conn.execute_batch("UPDATE usage_state SET version=version+1 WHERE id=1;")?;
    }
    let timing_table = if archived {
        "timing_rows"
    } else {
        "record_timings"
    };
    for operation in ["INSERT", "UPDATE", "DELETE"] {
        conn.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS usage_timing_{operation} AFTER {operation} ON {timing_table} BEGIN UPDATE usage_state SET version=version+1 WHERE id=1; END;"))?;
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Row {
    pub model_usage: Option<crate::model_usage::ModelUsage>,
    pub request_metadata: Option<RequestMetadata>,
    pub harness: String,
    pub provider: Option<String>,
    pub model: String,
    pub occurred_at: i64,
    pub grain: String,
    pub count: u64,
    pub tokens: Tokens,
    pub amount: Option<String>,
    pub status_code: Option<u16>,
    pub record_source: String,
    pub legacy_date: Option<String>,
    pub legacy_timezone: Option<String>,
    pub converted: bool,
    pub billing_basis: Option<String>,
    pub timing: Option<UsageTiming>,
}
impl Row {
    pub fn provider_name(&self) -> String {
        self.provider
            .clone()
            .unwrap_or_else(|| format!("{} (Session)", self.harness))
    }
}

#[derive(Clone)]
pub(crate) struct Selection {
    pub sql: String,
    pub params: Vec<SqlValue>,
}
impl Selection {
    pub fn new(store: &Store, args: &Value, start: i64, end: i64) -> Result<Self> {
        Self::for_range(store, args, start, end, false)
    }
    pub fn for_range(
        store: &Store,
        args: &Value,
        start: i64,
        end: i64,
        count: bool,
    ) -> Result<Self> {
        let own = store.device_id()?;
        let scope = args["scope"].as_str().unwrap_or("local");
        let mut selection = Self {
            sql: "u.deleted=0 AND u.occurred_at>=? AND u.occurred_at<=?".into(),
            params: vec![start.into(), end.into()],
        };
        if scope == "local" || scope == own {
            selection.sql.push_str(" AND u.origin='local'");
        } else if count
            && scope == "all"
            && !store.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM usage_index WHERE origin='remote' AND device_id=?)",
                [&own],
                |r| r.get::<_, bool>(0),
            )?
        {
            // Both origin ranges are covered by the short origin/time/grain index.
            selection
                .sql
                .push_str(" AND u.origin IN ('local','remote')");
        } else {
            selection
                .sql
                .push_str(" AND (u.origin='local' OR u.device_id<>?)");
            selection.params.push(own.into());
        }
        if scope != "local" && scope != "all" {
            selection.equal("u.device_id", scope);
        }
        let filter = args.get("filters").unwrap_or(args);
        if let Some(app) = filter["appType"].as_str().filter(|s| *s != "all") {
            selection.equal("u.harness", app);
        }
        if let Some(model) = filter["model"].as_str() {
            selection.equal("u.model", model);
        }
        if let Some(provider) = filter["providerName"].as_str() {
            selection.sql.push_str(" AND (u.provider=? OR (u.provider IS NULL AND (u.harness=? OR u.harness||' (Session)'=?)))");
            selection.params.extend([
                provider.to_owned().into(),
                provider.to_owned().into(),
                provider.to_owned().into(),
            ]);
        }
        if let Some(status) = filter["statusCode"].as_u64() {
            if status > u16::MAX as u64 {
                selection.sql.push_str(" AND 0");
            } else {
                selection.sql.push_str(" AND u.status_code=?");
                selection.params.push((status as i64).into());
            }
        }
        if let Some(session) = args["sessionId"].as_str() {
            selection
                .sql
                .push_str(" AND u.session_key=(SELECT id FROM usage_sessions WHERE value=?)");
            selection.params.push(session.to_owned().into());
        }
        if let Some(ids) = filter["sessionIds"].as_array() {
            let ids: Vec<&str> = ids.iter().filter_map(Value::as_str).collect();
            if !ids.is_empty() {
                selection.sql.push_str(
                    " AND u.session_key IN (SELECT id FROM usage_sessions WHERE value IN (",
                );
                for (index, id) in ids.iter().enumerate() {
                    if index > 0 {
                        selection.sql.push(',');
                    }
                    selection.sql.push('?');
                    selection.params.push((*id).to_owned().into());
                }
                selection.sql.push_str("))");
            }
        }
        Ok(selection)
    }
    pub fn equal(&mut self, column: &str, value: &str) {
        self.sql.push_str(&format!(" AND {column}=?"));
        self.params.push(value.to_owned().into());
    }
    pub fn rows(&self, store: &Store, with_timing: bool) -> Result<Vec<Row>> {
        self.select_rows(store, with_timing, false)
    }
    pub fn rows_with_metadata(&self, store: &Store) -> Result<Vec<Row>> {
        self.select_rows(store, false, true)
    }
    fn select_rows(
        &self,
        store: &Store,
        with_timing: bool,
        with_metadata: bool,
    ) -> Result<Vec<Row>> {
        let mut rows = Vec::new();
        self.visit_rows(store, with_timing, with_metadata, |row| {
            rows.push(row);
            Ok(())
        })?;
        Ok(rows)
    }
    pub fn visit_rows(
        &self,
        store: &Store,
        with_timing: bool,
        with_metadata: bool,
        mut visit: impl FnMut(Row) -> Result<()>,
    ) -> Result<()> {
        let join = if with_timing {
            "LEFT JOIN record_timings t ON t.device_id=u.device_id AND t.id=u.id"
        } else {
            ""
        };
        let timing = if with_timing { "t.payload" } else { "NULL" };
        let metadata = if with_metadata {
            "(SELECT value FROM usage_metadata WHERE id=u.metadata_key)"
        } else {
            "NULL"
        };
        let mut stmt = store.conn.prepare_cached(&format!("SELECT u.harness,u.provider,u.model,u.occurred_at,u.grain,u.request_count,u.input_tokens,u.output_tokens,u.cache_read,u.cache_write,u.amount_usd,u.status_code,u.record_source,u.legacy_date,u.legacy_timezone,u.cost_converted,u.billing_basis,{timing},{metadata},u.model_usage FROM usage_rows u {join} WHERE {}", self.sql))?;
        let rows = stmt.query_map(params_from_iter(self.params.iter()), |r| {
            Ok(Row {
                model_usage: None,
                harness: r.get(0)?,
                provider: r.get(1)?,
                model: r.get(2)?,
                occurred_at: r.get(3)?,
                grain: r.get(4)?,
                count: r.get(5)?,
                tokens: Tokens {
                    input: r.get(6)?,
                    output: r.get(7)?,
                    cache_read: r.get(8)?,
                    cache_write: r.get(9)?,
                    ..Default::default()
                },
                amount: r.get(10)?,
                status_code: r.get(11)?,
                record_source: r.get(12)?,
                legacy_date: r.get(13)?,
                legacy_timezone: r.get(14)?,
                converted: r.get(15)?,
                billing_basis: r.get(16)?,
                timing: None,
                request_metadata: None,
            })
            .and_then(|mut row| {
                let measurement: Option<String> = r.get(19)?;
                row.model_usage = measurement
                    .map(|s| serde_json::from_str(&s))
                    .transpose()
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            19,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                let timing: Option<String> = r.get(17)?;
                let metadata: Option<String> = r.get(18)?;
                row.request_metadata = metadata
                    .map(|s| serde_json::from_str(&s))
                    .transpose()
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            18,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                row.timing = timing
                    .map(|s| serde_json::from_str(&s))
                    .transpose()
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            17,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                Ok(row)
            })
        })?;
        for row in rows {
            visit(row?)?;
        }
        Ok(())
    }
}
