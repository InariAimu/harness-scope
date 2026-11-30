//! Versioned readings shared by balance and quota consumers. Historical source
//! payloads keep their original representation and observation identity.
use super::*;
use serde_json::Value;

pub const VERSION: u8 = 1;

fn rows<'a>(data: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    data[key].as_array().into_iter().flatten()
}

fn quota(w: &Value, group: &Value, name: &Value, plan: &Value, kind: &str) -> Value {
    json!({"id":w["id"],"name":w["name"].as_str().or(w["id"].as_str()),
        "groupId":group,"groupName":name,"planType":plan,"windowType":kind,
        "usedPercent":w["usedPercent"],"status":w["status"],
        "durationMinutes":w["durationMinutes"],"resetsAt":w["resetsAt"]})
}

pub fn project(data: &Value) -> Value {
    if data["kind"] == "subscriptionMetrics" {
        return json!({"version":data["version"],"balances":data["balances"],"windows":data["windows"]});
    }
    let mut balances = Vec::new();
    let mut windows = Vec::new();
    match data["kind"].as_str() {
        Some("balance") => {
            for b in rows(data, "balances") {
                balances.push(
                    json!({"id":b["currency"],"name":b["currency"],"unit":b["currency"],
                "remaining":b["total"],"purchased":b["toppedUp"],"granted":b["granted"],
                "available":data["available"]}),
                );
            }
        }
        Some("quota") => {
            for w in rows(data, "windows") {
                let kind = if w["id"] == "rolling" {
                    "rolling"
                } else {
                    "fixed"
                };
                windows.push(quota(w, &Value::Null, &Value::Null, &Value::Null, kind));
            }
        }
        Some("codexQuota") => {
            for b in rows(data, "buckets") {
                let plan = b["planType"].as_str().or(data["planType"].as_str());
                for w in rows(b, "windows") {
                    windows.push(quota(w, &b["id"], &b["name"], &json!(plan), "fixed"));
                }
                let credits = &b["credits"];
                if credits.is_object() {
                    balances.push(json!({"id":"credits","groupId":b["id"],"name":"Credits",
                    "unit":"credits","remaining":credits["balance"],"unlimited":credits["unlimited"],
                    "available":credits["hasCredits"],"planType":plan}));
                }
            }
        }
        Some("antigravityQuota") => {
            for group in rows(data, "groups") {
                // The CLI's group ID is the first returned window, so use the stable group name.
                for w in rows(group, "windows") {
                    windows.push(quota(
                        w,
                        &group["name"],
                        &group["name"],
                        &Value::Null,
                        "fixed",
                    ));
                }
            }
        }
        Some("customUsage") => {
            for item in rows(data, "items") {
                let name = item["planName"].as_str().or(item["id"].as_str());
                if ["remaining", "used", "total"]
                    .iter()
                    .any(|key| !item[key].is_null())
                {
                    balances.push(json!({"id":item["id"],"name":name,"unit":item["unit"],
                    "remaining":item["remaining"],"used":item["used"],"total":item["total"],
                    "resetsAt":item["resetsAt"],"windowType":item["windowType"]}));
                }
                if let Some(used) = item["usedPercent"]
                    .as_str()
                    .and_then(|s| s.parse::<f64>().ok())
                {
                    windows.push(json!({"id":item["id"],"name":name,"groupId":null,"groupName":null,
                    "planType":item["planName"],"windowType":item["windowType"],"total":item["total"],
                    "unit":item["unit"],"usedPercent":used,"status":"ok","resetsAt":item["resetsAt"],
                    "durationMinutes":item["durationMinutes"]}));
                }
            }
        }
        _ => {}
    }
    json!({"version":VERSION,"balances":balances,"windows":windows})
}

/// A balance or nominal quota change can affect a window even when its own
/// percentage appears monotone (e.g. a changed package size or a credit top-up).
pub(super) fn balance_boundary(before: &Value, after: &Value, group: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (before.as_array(), after.as_array()) else {
        return true;
    };
    let relevant = |item: &&Value| item["groupId"].is_null() || item["groupId"].as_str() == group;
    let a: Vec<_> = a.iter().filter(relevant).collect();
    let b: Vec<_> = b.iter().filter(relevant).collect();
    if a.len() != b.len() {
        return true;
    }
    a.iter().any(|x| {
        let Some(y) = b
            .iter()
            .find(|y| y["id"] == x["id"] && y["unit"] == x["unit"] && y["groupId"] == x["groupId"])
        else {
            return true;
        };
        if [
            "available",
            "unlimited",
            "total",
            "windowType",
            "resetsAt",
            "planType",
        ]
        .iter()
        .any(|f| x[f] != y[f])
        {
            return true;
        }
        ["remaining", "purchased", "granted", "used"]
            .iter()
            .any(|f| {
                if x[f].is_null() && y[f].is_null() {
                    return false;
                }
                let decimal = |v: &Value| v.as_str().and_then(|s| s.parse::<Decimal>().ok());
                match (decimal(&x[f]), decimal(&y[f])) {
                    (Some(old), Some(new)) => {
                        if *f == "used" {
                            new < old
                        } else {
                            new > old
                        }
                    }
                    _ => x[f] != y[f],
                }
            })
    })
}

/// Companion quota resets and replenishments also delimit a balance measurement.
pub(super) fn window_boundary(before: &Value, after: &Value, group: Option<&str>) -> bool {
    let relevant = |w: &&Value| w["groupId"].is_null() || w["groupId"].as_str() == group;
    let a: Vec<_> = before
        .as_array()
        .into_iter()
        .flatten()
        .filter(relevant)
        .collect();
    let b: Vec<_> = after
        .as_array()
        .into_iter()
        .flatten()
        .filter(relevant)
        .collect();
    a.len() != b.len()
        || a.iter().any(|x| {
            let Some(y) = b
                .iter()
                .find(|y| x["id"] == y["id"] && x["groupId"] == y["groupId"])
            else {
                return true;
            };
            [
                "unit",
                "total",
                "durationMinutes",
                "planType",
                "windowType",
                "resetsAt",
            ]
            .iter()
            .any(|field| x[field] != y[field])
                || !matches!(x["status"].as_str(), Some("ok" | "rate-limited"))
                || !matches!(y["status"].as_str(), Some("ok" | "rate-limited"))
                || x["usedPercent"]
                    .as_f64()
                    .zip(y["usedPercent"].as_f64())
                    .is_none_or(|(old, new)| new < old)
        })
}
