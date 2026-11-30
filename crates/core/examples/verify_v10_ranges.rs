//! Compare all six cached dashboard ranges with direct projection reads on an offline copy.
use anyhow::{ensure, Context, Result};
use chrono::{Days, TimeZone, Utc};
use harness_scope_core::{query, Engine};
use serde_json::json;
use std::{env, path::PathBuf, time::Instant};

fn main() -> Result<()> {
    let path = PathBuf::from(env::args().nth(1).context("Pass an offline v10 copy")?);
    ensure!(path.is_file(), "Missing database copy");
    let engine = Engine::open_sync_server(&path)?;
    let store = engine.lock()?;
    let zone: chrono_tz::Tz = store.config()?.timezone.parse()?;
    let now = Utc::now().with_timezone(&zone);
    let day = |ago| -> Result<i64> {
        let day = now
            .date_naive()
            .checked_sub_days(Days::new(ago))
            .context("Invalid day")?;
        Ok(zone
            .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
            .earliest()
            .context("Invalid local midnight")?
            .timestamp())
    };
    let first: i64 = store.conn.query_row(
        "SELECT coalesce(min(occurred_at),0) FROM usage_index",
        [],
        |r| r.get(0),
    )?;
    drop(store);
    for scope in ["local", "all"] {
        for (label, start) in [
            ("today", day(0)?),
            ("24h", now.timestamp() - 86400),
            ("7d", day(6)?),
            ("14d", day(13)?),
            ("30d", day(29)?),
            ("all", first),
        ] {
            for kind in ["summary", "trends", "logs"] {
                let args =
                    json!({"kind":kind,"scope":scope,"startDate":start,"endDate":now.timestamp()});
                let expected = query::query(&*engine.lock()?, kind, &args)?;
                for _ in 0..2 {
                    let result = engine.execute("usage_query", args.clone())?;
                    ensure!(result == expected, "Mismatch in {scope}/{label}/{kind}");
                }
                let begin = Instant::now();
                let actual = engine.execute("usage_query", args)?;
                ensure!(actual == expected, "Warm cache mismatch");
                println!(
                    "{scope}/{label}/{kind}: {:.1} ms",
                    begin.elapsed().as_secs_f64() * 1000.
                );
            }
        }
    }
    Ok(())
}
