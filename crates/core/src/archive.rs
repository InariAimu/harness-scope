//! Lossless, per-database calendar-day archives. The protocol still reads full records.
use crate::{cache_payload, model::UsageTiming, store::Store};
use anyhow::{ensure, Context, Result};
use chrono::{Days, TimeZone, Utc};
use chrono_tz::Tz;
use rusqlite::{functions::FunctionFlags, params, Connection};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::ops::Range;

// Today and the preceding 13 dates stay inline in the database's fixed zone.
const HOT_DAYS: u64 = 14;
const BLOCK_ROWS: usize = 256;
const BLOCK_BYTES: usize = 1024 * 1024;

struct Block {
    data: Vec<u8>,
    rows: Vec<Range<usize>>,
}
impl Block {
    fn decode(frame: &[u8], digest: &[u8], size: usize, count: usize) -> Result<Self> {
        ensure!((1..=BLOCK_ROWS).contains(&count), "Invalid archive count");
        let data = zstd::bulk::decompress(frame, size)?;
        ensure!(
            data.len() == size && Sha256::digest(&data).as_slice() == digest,
            "Archive checksum mismatch"
        );
        let mut rows = Vec::with_capacity(count);
        let mut pos = 0;
        while pos < size {
            let prefix = data.get(pos..pos + 4).context("Truncated archive length")?;
            let len = u32::from_le_bytes(prefix.try_into()?) as usize;
            pos += 4;
            let end = pos.checked_add(len).context("Archive length overflow")?;
            ensure!(end <= size && rows.len() < count, "Invalid archive frame");
            rows.push(pos..end);
            pos = end;
        }
        ensure!(rows.len() == count, "Archive count mismatch");
        Ok(Self { data, rows })
    }
    fn payload(&self, slot: usize, device: &str, id: &str, revision: i64) -> Result<&str> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Identity {
            device_id: String,
            id: String,
            revision: i64,
        }
        let raw = &self.data[self.rows.get(slot).context("Invalid archive slot")?.clone()];
        let key: Identity = serde_json::from_slice(raw)?;
        ensure!(
            key.device_id == device && key.id == id && key.revision == revision,
            "Archive identity mismatch"
        );
        Ok(std::str::from_utf8(raw)?)
    }
}
fn sql_error(e: anyhow::Error) -> rusqlite::Error {
    rusqlite::Error::UserFunctionError(e.into())
}

pub(crate) fn register(conn: &Connection) -> Result<()> {
    register_for_role(conn, false)
}

pub(crate) fn register_for_role(conn: &Connection, server: bool) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("usage_caps", 1, flags, |c| {
        let v: serde_json::Value =
            serde_json::from_slice(c.get_raw(0).as_bytes()?).map_err(|e| sql_error(e.into()))?;
        Ok(i64::from(
            v["harness"] == "claude" && (!v["timing"].is_null() || !v["requestMetadata"].is_null()),
        ) | (i64::from(!v["cost"]["snapshot"]["requestTariff"].is_null()) << 1)
            | (i64::from(!v["modelUsage"].is_null()) << 2))
    })?;
    conn.create_scalar_function("timing_is_standard", 1, flags, |c| {
        let bytes = c.get_raw(0).as_bytes()?;
        let v = serde_json::from_slice::<serde_json::Value>(bytes).ok();
        let typed = serde_json::from_slice::<UsageTiming>(bytes)
            .ok()
            .and_then(|t| serde_json::to_value(t).ok());
        Ok(typed.is_some() && typed == v)
    })?;
    conn.create_scalar_function("observation_text", 1, flags, |c| {
        Ok(c.get::<cache_payload::Payload>(0)?.0)
    })?;
    // Sequence order interleaves devices and days. Keep a small LRU only on the
    // sync connection. Desktop and display readers retain a single block.
    let capacity = if server { 32 } else { 1 };
    let cache =
        std::cell::RefCell::new(std::collections::VecDeque::<(Vec<u8>, Vec<u8>, Block)>::new());
    conn.create_scalar_function("archive_payload", 8, flags, move |c| {
        let frame = c.get_raw(0).as_blob()?;
        let digest = c.get_raw(1).as_blob()?;
        let size = c.get::<usize>(2)?;
        let count = c.get::<usize>(3)?;
        let read = |block: &Block| -> rusqlite::Result<String> {
            block
                .payload(
                    c.get(4)?,
                    c.get_raw(5).as_str()?,
                    c.get_raw(6).as_str()?,
                    c.get(7)?,
                )
                .map(str::to_owned)
                .map_err(sql_error)
        };
        let mut cached = cache.borrow_mut();
        // Match the frame as well as the digest so a damaged/replaced block
        // cannot inherit a prior successful verification.
        if let Some(index) = cached.iter().position(|(f, d, b)| {
            d == digest && f == frame && b.data.len() == size && b.rows.len() == count
        }) {
            if index != 0 {
                let entry = cached.remove(index).unwrap();
                cached.push_front(entry);
            }
        } else {
            let block = Block::decode(frame, digest, size, count).map_err(sql_error)?;
            let mut bytes = frame.len()
                + size
                + cached
                    .iter()
                    .map(|(f, _, b)| f.len() + b.data.len())
                    .sum::<usize>();
            while cached.len() >= capacity || bytes > 16 * BLOCK_BYTES {
                let Some((f, _, b)) = cached.pop_back() else {
                    // Serve an oversized individual record without retaining it.
                    return read(&block);
                };
                bytes -= f.len() + b.data.len();
            }
            cached.push_front((frame.to_vec(), digest.to_vec(), block));
        }
        read(&cached[0].2)
    })?;
    Ok(())
}

fn archive_facts(store: &Store, table: &str, origin: &str, zone: Tz, cutoff: i64) -> Result<bool> {
    let mut stmt=store.conn.prepare_cached(&format!("SELECT device_id,id,revision,payload,occurred_at FROM {table} WHERE payload IS NOT NULL AND occurred_at<? ORDER BY occurred_at LIMIT {BLOCK_ROWS}"))?;
    let mut cursor = stmt.query([cutoff])?;
    let mut day = None;
    let mut raw = Vec::new();
    let mut keys = Vec::new();
    while let Some(row) = cursor.next()? {
        let date = zone
            .timestamp_opt(row.get(4)?, 0)
            .single()
            .context("Invalid fact timestamp")?
            .date_naive();
        let json = row.get_ref(3)?.as_str()?;
        if day.is_some_and(|d| d != date)
            || (!keys.is_empty() && raw.len() + 4 + json.len() > BLOCK_BYTES)
        {
            break;
        }
        day = Some(date);
        raw.extend(u32::try_from(json.len())?.to_le_bytes());
        raw.extend(json.as_bytes());
        keys.push((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
        ));
    }
    drop(cursor);
    let Some(day) = day else { return Ok(false) };
    let digest = Sha256::digest(&raw);
    let frame = cache_payload::compress(&raw)?;
    let block = Block::decode(&frame, &digest, raw.len(), keys.len())?;
    ensure!(block.data == raw, "Archive round-trip mismatch");
    store.conn.execute("INSERT INTO archive_chunks(origin,day,version,row_count,raw_bytes,digest,data) VALUES(?,?,1,?,?,?,?)",params![origin,day.to_string(),keys.len(),raw.len(),digest.as_slice(),frame])?;
    let chunk = store.conn.last_insert_rowid();
    let mut update=store.conn.prepare_cached(&format!("UPDATE {table} SET payload=NULL,chunk_id=?1,slot=?2 WHERE device_id=?3 AND id=?4 AND revision=?5 AND payload=?6"))?;
    for (slot, (device, id, revision)) in keys.iter().enumerate() {
        let json = block.payload(slot, device, id, *revision)?;
        ensure!(
            update.execute(params![chunk, slot, device, id, revision, json])? == 1,
            "Fact changed during archive"
        );
    }
    Ok(true)
}

fn observations(store: &Store, table: &str, time: &str, cutoff: i64) -> Result<bool> {
    let mut stmt=store.conn.prepare_cached(&format!("SELECT rowid,payload FROM {table} WHERE typeof(payload)='text' AND {time}<? LIMIT {BLOCK_ROWS}"))?;
    let rows = stmt
        .query_map([cutoff], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut update = store
        .conn
        .prepare_cached(&format!("UPDATE {table} SET payload=? WHERE rowid=?"))?;
    for (id, json) in &rows {
        let frame = cache_payload::compress(json.as_bytes())?;
        ensure!(
            zstd::bulk::decompress(&frame, json.len())? == json.as_bytes(),
            "Observation round-trip mismatch"
        );
        update.execute(params![frame, id])?;
    }
    Ok(!rows.is_empty())
}

fn cutoff(zone: Tz, now: chrono::DateTime<Utc>) -> Result<i64> {
    let date = now
        .with_timezone(&zone)
        .date_naive()
        .checked_sub_days(Days::new(HOT_DAYS - 1))
        .context("Invalid archive date")?;
    // Earliest valid instant of the cutoff date, including DST gaps at midnight.
    let midnight = date.and_hms_opt(0, 0, 0).unwrap();
    (0..=1440)
        .find_map(|minutes| {
            zone.from_local_datetime(&(midnight + chrono::Duration::minutes(minutes)))
                .earliest()
        })
        .context("Invalid archive cutoff")
        .map(|t| t.timestamp())
}

pub(crate) fn maintain_server(store: &Store) -> Result<bool> {
    let zone = chrono_tz::Asia::Shanghai;
    let boundary = cutoff(zone, Utc::now())?;
    store.transaction(|| {
        let changed = archive_facts(store, "server_facts", "server", zone, boundary)?;
        // Revisions can make a block partly obsolete. Retain it until every
        // remaining reference has been replaced.
        store.conn.execute(
            "DELETE FROM archive_chunks WHERE origin='server' AND NOT EXISTS(
            SELECT 1 FROM server_facts WHERE chunk_id=archive_chunks.id)",
            [],
        )?;
        Ok(changed)
    })
}

/// One bounded batch per origin. Offline compaction drains the same resumable work.
pub(crate) fn maintain(store: &Store) -> Result<bool> {
    store.transaction(||{
        let name=match store.meta::<String>("archive_timezone")?{
            Some(name)=>name,
            None=>{let name=store.config()?.timezone;store.set_meta("archive_timezone",&name)?;name}
        };
        let zone:Tz=name.parse()?;
        let cutoff=cutoff(zone, Utc::now())?;
        let local=archive_facts(store,"local_facts","local",zone,cutoff)?;
        let remote=archive_facts(store,"mirror_facts","remote",zone,cutoff)?;
        let accounts=observations(store,"provider_account_observations","observed_at_ms",cutoff*1000)?;
        let subscriptions=observations(store,"subscription_observations","CASE WHEN typeof(payload)='text' THEN json_extract(payload,'$.observedAtMs') END",cutoff*1000)?;
        store.conn.execute_batch("DELETE FROM archive_chunks WHERE origin IN ('local','remote') AND NOT EXISTS(SELECT 1 FROM local_facts WHERE chunk_id=archive_chunks.id) AND NOT EXISTS(SELECT 1 FROM mirror_facts WHERE chunk_id=archive_chunks.id);")?;
        Ok(local||remote||accounts||subscriptions)
    })
}
