use harness_scope_core::{
    harness::{
        claude::Claude, codex::Codex, files, Descriptor, HarnessAdapter, ParseResult, Registry,
        TimelineIndex,
    },
    model::{Session, Source},
    Engine,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

struct Spy {
    reads: Arc<AtomicUsize>,
    parses: Arc<AtomicUsize>,
}
impl HarnessAdapter for Spy {
    fn descriptor(&self) -> Descriptor {
        Claude.descriptor()
    }
    fn parse(&self, p: &Path, v: &[Value], i: &TimelineIndex) -> anyhow::Result<ParseResult> {
        self.parses.fetch_add(1, Ordering::SeqCst);
        Claude.parse(p, v, i)
    }
    fn read_usage_source(
        &self,
        p: &Path,
    ) -> anyhow::Result<(Vec<Value>, String, Vec<String>, bool)> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Claude.read_usage_source(p)
    }
    fn session(&self, _: &Path, _: &[Value]) -> Option<Session> {
        None
    }
    fn messages(&self, _: &[Value]) -> Vec<Value> {
        vec![]
    }
}
fn configure(e: &Engine, root: &Path, harness: &str) {
    let s = e.lock().unwrap();
    let mut c = s.config().unwrap();
    c.sources = vec![Source {
        id: "test".into(),
        harness: harness.into(),
        root: root.to_string_lossy().into(),
        enabled: true,
    }];
    s.set_meta("config", &c).unwrap();
}
const CLAUDE: &str = include_str!("../../../tests/fixtures/claude/session.jsonl");
const CODEX: &str = include_str!("../../../tests/fixtures/codex/session.jsonl");

#[test]
fn restart_skips_decoding_and_rewrites_force_and_parser_changes_invalidate() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("logs");
    fs::create_dir(&root).unwrap();
    let path = root.join("s.jsonl");
    fs::write(&path, CLAUDE).unwrap();
    let db = tmp.path().join("scope.db");
    let mut e = Engine::open(&db).unwrap();
    configure(&e, &root, "claude");
    let reads = Arc::new(AtomicUsize::new(0));
    let parses = Arc::new(AtomicUsize::new(0));
    let registry = Registry::new(vec![Arc::new(Spy {
        reads: reads.clone(),
        parses: parses.clone(),
    })]);
    e.registry = registry.clone();
    assert_eq!(e.scan(false).unwrap().imported, 1);
    drop(e);
    let mut e = Engine::open(&db).unwrap();
    e.registry = registry;
    assert_eq!(e.scan(false).unwrap().skipped, 1);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(
        &path,
        CLAUDE.replace("\"output_tokens\":30", "\"output_tokens\":40"),
    )
    .unwrap();
    // Deliberately preserve size and mtime: the edge digest must catch this rewrite.
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(e.scan(false).unwrap().updated, 1);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert_eq!(e.scan(true).unwrap().updated, 0);
    assert_eq!(reads.load(Ordering::SeqCst), 3);
    e.lock()
        .unwrap()
        .conn
        .execute("UPDATE file_state SET parser_version='old'", [])
        .unwrap();
    e.scan(false).unwrap();
    assert_eq!(parses.load(Ordering::SeqCst), 4);
    fs::write(&path, format!("{CLAUDE}{{\"type\":")).unwrap();
    assert_eq!(e.scan(false).unwrap().deferred_files, 1);
    assert_eq!(e.scan(false).unwrap().deferred_files, 1);
    assert_eq!(reads.load(Ordering::SeqCst), 6);
    fs::write(&path, "").unwrap();
    assert_eq!(e.scan(false).unwrap().updated, 1);
    assert!(e.lock().unwrap().local_records().unwrap()[0].deleted);
}

#[test]
fn usage_projection_matches_full_reader_including_timing_and_compression() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, adapter, fixture) in [
        ("codex", &Codex as &dyn HarnessAdapter, CODEX),
        ("claude", &Claude as &dyn HarnessAdapter, CLAUDE),
    ] {
        for compressed in [false, true] {
            let path = tmp.path().join(format!(
                "{name}.jsonl{}",
                if compressed { ".zst" } else { "" }
            ));
            let body = format!(
                "{fixture}{}\n",
                json!({"type":"response_item","timestamp":"2026-10-16T03:00:00Z","payload":{"type":"reasoning","encrypted_content":"large ignored body".repeat(2000)}})
            );
            let bytes = if compressed {
                zstd::stream::encode_all(body.as_bytes(), 1).unwrap()
            } else {
                body.into_bytes()
            };
            fs::write(&path, bytes).unwrap();
            let (full, hash, _, _) = adapter.read_source(&path).unwrap();
            let (projected, p_hash, errors, complete) = adapter.read_usage_source(&path).unwrap();
            assert_eq!(hash, p_hash);
            assert!(complete && errors.is_empty());
            let a = adapter.parse(&path, &full, &TimelineIndex::new()).unwrap();
            let b = adapter
                .parse(&path, &projected, &TimelineIndex::new())
                .unwrap();
            assert_eq!(format!("{:?}", a.usage), format!("{:?}", b.usage));
            assert_eq!(a.complete, b.complete);
            assert!(
                serde_json::to_vec(&projected).unwrap().len()
                    < serde_json::to_vec(&full).unwrap().len() / 2
            );
            fs::write(&path, format!("{fixture}{{\"unused\": [1,]}}\n")).unwrap();
            if !compressed {
                assert!(!adapter.read_usage_source(&path).unwrap().3);
            }
        }
    }
}

#[test]
fn discarded_bodies_still_validate_unicode_numbers_and_json_syntax() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("bad.jsonl");
    for invalid in [
        r#"{"unused":"\uD800"}"#,
        r#"{"unused":[{"x":1e999}]}"#,
        r#"{"unused":[1,]}"#,
        r#"{"unused":{"\uD800":0}}"#,
    ] {
        fs::write(&path, format!("{CODEX}{invalid}\n")).unwrap();
        let full = Codex.read_source(&path).unwrap();
        let projected = Codex.read_usage_source(&path).unwrap();
        assert!(!full.3 && !projected.3, "{invalid}");
        assert_eq!(full.1, projected.1);
    }
}

#[test]
fn parent_arrival_and_changes_invalidate_only_dependent_children() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("logs");
    fs::create_dir(&root).unwrap();
    let parent = vec![
        json!({"type":"session_meta","timestamp":"2026-10-16T02:00:00Z","payload":{"id":"parent"}}),
        json!({"type":"event_msg","timestamp":"2026-10-16T02:00:01Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"output_tokens":10}}}}),
        json!({"type":"event_msg","timestamp":"2026-10-16T02:01:00Z","payload":{"type":"task_complete"}}),
    ];
    let child = vec![
        json!({"type":"session_meta","timestamp":"2026-10-16T02:01:00Z","payload":{"id":"child","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent"}}}}}),
        parent[1].clone(),
        json!({"type":"event_msg","timestamp":"2026-10-16T02:01:01Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":150,"output_tokens":15}}}}),
    ];
    let encode = |v: &[Value]| {
        v.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    };
    let cp = root.join("a-child.jsonl");
    let pp = root.join("z-parent.jsonl");
    fs::write(&cp, encode(&child)).unwrap();
    fs::write(root.join("unrelated.jsonl"), CODEX).unwrap();
    let e = Engine::open(&tmp.path().join("scope.db")).unwrap();
    configure(&e, &root, "codex");
    assert_eq!(e.scan(false).unwrap().deferred_files, 1);
    fs::write(&pp, encode(&parent)).unwrap();
    assert_eq!(e.scan(false).unwrap().imported, 2);
    let child_record = || {
        e.lock()
            .unwrap()
            .record("codex:v6:child:token:2")
            .unwrap()
            .unwrap()
    };
    assert_eq!(child_record().tokens.input, 50);
    let unrelated_fp: String = e
        .lock()
        .unwrap()
        .conn
        .query_row(
            "SELECT fingerprint FROM file_state WHERE path=?",
            [root.join("unrelated.jsonl").to_string_lossy().to_string()],
            |r| r.get(0),
        )
        .unwrap();
    fs::write(
        &pp,
        format!("{}{}\n", encode(&parent), json!({"type":"event_msg","timestamp":"2026-10-16T02:02:00Z","payload":{"type":"task_complete"}})),
    )
    .unwrap();
    assert_eq!(e.scan(false).unwrap().updated, 0);
    assert_eq!(child_record().tokens.input, 50);
    let new_fp: String = e
        .lock()
        .unwrap()
        .conn
        .query_row(
            "SELECT fingerprint FROM file_state WHERE path=?",
            [root.join("unrelated.jsonl").to_string_lossy().to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(unrelated_fp, new_fp);
    fs::write(&pp, format!("{}{{", encode(&parent))).unwrap();
    assert_eq!(e.scan(false).unwrap().deferred_files, 2);
    assert_eq!(child_record().tokens.input, 50);
    fs::write(&pp, encode(&parent)).unwrap();
    e.scan(false).unwrap();
    assert_eq!(child_record().tokens.input, 50);
    fs::remove_file(&pp).unwrap();
    assert_eq!(e.scan(false).unwrap().deferred_files, 0); // retained baseline
    assert_eq!(files::read(&cp).unwrap().0.len(), 3);
}

#[test]
fn upgrade_retains_legacy_baselines_after_parent_transcript_deletion() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("logs");
    fs::create_dir(&root).unwrap();
    let parent: Vec<Value> = CODEX
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let mut child = parent.clone();
    child[0] = json!({"type":"session_meta","timestamp":"2026-10-16T02:00:05Z","payload":{"id":"child","parent_thread_id":"codex-fixture"}});
    child.push(json!({"type":"event_msg","timestamp":"2026-10-16T03:00:01Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":160,"cached_input_tokens":30,"output_tokens":45,"reasoning_output_tokens":8}}}}));
    fs::write(
        root.join("child.jsonl"),
        child.iter().map(|v| format!("{v}\n")).collect::<String>(),
    )
    .unwrap();
    let e = Engine::open(&tmp.path().join("scope.db")).unwrap();
    configure(&e, &root, "codex");
    e.lock()
        .unwrap()
        .set_meta(
            "usage_timelines",
            &TimelineIndex::from([("codex:codex-fixture".into(), Codex.context_events(&parent))]),
        )
        .unwrap();
    assert_eq!(e.scan(false).unwrap().imported, 1);
    let record = e
        .lock()
        .unwrap()
        .record("codex:v6:child:token:3")
        .unwrap()
        .unwrap();
    assert_eq!(record.tokens.total(), 15);
    assert!(e
        .lock()
        .unwrap()
        .meta::<Value>("usage_timelines")
        .unwrap()
        .is_none());
    assert_eq!(e.scan(false).unwrap().skipped, 1);
}

#[test]
fn desktop_upgrade_reclaims_only_covered_timelines_and_limits_the_writer_wal() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("scope.db");
    let legacy = json!({"same":[1],"extended":[2],"conflict":[3],"missing":[4]});
    {
        let engine = Engine::open_sync_server(&path).unwrap();
        let s = engine.lock().unwrap();
        s.set_meta("usage_timelines", &legacy).unwrap();
        s.set_meta("usage_contexts_migrated", &true).unwrap();
        for (id, payload) in [("same", "[1]"), ("extended", "[2,5]"), ("conflict", "[6]")] {
            s.conn
                .execute(
                    "INSERT INTO usage_contexts VALUES(?1,'existing',?2)",
                    [id, payload],
                )
                .unwrap();
        }
    }
    {
        let server = Engine::open_sync_server(&path).unwrap();
        assert_eq!(
            server.lock().unwrap().meta("usage_timelines").unwrap(),
            Some(legacy)
        );
    }
    for _ in 0..2 {
        let engine = Engine::open(&path).unwrap();
        let s = engine.lock().unwrap();
        assert_eq!(
            s.meta("usage_timelines").unwrap(),
            Some(json!({"conflict":[3]}))
        );
        let values: Vec<(String, String)> = s
            .conn
            .prepare("SELECT id,payload FROM usage_contexts ORDER BY id")
            .unwrap()
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    match r.get_ref(1)? {
                        rusqlite::types::ValueRef::Blob(frame) => {
                            String::from_utf8(zstd::stream::decode_all(frame).unwrap()).unwrap()
                        }
                        _ => r.get(1)?,
                    },
                ))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            values,
            [
                ("conflict", "[6]"),
                ("extended", "[2,5]"),
                ("missing", "[4]"),
                ("same", "[1]")
            ]
            .map(|(id, p)| (id.into(), p.into()))
        );
        assert_eq!(
            s.conn
                .query_row("PRAGMA journal_size_limit", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            16 * 1024 * 1024
        );
    }
}

#[test]
fn legacy_reconciliation_rolls_back_partial_import_and_retries_on_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("scope.db");
    let legacy = json!({"a":[1], "b":[2]});
    {
        let e = Engine::open(&path).unwrap();
        let s = e.lock().unwrap();
        s.set_meta("usage_timelines", &legacy).unwrap();
        s.conn.execute_batch("CREATE TRIGGER fail_legacy BEFORE DELETE ON meta WHEN OLD.key='usage_timelines' BEGIN SELECT RAISE(ABORT,'failed'); END;").unwrap();
    }
    {
        let e = Engine::open(&path).unwrap();
        let s = e.lock().unwrap();
        assert_eq!(s.meta("usage_timelines").unwrap(), Some(legacy));
        assert_eq!(
            s.conn
                .query_row("SELECT count(*) FROM usage_contexts", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert!(s.meta::<bool>("usage_contexts_migrated").unwrap().is_none());
        s.conn.execute_batch("DROP TRIGGER fail_legacy").unwrap();
    }
    let e = Engine::open(&path).unwrap();
    let s = e.lock().unwrap();
    assert!(s.meta::<Value>("usage_timelines").unwrap().is_none());
    assert_eq!(s.meta("usage_contexts_migrated").unwrap(), Some(true));
    assert_eq!(
        s.conn
            .query_row("SELECT count(*) FROM usage_contexts", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn v8_upgrade_rolls_back_then_retries_compaction_after_reader_closes() {
    use rusqlite::Connection;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v8.db");
    let legacy = Connection::open(&path).unwrap();
    legacy
        .execute_batch("PRAGMA page_size=4096; PRAGMA journal_mode=WAL;")
        .unwrap();
    legacy
        .execute_batch(include_str!("../src/schema.sql"))
        .unwrap();
    legacy.execute_batch("ALTER TABLE usage_index ADD COLUMN request_metadata TEXT;
        ALTER TABLE usage_index ADD COLUMN model_usage TEXT;
        CREATE TABLE record_sources(device_id TEXT NOT NULL,record_id TEXT NOT NULL,source_path TEXT NOT NULL,PRIMARY KEY(device_id,record_id,source_path));
        CREATE INDEX record_sources_path ON record_sources(source_path);
        CREATE TABLE codex_event_sources(event_id TEXT NOT NULL,source_path TEXT NOT NULL,PRIMARY KEY(event_id,source_path));
        INSERT INTO record_sources VALUES('d','r','a'),('d','r','b');
        INSERT INTO codex_event_sources VALUES('e','a'),('f','a');
        INSERT INTO usage_contexts VALUES('ctx','original','[ 1 ]');
        INSERT INTO codex_source_cache VALUES('a','{ }');
        PRAGMA user_version=8;
        CREATE TRIGGER fail_migration BEFORE UPDATE ON usage_contexts BEGIN SELECT RAISE(ABORT,'test failure'); END;").unwrap();
    assert!(Engine::open(&path).is_err());
    assert_eq!(
        legacy
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        8
    );
    assert_eq!(
        legacy
            .query_row(
                "SELECT source_path FROM record_sources ORDER BY source_path LIMIT 1",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "a"
    );
    assert_eq!(
        legacy
            .query_row("SELECT payload FROM codex_source_cache", [], |r| r
                .get::<_, String>(0))
            .unwrap(),
        "{ }"
    );
    legacy
        .execute_batch("DROP TRIGGER fail_migration; BEGIN; SELECT * FROM usage_contexts;")
        .unwrap();
    let busy = Engine::open(&path).unwrap();
    {
        let s = busy.lock().unwrap();
        assert_eq!(s.schema_version().unwrap(), 10);
        assert_eq!(s.meta("storage_v9_compaction_pending").unwrap(), Some(true));
        assert_eq!(
            s.conn
                .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
    }
    drop(busy);
    drop(legacy);
    let e = Engine::open(&path).unwrap();
    let s = e.lock().unwrap();
    assert!(s
        .meta::<bool>("storage_v9_compaction_pending")
        .unwrap()
        .is_none());
    assert_eq!(
        s.conn
            .query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        16384
    );
    assert_eq!(
        s.conn
            .query_row("SELECT count(*) FROM source_paths", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(s.conn.query_row("SELECT group_concat(path,'') FROM (SELECT path FROM record_sources s JOIN source_paths p ON p.id=s.path_id ORDER BY path)",[],|r|r.get::<_,String>(0)).unwrap(),"ab");
    assert_eq!(s.conn.query_row("SELECT count(*) FROM codex_event_sources s JOIN source_paths p ON p.id=s.path_id WHERE path='a'",[],|r|r.get::<_,i64>(0)).unwrap(),2);
    let (fingerprint, frame): (String, Vec<u8>) = s
        .conn
        .query_row("SELECT fingerprint,payload FROM usage_contexts", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(fingerprint, "original");
    assert_eq!(
        zstd::stream::decode_all(frame.as_slice()).unwrap(),
        b"[ 1 ]"
    );
}

#[test]
fn failed_vacuum_restores_wal_and_keeps_maintenance_pending() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retry.db");
    // The schema can be read, but VACUUM cannot rebuild this optional collation index.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA page_size=4096; CREATE TABLE extra(value TEXT);
        CREATE INDEX extra_value ON extra(value COLLATE NOCASE);
        PRAGMA writable_schema=ON;
        UPDATE sqlite_schema SET sql=replace(sql,'NOCASE','unavailable_collation') WHERE name='extra_value';
        PRAGMA writable_schema=OFF;").unwrap();
    drop(conn);
    {
        let e = Engine::open(&path).unwrap();
        let s = e.lock().unwrap();
        assert_eq!(s.meta("storage_v9_compaction_pending").unwrap(), Some(true));
        assert_eq!(
            s.conn
                .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        assert_eq!(
            s.conn
                .query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            4096
        );
        s.conn.execute_batch("DROP INDEX extra_value").unwrap();
    }
    Engine::compact_database(&path, false).unwrap();
    let e = Engine::open(&path).unwrap();
    let s = e.lock().unwrap();
    assert!(s
        .meta::<bool>("storage_v9_compaction_pending")
        .unwrap()
        .is_none());
    assert_eq!(
        s.conn
            .query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        16384
    );
}
