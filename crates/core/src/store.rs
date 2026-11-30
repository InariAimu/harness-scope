use crate::model::*;
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Serialize};
use std::{path::Path, time::Duration};

pub struct Store {
    pub conn: Connection,
}
impl Store {
    pub(crate) fn reader(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        Ok(Self { conn })
    }
    pub fn usage_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT version FROM usage_state WHERE id=1", [], |r| {
                r.get(0)
            })?)
    }
    pub fn schema_version(&self) -> Result<u32> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "page_size", crate::schema_v9::PAGE_SIZE)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; BEGIN IMMEDIATE")?;
        let migration = (|| -> Result<()> {
            let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            anyhow::ensure!(
                version <= 9,
                "Database schema is newer than this application"
            );
            let existing: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table') OR (SELECT page_size FROM pragma_page_size)<>?1",
                [crate::schema_v9::PAGE_SIZE],
                |r| r.get(0),
            )?;
            conn.execute_batch(include_str!("schema.sql"))?;
            if version < 9 {
                crate::schema_v9::migrate(&conn, existing)?;
            }
            crate::query_store::install(&conn, version)?;
            crate::upgrade::install(&conn, version)?;
            crate::schema_v7::migrate(&conn, version)?;
            conn.execute_batch("PRAGMA user_version=9;")?;
            Ok(())
        })();
        if let Err(error) = migration {
            conn.execute_batch("ROLLBACK")?;
            return Err(error);
        }
        conn.execute_batch("COMMIT")?;
        let store = Self { conn };
        if store.meta::<String>("device_id")?.is_none() {
            store.set_meta("device_id", &uuid::Uuid::new_v4().to_string())?
        }
        if store.meta::<String>("server_instance_id")?.is_none() {
            store.set_meta("server_instance_id", &uuid::Uuid::new_v4().to_string())?
        }
        if store.meta::<Config>("config")?.is_none() {
            store.set_meta("config", &Config::default())?
        }
        Ok(store)
    }
    pub fn meta<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let value: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key=?", [key], |r| r.get(0))
            .optional()?;
        value
            .map(|s| serde_json::from_str(&s).context("Invalid stored metadata"))
            .transpose()
    }
    pub fn set_meta<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        self.conn.execute("INSERT INTO meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,serde_json::to_string(value)?])?;
        Ok(())
    }
    pub fn device_id(&self) -> Result<String> {
        Ok(self.meta("device_id")?.unwrap())
    }
    pub fn config(&self) -> Result<Config> {
        Ok(self.meta("config")?.unwrap())
    }
    pub fn prices(&self) -> Result<Vec<Price>> {
        let mut prices = self.meta("prices")?.unwrap_or_else(crate::pricing::builtin);
        crate::pricing::deepseek::install(&mut prices);
        crate::pricing::go_catalog::install(&mut prices, &crate::pricing::go_catalog::load(self)?);
        Ok(prices)
    }
    pub fn pricing_settings(&self) -> Result<PricingSettings> {
        Ok(self
            .meta("pricing_settings")?
            .unwrap_or_else(crate::pricing::deepseek::default_settings))
    }
    pub fn record(&self, id: &str) -> Result<Option<UsageRecord>> {
        let p: Option<String> = self
            .conn
            .query_row(
                "SELECT payload FROM records WHERE device_id=?1 AND id=?2",
                params![self.device_id()?, id],
                |r| r.get(0),
            )
            .optional()?;
        p.map(|p| serde_json::from_str(&p).map_err(Into::into))
            .transpose()
    }
    pub(crate) fn source_path_id(&self, path: &str) -> Result<i64> {
        self.conn
            .prepare_cached(
                "INSERT INTO source_paths(path) VALUES(?) ON CONFLICT(path) DO NOTHING",
            )?
            .execute([path])?;
        Ok(self
            .conn
            .prepare_cached("SELECT id FROM source_paths WHERE path=?")?
            .query_row([path], |r| r.get(0))?)
    }
    /// Call under a transaction when coordinating multiple facts and scan state.
    pub fn upsert(&self, mut record: UsageRecord, source_path: &str) -> Result<bool> {
        if record.deleted {
            self.conn.execute(
                "DELETE FROM record_sources WHERE device_id=?1 AND record_id=?2",
                params![record.device_id, record.id],
            )?;
        } else if record.record_source == "session" {
            self.conn.execute("INSERT OR IGNORE INTO record_sources(device_id,record_id,path_id) VALUES(?1,?2,?3)", params![record.device_id,record.id,self.source_path_id(source_path)?])?;
        }
        if let Some(old) = self.record(&record.id)? {
            record.revision = old.revision;
            if record == old {
                return Ok(false);
            }
            record.revision += 1;
        } else {
            record.revision = 1
        }
        let payload = serde_json::to_string(&record)?;
        self.conn.execute("INSERT INTO records(device_id,id,revision,payload,source_path) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(device_id,id) DO UPDATE SET revision=excluded.revision,payload=excluded.payload,source_path=excluded.source_path",params![record.device_id,record.id,record.revision,payload,source_path])?;
        self.conn.execute("INSERT INTO outbox(id,revision,payload) VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,payload=excluded.payload",params![record.id,record.revision,payload])?;
        self.save_record_timing(&record.device_id, &record.id, record.timing.as_ref())?;
        Ok(true)
    }
    /// Reconcile only a completely read and parsed source. Defer tombstones until
    /// all sources have had a chance to attach their observations (including v6).
    pub(crate) fn reconcile_source(
        &self,
        path: &str,
        active: &std::collections::HashSet<String>,
    ) -> Result<()> {
        let device = self.device_id()?;
        let ids = self
            .conn
            .prepare("SELECT record_id FROM record_sources WHERE device_id=?1 AND path_id=(SELECT id FROM source_paths WHERE path=?2)")?
            .query_map(params![device, path], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for id in ids.into_iter().filter(|id| !active.contains(id)) {
            self.conn.execute(
                "DELETE FROM record_sources WHERE device_id=?1 AND record_id=?2 AND path_id=(SELECT id FROM source_paths WHERE path=?3)",
                params![device, id, path],
            )?;
            self.conn.execute(
                "INSERT OR IGNORE INTO record_retire_candidates VALUES(?1,?2)",
                params![device, id],
            )?;
        }
        Ok(())
    }
    pub(crate) fn retire_unobserved(&self, harness: Option<&str>) -> Result<u64> {
        let rows = self.conn.prepare("SELECT r.payload,r.source_path FROM record_retire_candidates c JOIN records r ON r.device_id=c.device_id AND r.id=c.record_id WHERE (?1 IS NULL OR json_extract(r.payload,'$.harness')=?1)")?
            .query_map([harness], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<Result<Vec<_>,_>>()?;
        let mut updated = 0;
        for (payload, path) in rows {
            let mut record: UsageRecord = serde_json::from_str(&payload)?;
            let observed: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM record_sources WHERE device_id=?1 AND record_id=?2)",
                params![record.device_id, record.id],
                |r| r.get(0),
            )?;
            if !observed && !record.deleted {
                record.deleted = true;
                updated += u64::from(self.upsert(record.clone(), &path)?);
            }
            self.conn.execute(
                "DELETE FROM record_retire_candidates WHERE device_id=?1 AND record_id=?2",
                params![record.device_id, record.id],
            )?;
        }
        Ok(updated)
    }
    pub fn local_records(&self) -> Result<Vec<UsageRecord>> {
        self.read_records("SELECT payload FROM records")
    }
    pub fn save_timing(&self, id: &str, timing: Option<&UsageTiming>) -> Result<()> {
        let device = self.device_id()?;
        self.save_record_timing(&device, id, timing)
    }
    pub(crate) fn save_record_timing(
        &self,
        device: &str,
        id: &str,
        timing: Option<&UsageTiming>,
    ) -> Result<()> {
        if let Some(timing) = timing {
            self.conn.execute("INSERT INTO record_timings(device_id,id,payload) VALUES(?1,?2,?3) ON CONFLICT(device_id,id) DO UPDATE SET payload=excluded.payload WHERE record_timings.payload<>excluded.payload", params![device,id,serde_json::to_string(timing)?])?;
        } else {
            self.conn.execute(
                "DELETE FROM record_timings WHERE device_id=?1 AND id=?2",
                params![device, id],
            )?;
        }
        Ok(())
    }
    pub fn timings(&self) -> Result<std::collections::BTreeMap<(String, String), UsageTiming>> {
        let mut stmt = self
            .conn
            .prepare("SELECT device_id,id,payload FROM record_timings")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(device, id, payload)| Ok(((device, id), serde_json::from_str(&payload)?)))
            .collect()
    }
    fn read_records(&self, sql: &str) -> Result<Vec<UsageRecord>> {
        let mut stmt = self.conn.prepare(sql)?;
        let xs = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        xs.into_iter()
            .map(|p| serde_json::from_str(&p).map_err(Into::into))
            .collect()
    }
    pub fn records(&self, scope: &str) -> Result<Vec<UsageRecord>> {
        let own = self.device_id()?;
        let mut local = self.local_records()?;
        if scope != "local" && scope != own {
            local.extend(
                self.read_records("SELECT payload FROM remote_records")?
                    .into_iter()
                    .filter(|r| r.device_id != own),
            )
        }
        Ok(local
            .into_iter()
            .filter(|r| !r.deleted && (scope == "all" || scope == "local" || r.device_id == scope))
            .collect())
    }
    pub fn pending(&self) -> Result<Vec<UsageRecord>> {
        self.read_records("SELECT payload FROM outbox ORDER BY id LIMIT 200")
    }
    /// Keep unsupported metadata/price revisions queued without starving compatible records.
    pub fn pending_compatible(
        &self,
        claude_metadata: bool,
        request_tariff: bool,
    ) -> Result<Vec<UsageRecord>> {
        self.pending_with_capabilities(claude_metadata, request_tariff, false)
    }
    pub fn pending_with_capabilities(
        &self,
        claude_metadata: bool,
        request_tariff: bool,
        model_usage: bool,
    ) -> Result<Vec<UsageRecord>> {
        self.read_records(&format!("SELECT payload FROM outbox WHERE ({} OR NOT (json_extract(payload,'$.harness')='claude' AND (json_extract(payload,'$.timing') IS NOT NULL OR json_extract(payload,'$.requestMetadata') IS NOT NULL))) AND ({} OR json_extract(payload,'$.cost.snapshot.requestTariff') IS NULL) AND ({} OR json_extract(payload,'$.modelUsage') IS NULL) ORDER BY id LIMIT 200", u8::from(claude_metadata), u8::from(request_tariff),u8::from(model_usage)))
    }
    pub fn pending_model_usage_count(&self) -> Result<u64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM outbox WHERE json_extract(payload,'$.modelUsage') IS NOT NULL",
            [],
            |r| r.get(0),
        )?)
    }
    pub fn pending_request_tariff_count(&self) -> Result<u64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM outbox WHERE json_extract(payload,'$.cost.snapshot.requestTariff') IS NOT NULL", [], |r| r.get(0))?)
    }
    pub fn pending_claude_metadata_count(&self) -> Result<u64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM outbox WHERE json_extract(payload,'$.harness')='claude' AND (json_extract(payload,'$.timing') IS NOT NULL OR json_extract(payload,'$.requestMetadata') IS NOT NULL)", [], |r| r.get(0))?)
    }
    pub fn ack(&self, acks: &[Ack]) -> Result<()> {
        for ack in acks {
            self.conn.execute(
                "DELETE FROM outbox WHERE id=?1 AND revision=?2",
                params![ack.id, ack.revision],
            )?;
        }
        Ok(())
    }
    pub fn pending_count(&self) -> Result<u64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get(0))?)
    }
    pub fn requeue_all(&self) -> Result<()> {
        self.conn.execute("INSERT INTO outbox(id,revision,payload) SELECT id,revision,payload FROM records WHERE device_id=?1 ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,payload=excluded.payload",[self.device_id()?])?;
        Ok(())
    }
    pub fn transaction<T>(&self, run: impl FnOnce() -> Result<T>) -> Result<T> {
        self.conn.execute_batch("SAVEPOINT operation")?;
        match run() {
            Ok(value) => {
                self.conn.execute_batch("RELEASE operation")?;
                Ok(value)
            }
            Err(e) => {
                let _ = self
                    .conn
                    .execute_batch("ROLLBACK TO operation; RELEASE operation");
                Err(e)
            }
        }
    }
}
