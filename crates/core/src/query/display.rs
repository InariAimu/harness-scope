use super::{legacy_allowed, record_value, SummaryAccumulator};
use crate::{accounts::metrics, model::UsageRecord};
use anyhow::{Context, Result};
use chrono::{DateTime, FixedOffset, Timelike, Utc};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Value};
use std::path::Path;

// Derived indexes for the display reader. Only installed on an opted-in sync server.
pub fn install(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS display_sub_latest
        ON server_subscription_observations(CAST(json_extract(payload,'$.subscriptionId') AS TEXT),
        json_extract(payload,'$.observedAtMs') DESC,seq DESC);",
    )?;
    if conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? < 12 {
        conn.execute_batch("CREATE INDEX IF NOT EXISTS display_usage_time ON server_records(json_extract(payload,'$.occurredAt'));")?;
    }
    Ok(())
}

fn subscriptions(conn: &Connection) -> Result<Vec<Value>> {
    let mut stmt = conn.prepare("SELECT s.id,s.provider,s.name,o.payload FROM shared_subscriptions s
        LEFT JOIN server_subscription_observations o ON o.seq=(SELECT h.seq FROM server_subscription_observations h
        WHERE CAST(json_extract(h.payload,'$.subscriptionId') AS TEXT)=s.id
        ORDER BY json_extract(h.payload,'$.observedAtMs') DESC,h.seq DESC LIMIT 1)
        ORDER BY s.name,s.id")?;
    let mut rows = stmt.query([])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let payload: Option<String> = row.get(3)?;
        let observation: Value = payload
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let readings = metrics::project(&observation["data"]);
        result.push(
            json!({"id":row.get::<_,String>(0)?, "provider":row.get::<_,String>(1)?,
            "name":row.get::<_,String>(2)?, "observedAtMs":observation["observedAtMs"],
            "balances":readings["balances"], "windows":readings["windows"]}),
        );
    }
    Ok(result)
}

fn today(conn: &Connection, now: DateTime<Utc>, device: Option<&str>) -> Result<Value> {
    let local = now.with_timezone(&FixedOffset::east_opt(8 * 3600).unwrap());
    let start = now.timestamp() - i64::from(local.num_seconds_from_midnight());
    let mut hours: [SummaryAccumulator; 24] = std::array::from_fn(|_| Default::default());
    let mut latest = None;
    let time = if conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? >= 12 {
        "occurred_at"
    } else {
        "json_extract(payload,'$.occurredAt')"
    };
    let mut stmt = conn.prepare(&format!("SELECT payload FROM server_records WHERE {time}
        BETWEEN ?1 AND ?2 AND (?3 IS NULL OR device_id=?3) AND coalesce(json_extract(payload,'$.deleted'),0)=0"))?;
    let mut rows = stmt.query(params![start, now.timestamp(), device])?;
    while let Some(row) = rows.next()? {
        let r: UsageRecord = serde_json::from_slice(row.get_ref(0)?.as_bytes()?)?;
        if !legacy_allowed(
            &r.grain,
            r.legacy_date.as_deref(),
            r.legacy_timezone.as_deref(),
            start,
            now.timestamp(),
            chrono_tz::Asia::Shanghai,
        ) {
            continue;
        }
        hours[((r.occurred_at - start) / 3600) as usize].add(record_value(&r));
        latest = Some(latest.unwrap_or(i64::MIN).max(r.occurred_at));
    }
    let mut total = SummaryAccumulator::default();
    let mut buckets = Vec::with_capacity(24);
    for (h, accumulator) in hours.iter().enumerate() {
        total.merge(accumulator);
        let v = accumulator.finish();
        buckets.push(if h > local.hour() as usize { Value::Null } else {
            json!({"tokens":v["realTotalTokens"],"requests":v["totalRequests"],"costUsd":v["totalCost"],"unpricedCount":v["unpricedCount"]})
        });
    }
    let v = total.finish();
    Ok(
        json!({"date":local.format("%Y-%m-%d").to_string(),"utcOffset":"+08:00","scope":device.unwrap_or("all"),
        "lastUsageAt":latest,"totalCostUsd":v["totalCost"],"totalRequests":v["totalRequests"],"modelUsageCount":v["modelUsageCount"],
        "unpricedCount":v["unpricedCount"],"pricedCount":v["pricedCount"],"realTotalTokens":v["realTotalTokens"],
        "cacheHitRate":v["cacheHitRate"],"hours":buckets}),
    )
}

pub fn snapshot(
    path: &Path,
    usage: bool,
    device: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Value> {
    let mut conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    crate::archive::register(&conn)?;
    conn.busy_timeout(std::time::Duration::from_secs(3))?;
    let tx = conn.transaction()?;
    let mut out = json!({"version":1,"subscriptions":subscriptions(&tx)?,"asOf":now.timestamp()});
    if usage {
        out["usageToday"] = today(&tx, now, device).context("read display usage")?;
    }
    tx.commit()?;
    Ok(out)
}
