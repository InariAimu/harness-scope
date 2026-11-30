//! Persistent read checkpoints, separate from committed usage facts.
use crate::harness::{files, HarnessAdapter};
use crate::{harness::TimelineIndex, store::Store};
use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::SystemTime,
};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    edges: String,
}
impl FileStamp {
    fn read(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let m = file.metadata()?;
        // Guard against edge rewrites and replacements on filesystems with coarse
        // timestamps. Size is essential on Windows while a writer holds a log open.
        let mut edges = Vec::with_capacity(8192);
        (&mut file).take(4096).read_to_end(&mut edges)?;
        if m.len() > 4096 {
            file.seek(SeekFrom::Start(m.len().saturating_sub(4096)))?;
            file.take(4096).read_to_end(&mut edges)?;
        }
        Ok(Self {
            len: m.len(),
            modified: m.modified()?,
            created: m.created().ok(),
            edges: files::hash(&edges),
        })
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Stamp {
    file: FileStamp,
    wal: Option<FileStamp>,
}
impl Stamp {
    pub fn read(path: &Path) -> Result<Self> {
        let wal = path.with_file_name(format!(
            "{}-wal",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        Ok(Self {
            file: FileStamp::read(path)?,
            wal: if wal.exists() {
                Some(FileStamp::read(&wal)?)
            } else {
                None
            },
        })
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Checkpoint {
    stamp: Stamp,
    version: String,
    pub fingerprint: String,
    pub context_id: Option<String>,
    pub parent: Option<String>,
    #[serde(default)]
    pub deferred: Option<Deferred>,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Deferred {
    pub fingerprint: String,
    pub diagnostics: Vec<String>,
}
impl Checkpoint {
    pub fn matches(&self, stamp: &Stamp, adapter: &dyn HarnessAdapter) -> bool {
        self.stamp == *stamp && self.version == Self::version(adapter)
    }
    fn version(adapter: &dyn HarnessAdapter) -> String {
        format!(
            "{}:{}",
            adapter.usage_reader_version(),
            adapter.descriptor().parser_version
        )
    }
    pub fn new(
        stamp: Stamp,
        adapter: &dyn HarnessAdapter,
        fingerprint: String,
        events: &[Value],
    ) -> Self {
        Self {
            stamp,
            version: Self::version(adapter),
            fingerprint,
            context_id: adapter.context_id(events),
            parent: adapter.parent_context(events),
            deferred: None,
        }
    }
}

pub(crate) fn save_context(store: &Store, id: &str, events: &[Value]) -> Result<()> {
    let payload = serde_json::to_string(events)?;
    store.conn.execute(
        "INSERT INTO usage_contexts(id,fingerprint,payload) VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET fingerprint=excluded.fingerprint,payload=excluded.payload",
        params![id, files::hash(payload.as_bytes()), crate::cache_payload::compress(payload.as_bytes())?],
    )?;
    Ok(())
}

// The original migration left its source in meta even after setting the flag.
// Check it once on desktop open, before starting any background readers.
pub(crate) fn prepare_contexts(store: &Store) -> Result<()> {
    let legacy: bool = store.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM meta WHERE key='usage_timelines')",
        [],
        |r| r.get(0),
    )?;
    if legacy
        && !store
            .meta::<bool>("usage_timelines_conflicts_preserved")?
            .unwrap_or(false)
    {
        if let Err(error) = reconcile_legacy_contexts(store) {
            // Keep the database readable. An unfinished initial migration will
            // also surface the error at scan time, before any imports.
            eprintln!("Legacy timeline migration deferred: {error:#}");
        }
    }
    Ok(())
}

pub(crate) const COMPACT_CONTEXTS: &str = "usage_contexts_compaction_pending";

pub(crate) fn migrate_contexts(store: &Store) -> Result<()> {
    if store
        .meta::<bool>("usage_contexts_migrated")?
        .unwrap_or(false)
    {
        return Ok(());
    }
    reconcile_legacy_contexts(store)
}

fn reconcile_legacy_contexts(store: &Store) -> Result<()> {
    store.transaction(|| {
        let kind: Option<String> = store.conn.query_row(
            "SELECT json_type(value) FROM meta WHERE key='usage_timelines'", [], |r| r.get(0)
        ).optional()?;
        if let Some(kind) = kind {
            anyhow::ensure!(kind == "object", "Expected a legacy timeline map");
            let mut remaining = TimelineIndex::new();
            let mut covered = 0;
            // Read one session at a time; most migrated arrays compare byte for
            // byte and need no JSON object allocation in Rust.
            let mut source = store.conn.prepare("SELECT j.key,j.value,j.type FROM meta m,json_each(m.value) j WHERE m.key='usage_timelines'")?;
            let mut rows = source.query([])?;
            let mut lookup = store.conn.prepare("SELECT payload FROM usage_contexts WHERE id=?1")?;
            while let Some(row) = rows.next()? {
                anyhow::ensure!(row.get::<_, String>(2)? == "array", "Expected timeline events");
                let id: String = row.get(0)?;
                let old: String = row.get(1)?;
                let current = lookup.query_row([&id], |r| r.get::<_, crate::cache_payload::Payload>(0)).optional()?.map(|p| p.0);
                if current.as_deref() != Some(old.as_str()) {
                    let events: Vec<Value> = serde_json::from_str(&old)?;
                    if let Some(payload) = current {
                        // Rescans may append to or replace the current baseline.
                        if !serde_json::from_str::<Vec<Value>>(&payload)?.starts_with(&events) {
                            remaining.insert(id, events);
                            continue;
                        }
                    } else {
                        save_context(store, &id, &events)?;
                    }
                }
                covered += 1;
            }
            drop(rows);
            if remaining.is_empty() {
                store.conn.execute("DELETE FROM meta WHERE key='usage_timelines'", [])?;
            } else if covered > 0 {
                store.set_meta("usage_timelines", &remaining)?;
            }
            if !remaining.is_empty() {
                store.set_meta("usage_timelines_conflicts_preserved", &true)?;
            }
            if covered > 0 {
                let free: u64 = store.conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
                if free > 0 {
                    store.set_meta(COMPACT_CONTEXTS, &true)?;
                }
            }
        }
        if !store.meta::<bool>("usage_contexts_migrated")?.unwrap_or(false) {
            store.set_meta("usage_contexts_migrated", &true)?;
        }
        Ok(())
    })
}
