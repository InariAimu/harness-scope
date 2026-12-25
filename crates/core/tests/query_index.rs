use harness_scope_core::{model::*, query, store::Store, Engine};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

const AT: i64 = 1792339200;
#[test]
fn version_two_upgrade_rebuilds_metadata_projection_without_revising_or_requeuing_facts() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v2.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(include_str!("../src/schema.sql"))
        .unwrap();
    conn.execute_batch("PRAGMA user_version=2;").unwrap();
    let mut r = record("v2-device", "historical", AT);
    r.request_metadata = Some(RequestMetadata {
        service_tier: Some("priority".into()),
        service_tier_source: Some("thread_settings".into()),
        reasoning_effort: Some("xhigh".into()),
    });
    let payload = serde_json::to_string(&r).unwrap();
    conn.execute(
        "INSERT INTO records VALUES('v2-device','historical',1,?1,'source')",
        [&payload],
    )
    .unwrap();
    conn.execute("INSERT INTO meta VALUES('device_id','\"v2-device\"')", [])
        .unwrap();
    drop(conn);
    let s = Store::open(&path).unwrap();
    assert_eq!(s.local_records().unwrap(), vec![r]);
    assert!(s.pending().unwrap().is_empty());
    let metadata: String = s
        .conn
        .query_row("SELECT request_metadata FROM usage_index", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&metadata).unwrap()["reasoningEffort"],
        "xhigh"
    );
    assert_eq!(
        s.conn
            .query_row("SELECT payload FROM records", [], |r| r.get::<_, String>(0))
            .unwrap(),
        payload
    );
    drop(s);
    let s = Store::open(&path).unwrap();
    assert!(s.pending().unwrap().is_empty());
}
fn record(device: &str, id: &str, at: i64) -> UsageRecord {
    UsageRecord {
        model_usage: None,
        timing: None,
        request_metadata: None,
        device_id: device.into(),
        id: id.into(),
        provider: Some("route".into()),
        harness: "codex".into(),
        parser_version: "fixture".into(),
        session_id: Some("session".into()),
        native_event_id: Some(id.into()),
        occurred_at: at,
        model: "raw-model-high".into(),
        grain: "event".into(),
        count: 1,
        tokens: Tokens {
            input: 100,
            output: 300,
            cache_read: 50,
            ..Default::default()
        },
        cost: Cost {
            amount_usd: Some("0.1234567890123456789012345678".into()),
            method: "reported".into(),
            ..Default::default()
        },
        record_source: "session".into(),
        revision: 1,
        deleted: false,
        status_code: Some(200),
        legacy_date: None,
        legacy_timezone: None,
    }
}
fn q(e: &Engine, kind: &str, args: Value) -> Value {
    let mut args = args;
    args["kind"] = json!(kind);
    e.execute("usage_query", args).unwrap()
}

#[test]
fn version_one_upgrade_preserves_facts_outbox_and_exact_costs_and_restarts_once() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v1.db");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch("CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL); CREATE TABLE records(device_id TEXT NOT NULL,id TEXT NOT NULL,revision INTEGER NOT NULL,payload TEXT NOT NULL,source_path TEXT NOT NULL,PRIMARY KEY(device_id,id)); CREATE TABLE outbox(id TEXT PRIMARY KEY,revision INTEGER NOT NULL,payload TEXT NOT NULL); PRAGMA user_version=1;").unwrap();
    c.execute("INSERT INTO meta VALUES('device_id',?1)", ["\"device\""])
        .unwrap();
    let a = record("device", "one", AT);
    let text = serde_json::to_string(&a).unwrap();
    c.execute(
        "INSERT INTO records VALUES('device','one',1,?1,'original-path')",
        [&text],
    )
    .unwrap();
    c.execute("INSERT INTO outbox VALUES('one',1,?1)", [&text])
        .unwrap();
    drop(c);
    let e = Engine::open(&path).unwrap();
    assert_eq!(e.lock().unwrap().local_records().unwrap(), vec![a.clone()]);
    assert_eq!(e.lock().unwrap().pending().unwrap(), vec![a]);
    let summary = q(&e, "summary", json!({}));
    assert_eq!(summary["totalCost"], "0.1234567890123456789012345678");
    assert_eq!(q(&e, "logs", json!({}))["total"], 1);
    let version = e.lock().unwrap().usage_version().unwrap();
    drop(e);
    let e = Engine::open(&path).unwrap();
    assert_eq!(e.lock().unwrap().usage_version().unwrap(), version);
    assert_eq!(q(&e, "summary", json!({})), summary);
    let s = e.lock().unwrap();
    assert_eq!(
        s.conn
            .query_row("SELECT payload FROM records", [], |r| r.get::<_, String>(0))
            .unwrap(),
        text
    );
    assert_eq!(
        s.conn
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        11
    );
}

#[test]
fn writes_deletes_remote_resets_and_rollbacks_update_the_index_atomically() {
    let tmp = tempfile::tempdir().unwrap();
    let e = Engine::open(&tmp.path().join("scope.db")).unwrap();
    let device = e.lock().unwrap().device_id().unwrap();
    let mut r = record(&device, "one", AT);
    e.lock().unwrap().upsert(r.clone(), "source").unwrap();
    assert_eq!(q(&e, "summary", json!({}))["totalRequests"], 1);
    {
        let s = e.lock().unwrap();
        let version = s.usage_version().unwrap();
        assert!(!s.upsert(r.clone(), "source").unwrap());
        s.set_meta("last_scan_at", &123).unwrap();
        assert_eq!(s.usage_version().unwrap(), version);
        let failure: anyhow::Result<()> = s.transaction(|| {
            s.upsert(record(&device, "rolled-back", AT), "source")?;
            anyhow::bail!("rollback")
        });
        assert!(failure.is_err());
        assert_eq!(s.usage_version().unwrap(), version);
    }
    assert_eq!(q(&e, "logs", json!({}))["total"], 1);
    r.provider = Some("new-route".into());
    r.model = "Original-Model-Text".into();
    r.tokens.input = 250;
    e.lock().unwrap().upsert(r.clone(), "source").unwrap();
    assert_eq!(
        q(&e, "summary", json!({"providerName":"route"}))["totalRequests"],
        0
    );
    assert_eq!(
        q(
            &e,
            "summary",
            json!({"providerName":"new-route","model":"Original-Model-Text"})
        )["totalInputTokens"],
        250
    );
    {
        let s = e.lock().unwrap();
        for device in [&device, "remote"] {
            let remote = record(device, "one", AT);
            s.conn
                .execute(
                    "INSERT INTO remote_records VALUES(?1,'one',1,?2)",
                    rusqlite::params![device, serde_json::to_string(&remote).unwrap()],
                )
                .unwrap();
        }
    }
    assert_eq!(q(&e, "summary", json!({"scope":"all"}))["totalRequests"], 2);
    assert_eq!(
        q(&e, "summary", json!({"scope":"remote"}))["totalRequests"],
        1
    );
    assert_eq!(
        q(&e, "summary", json!({"scope":device}))["totalRequests"],
        1
    );
    e.lock()
        .unwrap()
        .conn
        .execute("DELETE FROM remote_records", [])
        .unwrap();
    assert_eq!(q(&e, "summary", json!({"scope":"all"}))["totalRequests"], 1);
    r.deleted = true;
    e.lock().unwrap().upsert(r, "source").unwrap();
    assert_eq!(q(&e, "logs", json!({}))["total"], 0);
    assert_eq!(q(&e, "hasUsage", json!({})), false);
    e.lock()
        .unwrap()
        .conn
        .execute("DELETE FROM records", [])
        .unwrap();
    assert_eq!(
        e.lock()
            .unwrap()
            .conn
            .query_row("SELECT COUNT(*) FROM usage_index", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn pagination_does_not_decode_unselected_snapshots_or_unrelated_timings() {
    let tmp = tempfile::tempdir().unwrap();
    let e = Engine::open(&tmp.path().join("scope.db")).unwrap();
    let device = e.lock().unwrap().device_id().unwrap();
    {
        let s = e.lock().unwrap();
        for id in ["a", "b", "c"] {
            s.upsert(record(&device, id, AT), "source").unwrap();
        }
        s.upsert(record(&device, "old", AT - 1), "source").unwrap();
        s.conn.execute("UPDATE local_facts SET payload=json_set(payload,'$.cost.snapshot',json('{\"unreadable\":true}')) WHERE id='old'",[]).unwrap();
        s.conn
            .execute(
                "INSERT INTO record_timings VALUES(?1,'old','invalid json')",
                [&device],
            )
            .unwrap();
    }
    let args = json!({"startDate":AT,"endDate":AT,"pageSize":2});
    let first = q(&e, "logs", args.clone());
    assert_eq!(first["total"], 3);
    assert_eq!(first["data"][0]["requestId"], format!("{device}|a"));
    assert_eq!(first["data"][1]["requestId"], format!("{device}|b"));
    let mut next = args.clone();
    next["page"] = json!(1);
    assert_eq!(
        q(&e, "logs", next)["data"][0]["requestId"],
        format!("{device}|c")
    );
    assert_eq!(q(&e, "summary", json!({}))["totalRequests"], 4);
    assert_eq!(q(&e, "firstDate", json!({})), "2026-10-18");
    assert_eq!(q(&e, "logs", json!({"page":u64::MAX}))["data"], json!([]));
}

#[test]
fn readers_serve_committed_data_while_the_scan_connection_holds_a_write_transaction() {
    let tmp = tempfile::tempdir().unwrap();
    let e = Arc::new(Engine::open(&tmp.path().join("scope.db")).unwrap());
    let device = e.lock().unwrap().device_id().unwrap();
    let r = record(&device, "one", AT);
    e.lock().unwrap().upsert(r.clone(), "source").unwrap();
    let s = e.lock().unwrap();
    s.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut changed = r;
    changed.tokens.input = 500;
    s.upsert(changed, "source").unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    let reader = e.clone();
    let thread = std::thread::spawn(move || send.send(q(&reader, "summary", json!({}))).unwrap());
    let result = recv.recv_timeout(Duration::from_secs(2));
    s.conn.execute_batch("COMMIT").unwrap();
    drop(s);
    thread.join().unwrap();
    assert_eq!(result.unwrap()["totalInputTokens"], 100);
    assert_eq!(q(&e, "summary", json!({}))["totalInputTokens"], 500);
}

#[test]
fn timing_changes_invalidate_usage_but_reads_and_noop_timing_saves_do_not() {
    let tmp = tempfile::tempdir().unwrap();
    let e = Engine::open(&tmp.path().join("scope.db")).unwrap();
    let device = e.lock().unwrap().device_id().unwrap();
    e.lock()
        .unwrap()
        .upsert(record(&device, "one", AT), "source")
        .unwrap();
    let timing = UsageTiming::estimate(
        AT * 1000,
        AT * 1000 + 3000,
        Some(AT * 1000 + 200),
        "test",
        "test",
    )
    .unwrap();
    let version = e.lock().unwrap().usage_version().unwrap();
    e.lock().unwrap().save_timing("one", Some(&timing)).unwrap();
    let after = e.lock().unwrap().usage_version().unwrap();
    assert!(after > version);
    assert_eq!(q(&e, "logs", json!({}))["data"][0]["firstTokenMs"], 200);
    e.lock().unwrap().save_timing("one", Some(&timing)).unwrap();
    assert_eq!(e.lock().unwrap().usage_version().unwrap(), after);
    let s = e.lock().unwrap();
    assert_eq!(
        query::summary(&s.local_records().unwrap())["totalInputTokens"],
        100
    );
    assert_eq!(s.usage_version().unwrap(), after);
}

#[test]
fn failed_projection_migration_does_not_advance_schema_or_modify_facts() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("invalid-v1.db");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch("CREATE TABLE records(device_id TEXT,id TEXT,revision INTEGER,payload TEXT,source_path TEXT,PRIMARY KEY(device_id,id));INSERT INTO records VALUES('d','i',1,'{}','s');PRAGMA user_version=1;").unwrap();
    drop(c);
    assert!(Store::open(&path).is_err());
    let c = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(
        c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        c.query_row("SELECT payload FROM records", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "{}"
    );
}

#[test]
fn pricing_reports_actual_usage_changes_and_does_not_invalidate_unchanged_history() {
    let tmp = tempfile::tempdir().unwrap();
    let e = Engine::open(&tmp.path().join("scope.db")).unwrap();
    let device = e.lock().unwrap().device_id().unwrap();
    let mut r = record(&device, "unknown", AT);
    r.cost = Cost::default();
    e.lock().unwrap().upsert(r, "source").unwrap();
    let args = json!({"entries":[{"provider":"route","modelId":"raw-model-high","displayName":"Fixture","inputCostPerMillion":"1","outputCostPerMillion":"2","cacheReadCostPerMillion":"0.1","cacheCreationCostPerMillion":"0","source":"manual"}]});
    assert_eq!(
        e.execute("save_prices_detailed", args.clone()).unwrap(),
        json!({"saved":1,"usageChanged":1})
    );
    let version = e.lock().unwrap().usage_version().unwrap();
    let before = e.lock().unwrap().local_records().unwrap();
    assert_eq!(
        e.execute("save_prices_detailed", args).unwrap(),
        json!({"saved":1,"usageChanged":0})
    );
    assert_eq!(e.lock().unwrap().usage_version().unwrap(), version);
    assert_eq!(e.lock().unwrap().local_records().unwrap(), before);
}

#[test]
fn changing_the_collection_interval_wakes_the_single_background_collector() {
    use harness_scope_core::harness::{
        claude::Claude, Descriptor, HarnessAdapter, ParseResult, Registry, TimelineIndex,
    };
    use std::path::{Path, PathBuf};
    struct Signal(std::sync::mpsc::Sender<()>);
    impl HarnessAdapter for Signal {
        fn descriptor(&self) -> Descriptor {
            Claude.descriptor()
        }
        fn discover(&self, _: &Path) -> anyhow::Result<Vec<PathBuf>> {
            let _ = self.0.send(());
            Ok(vec![])
        }
        fn parse(&self, _: &Path, _: &[Value], _: &TimelineIndex) -> anyhow::Result<ParseResult> {
            unreachable!()
        }
        fn session(&self, _: &Path, _: &[Value]) -> Option<Session> {
            None
        }
        fn messages(&self, _: &[Value]) -> Vec<Value> {
            vec![]
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut e = Engine::open(&tmp.path().join("scope.db")).unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    e.registry = Registry::new(vec![Arc::new(Signal(send))]);
    let mut config = e.lock().unwrap().config().unwrap();
    config.sources = vec![Source {
        id: "signal".into(),
        harness: "claude".into(),
        root: tmp.path().to_string_lossy().into(),
        enabled: true,
    }];
    config.scan_interval_seconds = 60;
    e.lock().unwrap().set_meta("config", &config).unwrap();
    let e = Arc::new(e);
    e.start_background();
    recv.recv_timeout(Duration::from_secs(2)).unwrap();
    config.theme = "dark".into();
    e.execute("save_config", json!({"config":config})).unwrap();
    assert!(matches!(
        recv.recv_timeout(Duration::from_millis(50)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    config.scan_interval_seconds = 5;
    e.execute("save_config", json!({"config":config})).unwrap();
    recv.recv_timeout(Duration::from_secs(2)).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while Arc::strong_count(&e) > 1 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn archive_cutoff_failure_retry_and_cold_queries_preserve_sync_authority() {
    use chrono::{Days, TimeZone, Utc};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daily.db");
    let s = Store::open(&path).unwrap();
    let own = s.device_id().unwrap();
    let mut config = s.config().unwrap();
    config.timezone = "UTC".into();
    s.set_meta("config", &config).unwrap();
    let cutoff = Utc
        .from_utc_datetime(
            &Utc::now()
                .date_naive()
                .checked_sub_days(Days::new(13))
                .unwrap()
                .and_hms_opt(0, 0, 0)
                .unwrap(),
        )
        .timestamp();
    let mut old = record(&own, "old", cutoff - 1);
    for r in [
        old.clone(),
        record(&own, "second", cutoff - 1),
        record(&own, "warm", cutoff),
    ] {
        s.upsert(r, "fixture").unwrap();
    }
    for (id, timestamp) in [("cold", cutoff * 1000 - 1), ("warm", cutoff * 1000)] {
        let raw = json!({"observedAtMs":timestamp}).to_string();
        s.conn.execute("INSERT INTO provider_account_observations(refresh_id,account_id,provider,observed_at_ms,payload)
            VALUES(?1,'account','provider',?2,?3)", rusqlite::params![id, timestamp, raw]).unwrap();
        s.conn
            .execute(
                "INSERT INTO subscription_observations VALUES(?1,'subscription',?2,?3,1)",
                rusqlite::params![id, own, raw],
            )
            .unwrap();
    }
    let before = s.usage_version().unwrap();
    let queued = s.pending().unwrap();
    s.conn.execute_batch("CREATE TRIGGER fail_archive BEFORE UPDATE OF chunk_id ON local_facts WHEN NEW.slot=1 BEGIN SELECT RAISE(ABORT,'disk full'); END;").unwrap();
    drop(s);
    assert!(Engine::compact_database(&path, true).is_err());
    let s = Store::open(&path).unwrap();
    assert_eq!(
        s.conn
            .query_row("SELECT count(*) FROM archive_chunks", [], |r| r
                .get::<_, usize>(0))
            .unwrap(),
        0
    );
    s.conn.execute_batch("DROP TRIGGER fail_archive").unwrap();
    drop(s);
    Engine::compact_database(&path, true).unwrap();
    let s = Store::open(&path).unwrap();
    assert_eq!(s.usage_version().unwrap(), before);
    assert_eq!(s.pending().unwrap(), queued);
    for (id, kind, timestamp) in [
        ("cold", "blob", cutoff * 1000 - 1),
        ("warm", "text", cutoff * 1000),
    ] {
        let raw = json!({"observedAtMs":timestamp}).to_string();
        assert!(s.conn.query_row("SELECT typeof(a.payload)=?2 AND typeof(b.payload)=?2
            AND observation_text(a.payload)=?3 AND observation_text(b.payload)=?3 AND b.pending=1
            FROM provider_account_observations a JOIN subscription_observations b ON b.id=a.refresh_id
            WHERE b.id=?1",rusqlite::params![id,kind,raw],|r|r.get::<_,bool>(0)).unwrap());
    }
    assert_eq!(
        s.conn
            .query_row(
                "SELECT count(*) FROM local_facts WHERE chunk_id IS NOT NULL",
                [],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
        2
    );
    assert_eq!(s.record("old").unwrap(), Some(old.clone()));
    let detail = json!({"requestId":format!("{own}|old")});
    let expected = query::query(&s, "detail", &detail).unwrap();
    s.conn
        .execute_batch("SAVEPOINT damage; UPDATE archive_chunks SET data=zeroblob(length(data));")
        .unwrap();
    assert!(query::query(&s, "detail", &detail).is_err());
    let logs = query::query(&s, "logs", &json!({})).unwrap();
    assert!(logs["data"].as_array().unwrap().contains(&expected));
    assert_eq!(
        query::query(&s, "summary", &json!({})).unwrap()["totalRequests"],
        3
    );
    s.conn
        .execute_batch("ROLLBACK TO damage; RELEASE damage;")
        .unwrap();
    old.deleted = true;
    s.upsert(old, "fixture").unwrap();
    s.ack(&[Ack {
        id: "old".into(),
        revision: 1,
    }])
    .unwrap();
    assert!(s
        .pending()
        .unwrap()
        .iter()
        .any(|r| r.id == "old" && r.deleted && r.revision == 2));
    s.requeue_all().unwrap();
    assert_eq!(s.pending_count().unwrap(), 3);
    assert!(s.record("second").unwrap().is_some());
}

#[test]
fn v10_dictionary_upgrade_preserves_cold_mirrors_pending_facts_and_filters() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("v10.db");
    let s = Store::open(&path)?;
    let own = s.device_id()?;
    let mut local = record(&own, "same-id", 100);
    local.session_id = Some("001".into());
    local.request_metadata = Some(RequestMetadata {
        reasoning_effort: Some("high".into()),
        ..Default::default()
    });
    s.upsert(local.clone(), "first")?;
    let mut remote = local.clone();
    remote.device_id = "other".into();
    s.conn.execute(
        "INSERT INTO remote_records VALUES('other','same-id',1,?)",
        [serde_json::to_string(&remote)?],
    )?;
    let mut missing = record(&own, "null", 101);
    missing.session_id = None;
    s.upsert(missing, "second")?;
    s.set_meta("download_cursor", &4321)?;
    drop(s);
    Engine::compact_database(&path, true)?;
    let s = Store::open(&path)?;
    let version = s.usage_version()?;
    let queued = s.pending()?;
    let logs = |s: &Store| query::query(s, "logs", &json!({"scope":"all"}));
    let before = logs(&s)?;
    // Materialize a v10 projection while retaining its NULL inline payloads.
    s.conn.execute_batch(
        "
        CREATE TABLE old_projection AS SELECT * FROM usage_index;
        DROP VIEW usage_index;
        DROP TRIGGER usage_index_local_facts_INSERT;
        DROP TRIGGER usage_index_local_facts_UPDATE;
        DROP TRIGGER usage_index_local_facts_DELETE;
        DROP TRIGGER usage_index_mirror_facts_INSERT;
        DROP TRIGGER usage_index_mirror_facts_UPDATE;
        DROP TRIGGER usage_index_mirror_facts_DELETE;
        DROP TABLE usage_rows;
        DROP TABLE usage_sessions;
        DROP TABLE usage_metadata;
        ALTER TABLE old_projection RENAME TO usage_index;
        PRAGMA user_version=10;
        CREATE TABLE usage_metadata(conflict TEXT);",
    )?;
    drop(s);
    assert!(Store::open(&path).is_err());
    let conn = rusqlite::Connection::open(&path)?;
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        10
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM usage_index", [], |r| r
            .get::<_, i64>(0))?,
        3
    );
    conn.execute_batch("DROP TABLE usage_metadata;")?;
    drop(conn);
    let s = Store::open(&path)?;
    assert_eq!(s.usage_version()?, version);
    assert_eq!(s.meta::<i64>("download_cursor")?, Some(4321));
    assert_eq!(s.pending()?, queued);
    assert_eq!(logs(&s)?, before);
    assert_eq!(s.conn.query_row("SELECT (SELECT count(*) FROM usage_sessions),
        (SELECT count(*) FROM usage_metadata),(SELECT count(*) FROM local_facts WHERE payload IS NULL),
        (SELECT count(*) FROM mirror_facts WHERE payload IS NULL)", [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?)))?, (1,1,2,1));
    let count = |args| {
        query::query(&s, "logs", &args).unwrap()["total"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(count(json!({"scope":"all","sessionId":"001"})), 2);
    assert_eq!(count(json!({"scope":"all","sessionId":"1"})), 0);
    local.session_id = Some("1".into());
    local.request_metadata = None;
    s.upsert(local, "first")?;
    assert_eq!(
        count(json!({"scope":"all","sessionIds":["001","missing"]})),
        1
    );
    assert_eq!(count(json!({"scope":"all","sessionIds":["001","1"]})), 2);
    assert!(s.conn.query_row(
        "SELECT request_metadata IS NULL FROM usage_index
        WHERE origin='local' AND id='same-id'",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    assert_eq!(
        s.pending()?
            .iter()
            .find(|r| r.id == "same-id")
            .unwrap()
            .revision,
        2
    );
    Ok(())
}

#[test]
fn cached_windows_follow_partial_minutes_revisions_and_display_timezone() {
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::open(&dir.path().join("ranges.db")).unwrap();
    let now = chrono::Utc::now().timestamp();
    let start = now - now.rem_euclid(60) - 7200;
    let own = e.lock().unwrap().device_id().unwrap();
    for (i, offset) in [1, 14, 35, 3612, 3619, 7199].into_iter().enumerate() {
        e.lock()
            .unwrap()
            .upsert(record(&own, &i.to_string(), start + offset), "test")
            .unwrap();
    }
    let verify = |kind: &str, lo, hi| {
        let args = json!({"startDate":lo,"endDate":hi});
        let expected = query::query(&e.lock().unwrap(), kind, &args).unwrap();
        for _ in 0..3 {
            assert_eq!(q(&e, kind, args.clone()), expected);
        }
    };
    verify("summary", start, start + 7200);
    verify("trends", start + 15, start + 7200);
    verify("summary", start + 16, start + 3615);
    let mut correction = record(&own, "0", start + 7200);
    correction.deleted = true;
    e.lock().unwrap().upsert(correction, "test").unwrap();
    verify("summary", start, start + 7200);
    let s = e.lock().unwrap();
    let mut config = s.config().unwrap();
    config.timezone = "America/New_York".into();
    s.set_meta("config", &config).unwrap();
    drop(s);
    verify("trends", start - 86400, start + 7200);
}

#[test]
fn unmatched_legacy_outbox_survives_requeue_and_revisions_until_its_own_ack() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy-queue.db");
    let s = Store::open(&path).unwrap();
    let own = s.device_id().unwrap();
    let original = record(&own, "queued", AT);
    s.upsert(original.clone(), "old").unwrap();
    let mut updated = original.clone();
    updated.tokens.input += 1;
    s.upsert(updated.clone(), "old").unwrap();
    s.conn
        .execute_batch(include_str!(
            "../../../tests/fixtures/storage/inline_facts.sql"
        ))
        .unwrap();
    s.conn
        .execute(
            "UPDATE outbox SET revision=1,payload=?",
            [serde_json::to_string(&original).unwrap()],
        )
        .unwrap();
    s.conn.execute_batch("PRAGMA user_version=9").unwrap();
    drop(s);
    let s = Store::open(&path).unwrap();
    s.requeue_all().unwrap();
    updated.tokens.input += 1;
    s.upsert(updated, "old").unwrap();
    assert_eq!(s.pending().unwrap(), vec![original]);
    let ack = |revision| Ack {
        id: "queued".into(),
        revision,
    };
    s.ack(&[ack(2)]).unwrap();
    assert_eq!(s.pending().unwrap()[0].revision, 1);
    s.ack(&[ack(1), ack(1)]).unwrap();
    assert_eq!(s.pending().unwrap()[0].revision, 3);
    s.ack(&[ack(3)]).unwrap();
    assert_eq!(s.pending_count().unwrap(), 0);
}
