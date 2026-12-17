//! Read-only OpenCode SQLite snapshots. V2 supersedes migrated V1 sessions.
use super::{files, transcript, Descriptor, HarnessAdapter, ParseResult, TimelineIndex};
use crate::model::{ParsedUsage, Session, Tokens, UsageTiming};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

pub struct OpenCode;

fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".local/share"))
        .join("opencode")
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )?)
}

/// Copied v2 messages receive new IDs but retain their parent's sequence.
/// Resolve the actual last included sequence (not boundary - 1: seq is sparse).
fn fork_cutoffs(conn: &Connection) -> Result<HashMap<String, Result<i64, String>>> {
    let mut result = HashMap::new();
    let has_columns: bool=conn.query_row("SELECT COUNT(*)=2 FROM pragma_table_info('session_v2') WHERE name IN ('fork_session_id','fork_boundary')",[],|r|r.get(0))?;
    if !has_columns {
        return Ok(result);
    }
    let rows=conn.prepare("SELECT id,fork_session_id,fork_boundary FROM session_v2 WHERE fork_session_id IS NOT NULL")?
        .query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?)))?.collect::<Result<Vec<_>,_>>()?;
    for (id, parent, boundary) in rows {
        let cutoff = (|| -> Result<i64> {
            let boundary: Value =
                serde_json::from_str(boundary.as_deref().context("Missing fork boundary")?)?;
            let message = boundary["messageID"]
                .as_str()
                .context("Missing fork message ID")?;
            let seq: i64 = conn
                .query_row(
                    "SELECT seq FROM session_message WHERE session_id=?1 AND id=?2",
                    [&parent, message],
                    |r| r.get(0),
                )
                .optional()?
                .context("Fork parent boundary unavailable")?;
            match boundary["type"].as_str() {
                Some("through") => Ok(seq),
                Some("before") => Ok(conn
                    .query_row(
                        "SELECT MAX(seq) FROM session_message WHERE session_id=?1 AND seq<?2",
                        rusqlite::params![parent, seq],
                        |r| r.get::<_, Option<i64>>(0),
                    )?
                    .unwrap_or(-1)),
                _ => anyhow::bail!("Unsupported fork boundary"),
            }
        })()
        .map_err(|e| format!("OpenCode fork {id}: {e}"));
        result.insert(id, cutoff);
    }
    Ok(result)
}

fn counter(value: &Value, label: &str, required: bool) -> Result<u64> {
    if value.is_null() && !required {
        return Ok(0);
    }
    value
        .as_u64()
        .filter(|n| *n <= 1_000_000_000_000)
        .with_context(|| format!("Missing or invalid OpenCode counter: {label}"))
}

fn part_start(part: &Value) -> Option<i64> {
    if !matches!(part["type"].as_str(), Some("text" | "reasoning")) {
        return None;
    }
    part["time"]["created"]
        .as_i64()
        .or_else(|| part["time"]["start"].as_i64())
}

fn parse_usage(row: &Value, part_starts: Option<&Vec<i64>>) -> Result<Option<ParsedUsage>> {
    let d = &row["data"];
    if d["role"] != "assistant" {
        return Ok(None);
    }
    // Partial streaming messages must be retried, never marked as a complete source.
    anyhow::ensure!(
        d["time"]["completed"].as_i64().is_some(),
        "Assistant message is still incomplete"
    );
    let u = &d["tokens"];
    let reasoning = counter(&u["reasoning"], "reasoning", false)?;
    // OpenCode output excludes reasoning; our output includes that subset.
    let tokens = Tokens {
        input: counter(&u["input"], "input", true)?,
        output: counter(&u["output"], "output", true)?
            .checked_add(reasoning)
            .context("Output overflow")?,
        cache_read: counter(&u["cache"]["read"], "cache.read", false)?,
        cache_write: counter(&u["cache"]["write"], "cache.write", false)?,
        cache_write1h: 0,
        reasoning,
    };
    anyhow::ensure!(
        tokens.total() <= 1_000_000_000_000,
        "OpenCode total exceeds counter limit"
    );
    let reported_cost = if d["cost"].is_null() {
        None
    } else {
        let raw = d["cost"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| d["cost"].to_string());
        let amount = Decimal::from_str(&raw)
            .or_else(|_| Decimal::from_scientific(&raw))
            .context("Invalid OpenCode reported cost")?;
        anyhow::ensure!(
            amount >= Decimal::ZERO && amount < Decimal::from(1_000_000_000u64),
            "Invalid OpenCode reported cost"
        );
        Some(amount.normalize().to_string())
    };
    if tokens.total() == 0 {
        return Ok(None);
    }
    let id = row["id"].as_str().context("Missing message ID")?;
    let session = row["sessionId"].as_str().context("Missing session ID")?;
    let created = d["time"]["created"]
        .as_i64()
        .filter(|t| *t > 0)
        .context("Missing message timestamp")?;
    let model = d["modelID"]
        .as_str()
        .or_else(|| d["model"]["id"].as_str())
        .filter(|s| !s.is_empty())
        .context("Missing OpenCode model")?;
    let completed = d["time"]["completed"].as_i64();
    let streamed = d["time"]["streamed"].as_i64().filter(|end| *end > created);
    let (end, source) = if let Some(end) = streamed {
        (Some(end), "opencode_time_streamed")
    } else {
        (completed, "opencode_time_completed")
    };
    let first = d["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(part_start)
        .chain(part_starts.into_iter().flatten().copied())
        .filter(|t| *t >= created && end.is_some_and(|end| *t <= end))
        .min();
    let timing = end.and_then(|end| {
        UsageTiming::estimate(created, end, first, source, "opencode_content_start")
    });
    Ok(Some(ParsedUsage {
        model_usage: None,
        request_metadata: None,
        provider: crate::providers::parse(
            d["providerID"]
                .as_str()
                .or_else(|| d["model"]["providerID"].as_str()),
        ),
        id: format!("opencode:{session}:{id}"),
        session_id: session.into(),
        native_event_id: id.into(),
        occurred_at: created / 1000,
        model: model.into(),
        tokens,
        reported_cost,
        timing,
    }))
}

impl HarnessAdapter for OpenCode {
    fn descriptor(&self) -> Descriptor {
        let root = std::env::var_os("OPENCODE_DB")
            .map(|p| {
                let p = PathBuf::from(p);
                if p.is_absolute() {
                    p
                } else {
                    data_dir().join(p)
                }
            })
            .unwrap_or_else(data_dir);
        Descriptor {
            id: "opencode",
            name: "OpenCode",
            parser_version: "opencode-sqlite-v4-fork",
            default_roots: vec![root.to_string_lossy().into()],
            usage: true,
            transcript: true,
            delete: false,
        }
    }

    fn discover(&self, root: &Path) -> Result<Vec<PathBuf>> {
        anyhow::ensure!(
            root.exists(),
            "OpenCode source does not exist: {}",
            root.display()
        );
        let path = if root.is_file() {
            root.to_owned()
        } else {
            root.join("opencode.db")
        };
        anyhow::ensure!(
            path.is_file(),
            "OpenCode database not found: {}",
            path.display()
        );
        Ok(vec![path])
    }

    fn read_source(&self, path: &Path) -> Result<(Vec<Value>, String, Vec<String>, bool)> {
        read_events(path, None, false, false)
    }
    fn read_usage_source(&self, path: &Path) -> Result<(Vec<Value>, String, Vec<String>, bool)> {
        read_events(path, None, false, true)
    }
    fn usage_reader_version(&self) -> &'static str {
        "usage-read-v4-opencode-fork"
    }
    fn read_metadata(&self, path: &Path) -> Result<Vec<Session>> {
        Ok(self.sessions(path, &read_events(path, None, true, false)?.0))
    }
    fn read_messages(&self, path: &Path, session: Option<&str>) -> Result<Vec<Value>> {
        let session = session.context("Missing OpenCode session ID")?;
        let (events, _, errors, complete) = read_events(path, Some(session), false, false)?;
        anyhow::ensure!(
            complete && errors.is_empty(),
            "Session contains incomplete or invalid data"
        );
        Ok(self.messages_for_session(&events, Some(session)))
    }

    fn parse(&self, _: &Path, events: &[Value], _: &TimelineIndex) -> Result<ParseResult> {
        let mut out = ParseResult {
            complete: true,
            ..Default::default()
        };
        let mut part_starts: HashMap<(&str, &str), Vec<i64>> = HashMap::new();
        for part in events.iter().filter(|e| e["kind"] == "part") {
            if let (Some(session), Some(message), Some(at)) = (
                part["sessionId"].as_str(),
                part["messageId"].as_str(),
                part_start(&part["data"]),
            ) {
                part_starts.entry((session, message)).or_default().push(at);
            }
        }
        for event in events.iter().filter(|e| e["kind"] == "message") {
            let key = (
                event["sessionId"].as_str().unwrap_or_default(),
                event["id"].as_str().unwrap_or_default(),
            );
            match parse_usage(event, part_starts.get(&key)) {
                Ok(Some(usage)) => out.usage.push(usage),
                Ok(None) => {}
                Err(e) => {
                    out.complete = false;
                    out.diagnostics
                        .push(format!("OpenCode {}: {e}", event["id"]));
                }
            }
        }
        Ok(out)
    }

    fn session(&self, path: &Path, events: &[Value]) -> Option<Session> {
        self.sessions(path, events).into_iter().next()
    }

    fn sessions(&self, path: &Path, events: &[Value]) -> Vec<Session> {
        events
            .iter()
            .filter(|e| e["kind"] == "session")
            .filter_map(|e| {
                let id = e["id"].as_str()?;
                let safe = id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                Some(Session {
                    provider_id: "opencode".into(),
                    session_id: id.into(),
                    title: e["title"].as_str().map(str::to_owned),
                    summary: None,
                    project_dir: e["directory"].as_str().map(str::to_owned),
                    created_at: e["created"].as_i64(),
                    last_active_at: e["updated"].as_i64(),
                    source_path: Some(path.to_string_lossy().into()),
                    resume_command: safe.then(|| format!("opencode --session {id}")),
                    can_delete: false,
                    parent_session_id: None,
                    subagent_name: None,
                    session_kind: crate::model::SessionKind::Root,
                })
            })
            .collect()
    }

    fn messages(&self, _: &[Value]) -> Vec<Value> {
        Vec::new()
    }

    fn messages_for_session(&self, events: &[Value], session: Option<&str>) -> Vec<Value> {
        let mut messages = Vec::new();
        for e in events
            .iter()
            .filter(|e| e["kind"] == "message" && e["sessionId"].as_str() == session)
        {
            let d = &e["data"];
            let role = d["role"].as_str().unwrap_or_default();
            if !["user", "assistant", "system"].contains(&role) {
                continue;
            }
            let mut blocks = Vec::new();
            if let Some(text) = d["text"].as_str().filter(|s| !s.is_empty()) {
                blocks.push(json!({"type":"text","text":text}));
            } else if role == "system" {
                if let Some(text) = d["description"].as_str().filter(|s| !s.is_empty()) {
                    blocks.push(json!({"type":"text","text":text}));
                }
            }
            let parts: Vec<&Value> = if let Some(content) = d["content"].as_array() {
                content.iter().collect()
            } else {
                events
                    .iter()
                    .filter(|p| {
                        p["kind"] == "part"
                            && p["messageId"] == e["id"]
                            && p["sessionId"] == e["sessionId"]
                    })
                    .map(|p| &p["data"])
                    .collect()
            };
            for p in parts {
                match p["type"].as_str().unwrap_or("") {
                    "text" => blocks.push(json!({"type":"text","text":p["text"]})),
                    "reasoning" => blocks.push(json!({"type":"thinking","text":p["text"]})),
                    "tool" => {
                        let id = p["callID"]
                            .as_str()
                            .or_else(|| p["id"].as_str())
                            .unwrap_or("");
                        let state = &p["state"];
                        let name = p["tool"]
                            .as_str()
                            .or_else(|| p["name"].as_str())
                            .unwrap_or("tool");
                        blocks.push(transcript::call(id, name, &state["input"]));
                        if state["status"] == "completed" || state["status"] == "error" {
                            let output = state
                                .get("output")
                                .or_else(|| state.get("content"))
                                .or_else(|| state.get("error"))
                                .unwrap_or(&Value::Null);
                            let mut result =
                                transcript::result(id, output, state["status"] == "error");
                            result["status"] = json!(if state["status"] == "error" {
                                "error"
                            } else {
                                "success"
                            });
                            blocks.push(result);
                        }
                    }
                    _ => {}
                }
            }
            let content = blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let output = d["tokens"]["output"]
                .as_u64()
                .and_then(|n| n.checked_add(d["tokens"]["reasoning"].as_u64().unwrap_or(0)));
            messages.push(json!({"id":e["id"],"role":role,"ts":d["time"]["created"],"content":content,"blocks":blocks,
                "meta":{"model":d.get("modelID").unwrap_or(&d["model"]["id"]),"inputTokens":d["tokens"]["input"],"outputTokens":output}}));
        }
        messages
    }
}

fn instruction_text(key: &str, value: &Value) -> String {
    let body = match (key, value) {
        ("core/instructions", Value::Array(items)) => items
            .iter()
            .filter_map(|item| {
                Some(format!(
                    "# {}\n\n{}",
                    item["path"].as_str()?,
                    item["content"].as_str()?
                ))
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        (_, Value::String(text)) => text.clone(),
        _ => serde_json::to_string_pretty(value).unwrap_or_default(),
    };
    if body.trim().is_empty() {
        String::new()
    } else {
        format!("## {key}\n\n{body}")
    }
}

/// OpenCode stores the live instruction parts separately from the transcript.
/// `initial_values` is the snapshot taken before the first turn; later changes
/// appear as native system messages and must not be folded into this snapshot.
fn instruction_event(conn: &Connection, session: &str) -> Result<Option<Value>> {
    let row = conn
        .query_row(
            "SELECT s.initial_values,s.current_values,v.time_created FROM instruction_state s JOIN session_v2 v ON v.id=s.session_id WHERE s.session_id=?1",
            [session],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((initial, current, created)) = row else {
        return Ok(None);
    };
    let values = serde_json::from_str::<Value>(&initial)
        .ok()
        .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()))
        .or_else(|| serde_json::from_str::<Value>(&current).ok());
    let mut blocks = Vec::new();
    for (key, hash) in values
        .as_ref()
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let Some(hash) = hash.as_str() else { continue };
        let Some(raw) = conn
            .query_row(
                "SELECT value FROM instruction_blob WHERE hash=?1",
                [hash],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            continue;
        };
        let value = serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw));
        let text = instruction_text(key, &value);
        if !text.is_empty() {
            blocks.push(json!({"type":"text","text":text}));
        }
    }
    if blocks.is_empty() {
        return Ok(None);
    }
    Ok(Some(json!({
        "kind":"message",
        "id":format!("opencode:initialization:{session}"),
        "sessionId":session,
        "data":{
            "role":"system",
            "time":{"created":created},
            "content":blocks
        }
    })))
}

fn read_events(
    path: &Path,
    session: Option<&str>,
    metadata_only: bool,
    usage_only: bool,
) -> Result<(Vec<Value>, String, Vec<String>, bool)> {
    let header_filter = if session.is_some() { "WHERE id=?1" } else { "" };
    let message_filter = if session.is_some() {
        "WHERE session_id=?1"
    } else {
        ""
    };
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    let tx = conn.transaction()?;
    let v1 = table_exists(&tx, "message")?;
    let v2 = table_exists(&tx, "session_message")?;
    let sessions_v1 = table_exists(&tx, "session")?;
    let sessions_v2 = table_exists(&tx, "session_v2")?;
    anyhow::ensure!(
        (sessions_v1 || sessions_v2) && (v1 || v2),
        "Unsupported OpenCode SQLite schema"
    );
    let mut events = Vec::new();
    let mut diagnostics = Vec::new();
    let mut session_ids = HashSet::new();
    for (table, exists) in [("session_v2", sessions_v2), ("session", sessions_v1)] {
        if !exists {
            continue;
        }
        let mut stmt = tx.prepare(&format!(
                "SELECT id,title,directory,time_created,time_updated FROM {table} {header_filter} ORDER BY id",
            ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(session), |r| Ok(json!({"kind":"session","id":r.get::<_,String>(0)?,"title":r.get::<_,Option<String>>(1)?,"directory":r.get::<_,String>(2)?,"created":r.get::<_,i64>(3)?,"updated":r.get::<_,i64>(4)?})))?;
        for row in rows {
            let row = row?;
            if session_ids.insert(row["id"].as_str().unwrap_or_default().to_owned()) {
                events.push(row);
            }
        }
    }
    let mut migrated = HashSet::new();
    if let Some(id) = session {
        if sessions_v2
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM session_v2 WHERE id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )?
        {
            migrated.insert(id.to_owned());
        }
    }
    if v2 && !metadata_only {
        let cutoffs = if usage_only {
            fork_cutoffs(&tx)?
        } else {
            HashMap::new()
        };
        for error in cutoffs.values().filter_map(|v| v.as_ref().err()) {
            diagnostics.push(error.clone());
        }
        let mut stmt = tx.prepare(&format!(
                "SELECT id,session_id,type,data,seq FROM session_message {message_filter} ORDER BY session_id,seq,id"
            ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(session), |r| {
            let role: String = r.get(2)?;
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                if usage_only && role != "assistant" {
                    None
                } else {
                    Some(r.get::<_, String>(3)?)
                },
                role,
                r.get::<_, i64>(4)?,
            ))
        })?;
        for row in rows {
            let (id, session, data, role, seq) = row?;
            migrated.insert(session.clone());
            if cutoffs.get(&session).is_some_and(|cutoff| match cutoff {
                Ok(bound) => seq <= *bound,
                Err(_) => true,
            }) {
                continue;
            }
            let Some(data) = data else { continue };
            let parsed = if usage_only {
                super::usage_read::opencode(&data, false)
            } else {
                serde_json::from_str::<Value>(&data).map_err(Into::into)
            };
            match parsed {
                Ok(mut data) if data.is_object() => {
                    data["role"] = json!(role);
                    events.push(json!({"kind":"message","id":id,"sessionId":session,"data":data}));
                }
                Ok(_) => diagnostics.push(format!("OpenCode message {id}: expected an object")),
                Err(e) => diagnostics.push(format!("OpenCode message {id}: {e}")),
            }
        }
    }
    if v1 && !metadata_only {
        let legacy_filter = if v2 && session.is_none() {
            "WHERE session_id NOT IN (SELECT session_id FROM session_message WHERE session_id IS NOT NULL)"
        } else {
            message_filter
        };
        let mut stmt = tx.prepare(&format!(
                "SELECT id,session_id,data FROM message {legacy_filter} ORDER BY session_id,time_created,id"
            ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(session), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, session, data) = row?;
            if migrated.contains(&session) {
                continue;
            }
            let parsed = if usage_only {
                super::usage_read::opencode(&data, false)
            } else {
                serde_json::from_str::<Value>(&data).map_err(Into::into)
            };
            match parsed {
                Ok(data) if data.is_object() => {
                    events.push(json!({"kind":"message","id":id,"sessionId":session,"data":data}))
                }
                Ok(_) => diagnostics.push(format!("OpenCode message {id}: expected an object")),
                Err(e) => diagnostics.push(format!("OpenCode message {id}: {e}")),
            }
        }
        if table_exists(&tx, "part")? {
            let mut stmt = tx.prepare(&format!("SELECT id,message_id,session_id,data FROM part {legacy_filter} ORDER BY session_id,time_created,id"))?;
            let rows = stmt.query_map(rusqlite::params_from_iter(session), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for row in rows {
                let (id, message, session, data) = row?;
                if migrated.contains(&session) {
                    continue;
                }
                let parsed = if usage_only {
                    super::usage_read::opencode(&data, true)
                } else {
                    serde_json::from_str::<Value>(&data).map_err(Into::into)
                };
                match parsed {
                        Ok(data) if data.is_object() => events.push(json!({"kind":"part","id":id,"messageId":message,"sessionId":session,"data":data})),
                        Ok(_) => diagnostics.push(format!("OpenCode part {id}: expected an object")),
                        Err(e) => diagnostics.push(format!("OpenCode part {id}: {e}")),
                    }
            }
        }
    }
    if !metadata_only
        && !usage_only
        && table_exists(&tx, "instruction_state")?
        && table_exists(&tx, "instruction_blob")?
    {
        let ids = match session {
            Some(id) => vec![id.to_owned()],
            None => tx
                .prepare("SELECT session_id FROM instruction_state ORDER BY session_id")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?,
        };
        let mut initialization = Vec::new();
        for id in ids {
            if let Some(event) = instruction_event(&tx, &id)? {
                initialization.push(event);
            }
        }
        initialization.append(&mut events);
        events = initialization;
    }
    tx.commit()?;
    let fingerprint = files::hash(&serde_json::to_vec(&events)?);
    let complete = diagnostics.is_empty();
    Ok((events, fingerprint, diagnostics, complete))
}
