//! Only local scan caches use Zstandard. Historical TEXT is still readable.
use anyhow::{ensure, Result};
use rusqlite::{
    params,
    types::{FromSql, FromSqlError, FromSqlResult, ValueRef},
    Connection,
};

pub(crate) struct Payload(pub String);
impl FromSql for Payload {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value {
            ValueRef::Text(_) => String::column_result(value).map(Self),
            ValueRef::Blob(frame) => {
                let bytes =
                    zstd::stream::decode_all(frame).map_err(|e| FromSqlError::Other(e.into()))?;
                String::from_utf8(bytes)
                    .map(Self)
                    .map_err(|e| FromSqlError::Other(e.into()))
            }
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

pub(crate) fn compress(bytes: &[u8]) -> Result<Vec<u8>> {
    Ok(zstd::bulk::compress(bytes, 3)?)
}

pub(crate) fn migrate(conn: &Connection) -> Result<()> {
    for table in ["codex_source_cache", "usage_contexts"] {
        let mut rows = conn.prepare(&format!(
            "SELECT rowid FROM {table} WHERE typeof(payload)='text'"
        ))?;
        let ids = rows
            .query_map([], |r| r.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut read = conn.prepare(&format!("SELECT payload FROM {table} WHERE rowid=?"))?;
        let mut write = conn.prepare(&format!("UPDATE {table} SET payload=? WHERE rowid=?"))?;
        for id in ids {
            let original: String = read.query_row([id], |r| r.get(0))?;
            let frame = compress(original.as_bytes())?;
            ensure!(
                zstd::bulk::decompress(&frame, original.len())? == original.as_bytes(),
                "Cache round-trip mismatch in {table} at row {id}"
            );
            write.execute(params![frame, id])?;
        }
    }
    Ok(())
}
