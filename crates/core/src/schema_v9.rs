//! Repack local storage inside the schema transaction. Install projection
//! triggers after the timing table is copied so its version stays unchanged.
use crate::store::Store;
use anyhow::{ensure, Result};
use rusqlite::Connection;

const PENDING: &str = "storage_v9_compaction_pending";
pub(crate) const PAGE_SIZE: i64 = 16384;

pub(crate) fn migrate(conn: &Connection, existing: bool) -> Result<()> {
    let mut legacy = Vec::new();
    for table in [
        "record_sources",
        "codex_event_sources",
        "record_timings",
        "codex_event_bindings",
    ] {
        let old: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=? AND wr=0)", [table], |r| r.get(0))?;
        if old {
            conn.execute_batch(&format!("ALTER TABLE {table} RENAME TO {table}_v8"))?;
            legacy.push(table);
        }
    }
    if legacy.contains(&"record_sources") {
        conn.execute_batch("DROP INDEX IF EXISTS record_sources_path")?;
    }
    conn.execute_batch(include_str!("schema_v9.sql"))?;
    for table in legacy {
        let sql = match table {
            "record_sources" | "codex_event_sources" => {
                let keys = if table == "record_sources" {
                    "device_id,record_id"
                } else {
                    "event_id"
                };
                format!("INSERT INTO source_paths(path) SELECT DISTINCT source_path FROM {table}_v8 WHERE true ON CONFLICT(path) DO NOTHING;
                         INSERT INTO {table}({keys},path_id) SELECT {keys},(SELECT id FROM source_paths WHERE path=source_path) FROM {table}_v8;")
            }
            _ => format!("INSERT INTO {table} SELECT * FROM {table}_v8;"),
        };
        conn.execute_batch(&sql)?;
        conn.execute_batch(&format!("DROP TABLE {table}_v8"))?;
    }
    crate::cache_payload::migrate(conn)?;
    if existing {
        conn.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES(?,'true')",
            [PENDING],
        )?;
    }
    Ok(())
}

pub(crate) fn compact(store: &Store, desktop: bool, force: bool) -> Result<()> {
    let storage = store.meta::<bool>(PENDING)?.unwrap_or(false);
    let timelines = desktop
        && store
            .meta::<bool>(crate::scan_cache::COMPACT_CONTEXTS)?
            .unwrap_or(false);
    if !force && !storage && !timelines {
        return Ok(());
    }
    let conn = &store.conn;
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let result = if page_size == PAGE_SIZE {
        conn.execute_batch("VACUUM").map_err(Into::into)
    } else {
        // Retain the exclusive file lock between DELETE, VACUUM and the switch
        // back to WAL. Otherwise a new reader could prevent WAL restoration.
        conn.execute_batch("PRAGMA locking_mode=EXCLUSIVE")?;
        let change = (|| -> Result<()> {
            let mode: String = conn.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
            ensure!(
                mode == "delete",
                "Could not acquire exclusive migration window"
            );
            conn.pragma_update(None, "page_size", PAGE_SIZE)?;
            conn.execute_batch("VACUUM")?;
            let actual: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
            ensure!(actual == PAGE_SIZE, "Page size is still {actual}");
            Ok(())
        })();
        // In rollback mode NORMAL releases the lock on the next database access.
        // Request it before entering WAL so future query readers can connect.
        conn.execute_batch("PRAGMA locking_mode=NORMAL")?;
        let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        ensure!(mode == "wal", "Could not restore WAL after compaction");
        change
    };
    if let Err(error) = result {
        if force {
            return Err(error);
        }
        eprintln!("Database compaction deferred until reopen: {error:#}");
    } else {
        conn.execute(
            "DELETE FROM meta WHERE key=?1 OR (key=?2 AND ?3)",
            rusqlite::params![PENDING, crate::scan_cache::COMPACT_CONTEXTS, desktop],
        )?;
    }
    Ok(())
}
