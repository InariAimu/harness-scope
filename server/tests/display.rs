use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use chrono::{TimeZone, Utc};
use harness_scope_core::{
    model::{Cost, UsageRecord},
    query::display,
    Engine,
};
use harness_scope_service::{server_router, server_router_with_display};
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

const SYNC: &str = "sync-only-token-for-integration-test";
const DISPLAY: &str = "display-only-token-for-integration-test";
async fn get(r: &Router, url: &str, key: &str) -> (StatusCode, Value) {
    let res = r
        .clone()
        .oneshot(
            Request::builder()
                .uri(url)
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let body = to_bytes(res.into_body(), 2_000_000).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}
#[tokio::test]
async fn display_permissions_and_utc8_all_device_buckets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("server.db");
    let engine = Arc::new(Engine::open_sync_server(&path).unwrap());
    let old = server_router(engine.clone(), SYNC.into()).unwrap();
    let endpoint = "/v1/display/snapshot";
    assert_eq!(get(&old, endpoint, DISPLAY).await.0, StatusCode::NOT_FOUND);
    assert!(server_router_with_display(engine.clone(), SYNC.into(), Some(SYNC.into())).is_err());
    let router =
        server_router_with_display(engine.clone(), SYNC.into(), Some(DISPLAY.into())).unwrap();
    assert_eq!(
        get(&router, endpoint, SYNC).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get(&router, "/v1/subscriptions/changes", DISPLAY).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get(&router, "/v1/changes", DISPLAY).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get(&router, "/v1/subscriptions/changes", SYNC).await.0,
        StatusCode::OK
    );
    let (status, empty) = get(&router, endpoint, DISPLAY).await;
    assert_eq!(status, StatusCode::OK);
    assert!(empty.get("usageToday").is_none());
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap();
    let start = now.timestamp() - 16 * 3600;
    {
        let store = engine.lock().unwrap();
        for id in ["empty", "active"] {
            store
                .conn
                .execute(
                    "insert into shared_subscriptions(id,provider,name) values(?1,'deepseek',?1)",
                    [id],
                )
                .unwrap();
        }
        for (seq, ts, money) in [(1, 3000, "20"), (2, 2000, "99"), (3, 3000, "17")] {
            let obs = json!({"subscriptionId":"active","observedAtMs":ts,"data":{"kind":"balance","available":true,"balances":[{"currency":"CNY","total":money}]}});
            store
                .conn
                .execute(
                    "insert into server_subscription_observations(seq,id,payload) values(?1,?2,?3)",
                    params![seq, seq.to_string(), obs.to_string()],
                )
                .unwrap();
        }
        for (device, id, t, count, deleted) in [
            ("a", "previous", start - 1, 100, false),
            ("a", "one", start, 2, false),
            ("b", "one", start + 3600, 5, false),
            ("b", "removed", start + 3, 99, true),
            ("c", "future", now.timestamp() + 1, 99, false),
        ] {
            let rec:UsageRecord=serde_json::from_value(json!({"deviceId":device,"id":id,"harness":"codex","parserVersion":"1","occurredAt":t,"model":"fixture","grain":"event","count":count,
                "tokens":{"input":3,"output":2,"cacheRead":5,"cacheWrite":0},"cost":Cost::default(),"recordSource":"session","revision":2,"deleted":deleted})).unwrap();
            store
                .conn
                .execute(
                    "insert into server_facts(device_id,id,revision,payload,occurred_at) values(?1,?2,2,?3,?4)",
                    params![device, id, serde_json::to_string(&rec).unwrap(),t],
                )
                .unwrap();
        }
    }
    let result = display::snapshot(&path, true, None, now).unwrap();
    let d = &result["usageToday"];
    assert_eq!(d["scope"], "all");
    assert_eq!(d["date"], "2026-12-01");
    assert_eq!(d["totalRequests"], 7);
    assert_eq!(d["realTotalTokens"], 20);
    assert_eq!(d["cacheHitRate"], 0.625);
    assert_eq!(d["hours"][0]["requests"], 2);
    assert_eq!(d["hours"][1]["requests"], 5);
    assert_eq!(d["hours"][2]["requests"], 0);
    assert!(d["hours"][17].is_null());
    assert_eq!(result["subscriptions"][0]["balances"][0]["remaining"], "17");
    assert!(result["subscriptions"][1]["observedAtMs"].is_null());
    assert_eq!(
        display::snapshot(&path, true, Some("b"), now).unwrap()["usageToday"]["totalRequests"],
        5
    );
}
