//! Desktop maintenance runs on the existing collector, after the archive
//! backlog drains. Keep scans of dbstat and database rewrites off the hot path.
use crate::{schema_v9, store::Store};
use anyhow::{ensure, Result};

const NEXT_CHECK: &str = "storage_next_compaction_check";
const DAY: i64 = 86_400;
const MIN_WASTE: i64 = 16 * 1024 * 1024;

pub(crate) fn completed(store: &Store, now: i64) -> Result<()> {
    store.set_meta(NEXT_CHECK, &(now + 30 * DAY))
}

pub(crate) fn check(store: &Store, now: i64) -> Result<()> {
    if let Some(next) = store.meta::<i64>(NEXT_CHECK)? {
        // Do not suppress maintenance indefinitely after a clock correction.
        if next > now && next <= now + 30 * DAY {
            return Ok(());
        }
    }
    let conn = &store.conn;
    let (page, count, free): (i64, i64, i64) = conn.query_row(
        "SELECT page_size,page_count,freelist_count
         FROM pragma_page_size,pragma_page_count,pragma_freelist_count",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    // Only the offline/open migration can change page size or leave WAL.
    if page != schema_v9::PAGE_SIZE || page * count < MIN_WASTE {
        return store.set_meta(NEXT_CHECK, &(now + 7 * DAY));
    }
    // Persist retry delay *before* expensive work, including a failed VACUUM.
    store.set_meta(NEXT_CHECK, &(now + DAY))?;
    let slack: i64 = conn.query_row(
        "SELECT coalesce(sum(unused),0) FROM dbstat WHERE aggregate=1",
        [],
        |r| r.get(0),
    )?;
    let waste = free * page + slack;
    // Page slack is only an upper bound. Avoid rewriting small or dense files.
    if waste < MIN_WASTE || waste * 100 < page * count * 12 {
        return store.set_meta(NEXT_CHECK, &(now + 7 * DAY));
    }
    let busy: bool = conn.query_row("PRAGMA wal_checkpoint(RESTART)", [], |r| r.get(0))?;
    ensure!(!busy, "Active readers prevented a maintenance checkpoint");
    conn.execute_batch("VACUUM")?;
    completed(store, now)?;
    // A concurrent WAL reader may delay truncation. Never repeat a successful
    // rewrite just because the checkpoint has to wait.
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn weekly_check_defers_for_readers_and_reclaims_without_revising_usage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("maintenance.db");
        let s = Store::open(&path)?;
        let version = s.usage_version()?;
        check(&s, 0)?;
        assert_eq!(s.meta::<i64>(NEXT_CHECK)?, Some(7 * DAY));
        s.conn.execute_batch(
            "CREATE TABLE scratch(data BLOB);
            INSERT INTO scratch VALUES(zeroblob(18874368)); DROP TABLE scratch;",
        )?;
        let pages = || {
            s.conn
                .query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0))
        };
        let before = pages()?;
        check(&s, 6 * DAY)?;
        assert_eq!(pages()?, before);
        let reader = Store::reader(&path)?;
        reader
            .conn
            .execute_batch("BEGIN; SELECT * FROM usage_state;")?;
        s.conn.busy_timeout(Duration::ZERO)?;
        assert!(check(&s, 7 * DAY).is_err());
        assert_eq!(s.meta::<i64>(NEXT_CHECK)?, Some(8 * DAY));
        drop(reader);
        drop(s);
        let s = Store::open(&path)?;
        check(&s, 8 * DAY)?;
        assert_eq!(s.meta::<i64>(NEXT_CHECK)?, Some(38 * DAY));
        assert!(
            s.conn
                .query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0))?
                < before
        );
        assert_eq!(s.usage_version()?, version);
        assert_eq!(
            s.conn
                .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?,
            "wal"
        );
        Ok(())
    }
}
