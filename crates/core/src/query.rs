use crate::{
    model::*,
    query_store::{Row, Selection},
    store::Store,
};
use anyhow::{Context, Result};
use chrono::{Datelike, TimeZone};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::BTreeMap, str::FromStr};

pub mod display;
pub(crate) mod range_cache;
mod speed;

struct SummaryValue<'a> {
    model_usage: Option<&'a crate::model_usage::ModelUsage>,
    cache_breakdown_unknown: bool,
    tokens: &'a Tokens,
    count: u64,
    amount: Option<&'a str>,
    status: Option<u16>,
    converted: bool,
    subscription: bool,
}
pub fn summary(records: &[UsageRecord]) -> Value {
    aggregate(records.iter().map(record_value))
}
fn record_value(r: &UsageRecord) -> SummaryValue<'_> {
    SummaryValue {
        model_usage: r.model_usage.as_ref(),
        cache_breakdown_unknown: r.harness == "lmstudio"
            || r.model_usage
                .as_ref()
                .is_some_and(|m| !m.cache_breakdown_known),
        tokens: &r.tokens,
        count: r.count,
        amount: r.cost.amount_usd.as_deref(),
        status: r.status_code,
        converted: r
            .cost
            .conversion
            .as_ref()
            .is_some_and(|c| c.units_per_usd.is_some()),
        subscription: r.cost.billing_basis.as_deref() == Some("subscription_usage"),
    }
}
pub(crate) fn summary_rows(records: &[Row]) -> Value {
    aggregate(records.iter().map(|r| {
        SummaryValue {
            model_usage: r.model_usage.as_ref(),
            cache_breakdown_unknown: r.harness == "lmstudio"
                || r.model_usage
                    .as_ref()
                    .is_some_and(|m| !m.cache_breakdown_known),
            tokens: &r.tokens,
            count: r.count,
            amount: r.amount.as_deref(),
            status: r.status_code,
            converted: r.converted,
            subscription: r.billing_basis.as_deref() == Some("subscription_usage"),
        }
    }))
}
fn aggregate<'a>(records: impl Iterator<Item = SummaryValue<'a>>) -> Value {
    let mut total = SummaryAccumulator::default();
    for r in records {
        total.add(r);
    }
    total.finish()
}

#[derive(Default)]
struct SummaryAccumulator {
    model_usage_count: u64,
    incomplete_usage_count: u64,
    upper_bound_count: u64,
    priced_request_count: u64,
    request_cost: Decimal,
    cache_breakdown_unknown: bool,
    cache_hit_rate_input_tokens: u64,
    cache_hit_rate_read_tokens: u64,
    tokens: Tokens,
    count: u64,
    cost: Decimal,
    known: u64,
    success: u64,
    unpriced: u64,
    unpriced_tokens: u64,
    converted: bool,
    subscription: u64,
}
impl SummaryAccumulator {
    fn add_row(&mut self, r: &Row) {
        self.add(SummaryValue {
            model_usage: r.model_usage.as_ref(),
            cache_breakdown_unknown: r.harness == "lmstudio"
                || r.model_usage
                    .as_ref()
                    .is_some_and(|m| !m.cache_breakdown_known),
            tokens: &r.tokens,
            count: r.count,
            amount: r.amount.as_deref(),
            status: r.status_code,
            converted: r.converted,
            subscription: r.billing_basis.as_deref() == Some("subscription_usage"),
        });
    }
    fn add(&mut self, r: SummaryValue<'_>) {
        self.cache_breakdown_unknown |= r.cache_breakdown_unknown;
        if !r.cache_breakdown_unknown {
            self.cache_hit_rate_input_tokens +=
                r.tokens.input + r.tokens.cache_read + r.tokens.cache_write;
            self.cache_hit_rate_read_tokens += r.tokens.cache_read;
        }
        let model_count = u64::from(r.model_usage.is_some());
        self.model_usage_count += model_count;
        self.incomplete_usage_count += u64::from(r.model_usage.is_some_and(|m| !m.usage_available));
        self.upper_bound_count += u64::from(
            r.model_usage
                .is_some_and(|m| m.estimate_status == "upper_bound"),
        );
        if r.model_usage.is_none() {
            if let Some(amount) = r.amount.and_then(|s| Decimal::from_str(s).ok()) {
                self.request_cost += amount;
                self.priced_request_count += r.count;
            }
        }
        self.count += r.count;
        self.tokens.input += r.tokens.input;
        self.tokens.output += r.tokens.output;
        self.tokens.cache_read += r.tokens.cache_read;
        self.tokens.cache_write += r.tokens.cache_write;
        self.cost += r
            .amount
            .and_then(|s| Decimal::from_str(s).ok())
            .unwrap_or_default();
        self.converted |= r.converted;
        if r.subscription {
            self.subscription += r.count;
        }
        if let Some(status) = r.status {
            self.known += r.count;
            if (200..300).contains(&status) {
                self.success += r.count
            }
        }
        if r.amount.is_none() {
            self.unpriced += r.count + model_count;
            self.unpriced_tokens += r.tokens.total();
        }
    }
    fn merge(&mut self, other: &Self) {
        self.model_usage_count += other.model_usage_count;
        self.incomplete_usage_count += other.incomplete_usage_count;
        self.upper_bound_count += other.upper_bound_count;
        self.priced_request_count += other.priced_request_count;
        self.request_cost += other.request_cost;
        self.cache_hit_rate_input_tokens += other.cache_hit_rate_input_tokens;
        self.cache_hit_rate_read_tokens += other.cache_hit_rate_read_tokens;
        self.count += other.count;
        self.cost += other.cost;
        self.known += other.known;
        self.success += other.success;
        self.unpriced += other.unpriced;
        self.unpriced_tokens += other.unpriced_tokens;
        self.subscription += other.subscription;
        self.tokens.input += other.tokens.input;
        self.tokens.output += other.tokens.output;
        self.tokens.cache_read += other.tokens.cache_read;
        self.tokens.cache_write += other.tokens.cache_write;
        self.cache_breakdown_unknown |= other.cache_breakdown_unknown;
        self.converted |= other.converted;
    }
    fn finish(&self) -> Value {
        let t = &self.tokens;
        let cacheable = self.cache_hit_rate_input_tokens;
        let units = self.count + self.model_usage_count;
        json!({
            "totalRequests":self.count, "modelUsageCount":self.model_usage_count,
            "incompleteUsageCount":self.incomplete_usage_count, "upperBoundCount":self.upper_bound_count,
            "totalCost":self.cost.normalize().to_string(), "requestCostUsd":self.request_cost.normalize().to_string(),
            "pricedRequestCount":self.priced_request_count,
            "totalInputTokens":t.input, "totalOutputTokens":t.output,
            "totalCacheReadTokens":t.cache_read, "totalCacheCreationTokens":t.cache_write,
            "successRate":if self.known>0 {Some(self.success as f64/self.known as f64*100.)}else{None},
            "realTotalTokens":t.total(),
            "cacheHitRate":if cacheable>0{Some(self.cache_hit_rate_read_tokens as f64/cacheable as f64)}else if self.cache_breakdown_unknown{None}else{Some(0.)},
            "cacheHitRateInputTokens":cacheable,
            "cacheHitRateReadTokens":self.cache_hit_rate_read_tokens,
            "cacheBreakdownKnown":!self.cache_breakdown_unknown,
            "unpricedCount":self.unpriced, "unpricedTokens":self.unpriced_tokens,
            "pricedCount":units-self.unpriced, "knownStatusCount":self.known,
            "subscriptionUsageCount":self.subscription, "costConverted":self.converted
        })
    }
}
fn provider(record: &UsageRecord) -> String {
    crate::providers::name(record)
}
#[derive(Default)]
struct TimingAccumulator {
    output: u64,
    duration: i64,
    speed_samples: u64,
    decode_output: u64,
    decode_duration: i64,
    decode_samples: u64,
    durations: usize,
    duration_sum: f64,
    firsts: Vec<i64>,
}
impl TimingAccumulator {
    fn add(&mut self, r: &Row, end_to_end: bool) {
        if let Some(t) = r
            .timing
            .as_ref()
            .filter(|_| r.grain == "event" && r.record_source == "session")
        {
            self.durations += 1;
            self.duration_sum += t.duration_ms as f64;
            let speed = display_speed(&r.harness, t, r.tokens.output, end_to_end);
            if speed.eligible {
                let ms = speed.duration_ms.expect("eligible speed duration");
                if speed.basis == crate::timing::SpeedBasis::Decode {
                    self.decode_output = self.decode_output.saturating_add(r.tokens.output);
                    self.decode_duration = self.decode_duration.saturating_add(ms);
                    self.decode_samples += 1;
                } else {
                    self.output = self.output.saturating_add(r.tokens.output);
                    self.duration = self.duration.saturating_add(ms);
                    self.speed_samples += 1;
                }
            }
            if let Some(first) = t.first_token_ms {
                self.firsts.push(first);
            }
        }
    }
    fn finish(mut self) -> Value {
        self.firsts.sort_unstable();
        let n = self.firsts.len();
        let median = if n == 0 {
            None
        } else {
            Some((self.firsts[(n - 1) / 2] as f64 + self.firsts[n / 2] as f64) / 2.)
        };
        json!({"speedOutputTokens":0,"speedGenerationMs":0,"estDecodeSpeedOutputTokens":self.decode_output,"estDecodeSpeedGenerationMs":self.decode_duration,"estDecodeSpeedSampleCount":self.decode_samples,"estSpeedOutputTokens":self.output,"estSpeedDurationMs":self.duration,"estSpeedSampleCount":self.speed_samples,"firstTokenMedianMs":null,"estFirstTokenMedianMs":median,"estFirstTokenSampleCount":n,"timingSampleCount":self.durations,"avgLatencyMs":if self.durations == 0 {None}else{Some(self.duration_sum/self.durations as f64)}})
    }
}
fn display_speed(
    harness: &str,
    timing: &UsageTiming,
    output: u64,
    end_to_end: bool,
) -> crate::timing::SpeedEstimate {
    if end_to_end {
        crate::timing::speed_estimate_for_display(timing, output, true)
    } else {
        crate::timing::speed_estimate(harness, timing, output)
    }
}

fn log(r: &UsageRecord, timing: Option<&UsageTiming>, end_to_end: bool) -> Value {
    let mut v = json!({"requestId":format!("{}|{}",r.device_id,r.id),"providerId":provider(r),"providerName":provider(r),"appType":r.harness,"model":r.model,"requestModel":r.model,"pricingModel":r.cost.pricing_model,"costMultiplier":"1","inputTokens":r.tokens.input,"outputTokens":r.tokens.output,"cacheReadTokens":r.tokens.cache_read,"cacheCreationTokens":r.tokens.cache_write,"inputCostUsd":"0","outputCostUsd":"0","cacheReadCostUsd":"0","cacheCreationCostUsd":"0","totalCostUsd":r.cost.amount_usd,"isStreaming":false,"latencyMs":null,"firstTokenMs":null,"durationMs":null,"statusCode":r.status_code,"createdAt":r.occurred_at,"dataSource":"harness_scope","deviceId":r.device_id,"costSource":r.cost.method,"priceSource":r.cost.price_source,"pricingSnapshot":r.cost.snapshot,"recordSource":r.record_source});
    v["reasoningTokens"] = json!(r.tokens.reasoning);
    v["modelUsage"] = json!(r.model_usage);
    if r.model_usage.is_some() {
        for key in [
            "inputCostUsd",
            "outputCostUsd",
            "cacheReadCostUsd",
            "cacheCreationCostUsd",
        ] {
            v[key] = Value::Null;
        }
    }
    if let Some(t) = timing.filter(|_| r.grain == "event" && r.record_source == "session") {
        v["latencyMs"] = json!(t.duration_ms);
        v["durationMs"] = json!(t.duration_ms);
        v["firstTokenMs"] = json!(t.first_token_ms);
        v["timingMethod"] = json!(if (r.harness == "lmstudio"
            && t.duration_source == "lmstudio_prediction_stats")
            || (r.harness == "antigravity" && t.duration_source == "antigravity_chat_model")
        {
            "reported"
        } else {
            "estimated"
        });
        v["timingSource"] = json!(t.duration_source);
        v["firstTokenSource"] = json!(t.first_token_source);
        v["estimatedSpeed"] = json!(display_speed(&r.harness, t, r.tokens.output, end_to_end));
    }
    v["nativeProvider"] = json!(r.provider);
    v["providerDisplayName"] = json!(r
        .model_usage
        .as_ref()
        .and_then(|m| m.provider.as_ref())
        .map(|p| p.display_name()));
    v["requestMetadata"] = json!(r.request_metadata);
    v["billingBasis"] = json!(r.cost.billing_basis);
    v["costConverted"] = json!(r
        .cost
        .conversion
        .as_ref()
        .is_some_and(|c| c.units_per_usd.is_some()));
    v["costConversion"] = json!(r.cost.conversion);
    v["pricingContext"] = json!(r.cost.context);
    v["pricingRuleVersion"] = json!(r.cost.rule_version);
    if let Some(p) = &r.cost.snapshot {
        let rate = if p.currency == "USD" {
            Some(Decimal::ONE)
        } else {
            r.cost
                .conversion
                .as_ref()
                .and_then(|c| c.units_per_usd.as_deref())
                .and_then(|s| Decimal::from_str(s).ok())
        };
        if let (Some(rate), Ok(parts)) = (rate, crate::pricing::components(&r.tokens, p)) {
            for (key, amount) in [
                "inputCostUsd",
                "outputCostUsd",
                "cacheReadCostUsd",
                "cacheCreationCostUsd",
            ]
            .into_iter()
            .zip(parts)
            {
                v[key] = json!((amount / rate).normalize().to_string());
            }
        }
    }
    v
}

// CC Switch v4.0.15 uses range-relative hourly buckets and local calendar days,
// including zero buckets. See third_party/UPSTREAM.md for source provenance.
#[derive(Default)]
struct TrendAccumulator {
    summary: SummaryAccumulator,
    models: BTreeMap<String, SummaryAccumulator>,
}

impl TrendAccumulator {
    fn add_row(&mut self, row: &Row) {
        self.summary.add_row(row);
        self.models
            .entry(row.model.clone())
            .or_default()
            .add_row(row);
    }
    fn merge(&mut self, other: &Self) {
        self.summary.merge(&other.summary);
        for (model, summary) in &other.models {
            self.models.entry(model.clone()).or_default().merge(summary);
        }
    }
}

fn trends(
    store: &Store,
    selection: &Selection,
    start: i64,
    end: i64,
    timezone: chrono_tz::Tz,
) -> Result<Value> {
    anyhow::ensure!(start <= end, "Start time must not exceed end time");
    let local = |ts| {
        timezone
            .timestamp_opt(ts, 0)
            .single()
            .context("Invalid trend timestamp")
    };
    let hourly = end.saturating_sub(start) <= 86_400;
    let start_day = local(start)?.date_naive();
    let end_day = local(end)?.date_naive();
    let count = if hourly {
        ((end - start + 3599) / 3600).max(1)
    } else {
        end_day.signed_duration_since(start_day).num_days() + 1
    };
    let bucket_for = |at: i64| {
        if hourly {
            (at.saturating_sub(start) / 3600).min(count - 1)
        } else {
            timezone.timestamp_opt(at, 0).single().map_or(-1, |d| {
                d.date_naive().signed_duration_since(start_day).num_days()
            })
        }
    };
    let mut groups = if let Some(groups) =
        range_cache::aggregate(store, selection, timezone, start, end, bucket_for)?
    {
        groups
    } else {
        let mut groups = BTreeMap::<i64, TrendAccumulator>::new();
        selection.visit_rows(store, false, false, |r| {
            if legacy_allowed(
                &r.grain,
                r.legacy_date.as_deref(),
                r.legacy_timezone.as_deref(),
                start,
                end,
                timezone,
            ) {
                let key = bucket_for(r.occurred_at);
                if (0..count).contains(&key) {
                    groups.entry(key).or_default().add_row(&r);
                }
            }
            Ok(())
        })?;
        groups
    };
    let mut rows = Vec::new();
    for bucket in 0..count {
        let date = if hourly {
            local(start + bucket * 3600)?.to_rfc3339()
        } else {
            let day = start_day
                .checked_add_signed(chrono::Duration::days(bucket))
                .context("Invalid trend day")?;
            // Some zones advance the clock at midnight. Use the first valid minute
            // of the day; a wholly skipped civil date has no time bucket.
            let first = (0..1440).find_map(|minute| {
                timezone
                    .from_local_datetime(&day.and_hms_opt(minute / 60, minute % 60, 0).unwrap())
                    .earliest()
            });
            let Some(first) = first else {
                continue;
            };
            first.to_rfc3339()
        };
        let group = groups.remove(&bucket).unwrap_or_default();
        let s = group.summary.finish();
        let model_breakdown: Vec<Value> = group.models
            .into_iter()
            .map(|(model, summary)| {
                let s = summary.finish();
                json!({"model":model,"requestCount":s["totalRequests"],"modelUsageCount":s["modelUsageCount"],"upperBoundCount":s["upperBoundCount"],"incompleteUsageCount":s["incompleteUsageCount"],"totalTokens":s["realTotalTokens"],"totalCost":s["totalCost"],"costConverted":s["costConverted"],"unpricedCount":s["unpricedCount"],"pricedCount":s["pricedCount"],"unpricedTokens":s["unpricedTokens"]})
            })
            .collect();
        rows.push(json!({"date":date,"requestCount":s["totalRequests"],"modelUsageCount":s["modelUsageCount"],"upperBoundCount":s["upperBoundCount"],"incompleteUsageCount":s["incompleteUsageCount"],"totalCost":s["totalCost"],"costConverted":s["costConverted"],"totalTokens":s["realTotalTokens"],"totalInputTokens":s["totalInputTokens"],"totalOutputTokens":s["totalOutputTokens"],"totalCacheCreationTokens":s["totalCacheCreationTokens"],"totalCacheReadTokens":s["totalCacheReadTokens"],"modelBreakdown":model_breakdown,"unpricedCount":s["unpricedCount"],"pricedCount":s["pricedCount"],"unpricedTokens":s["unpricedTokens"],"cacheBreakdownKnown":s["cacheBreakdownKnown"]}));
    }
    Ok(json!(rows))
}

pub fn query(store: &Store, kind: &str, args: &Value) -> Result<Value> {
    let timezone: chrono_tz::Tz = store.config()?.timezone.parse()?;
    let end_to_end = matches!(kind, "logs" | "detail" | "models" | "providers")
        && store
            .meta::<UsageDisplaySettings>("usage_display")?
            .and_then(|settings| settings.speed_calculation)
            .as_deref()
            == Some("end_to_end");
    let (start, end) = if kind == "todaySummary" {
        let day = chrono::Utc::now().with_timezone(&timezone).date_naive();
        let midnight = |day: chrono::NaiveDate| {
            timezone
                .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
                .earliest()
                .map(|t| t.timestamp())
                .ok_or_else(|| anyhow::anyhow!("Invalid local midnight"))
        };
        (midnight(day)?, midnight(day.succ_opt().unwrap())? - 1)
    } else if matches!(kind, "trends" | "speedTrends" | "speedDaily") {
        let end = args["endDate"]
            .as_i64()
            .unwrap_or_else(|| chrono::Utc::now().timestamp());
        (
            args["startDate"].as_i64().unwrap_or_else(|| {
                if kind == "speedDaily" {
                    0
                } else {
                    end.saturating_sub(86_400)
                }
            }),
            end,
        )
    } else {
        (
            args["startDate"].as_i64().unwrap_or(0),
            args["endDate"].as_i64().unwrap_or(i64::MAX),
        )
    };
    let mut selection = Selection::new(store, args, start, end)?;
    if kind == "hasUsage" {
        let mut stmt = store.conn.prepare_cached(&format!(
            "SELECT u.grain,u.legacy_date,u.legacy_timezone FROM usage_rows u WHERE {}",
            selection.sql
        ))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(selection.params.iter()))?;
        while let Some(row) = rows.next()? {
            let grain: String = row.get(0)?;
            let date: Option<String> = row.get(1)?;
            let zone: Option<String> = row.get(2)?;
            if legacy_allowed(
                &grain,
                date.as_deref(),
                zone.as_deref(),
                start,
                end,
                timezone,
            ) {
                return Ok(json!(true));
            }
        }
        return Ok(json!(false));
    }
    if kind == "logs" {
        return logs(store, &selection, args, (start, end), end_to_end);
    }
    if kind == "detail" {
        selection
            .sql
            .push_str(" AND substr(u.device_id||'|'||u.id,-16)=substr(?,-16)");
        selection
            .params
            .push(args["requestId"].as_str().unwrap_or("").to_owned().into());
        selection.equal(
            "u.device_id||'|'||u.id",
            args["requestId"].as_str().unwrap_or(""),
        );
        if let Some(device) = args["deviceId"].as_str() {
            selection.equal("u.device_id", device);
        }
        return detail(store, &selection, end_to_end);
    }
    if kind == "firstDate" {
        return first_date(store, &selection, start, end, timezone);
    }
    match kind {
        "models" | "providers" => grouped_stats(
            store,
            &selection,
            kind == "models",
            start,
            end,
            timezone,
            end_to_end,
        ),
        "trends" => trends(store, &selection, start, end, timezone),
        "speedTrends" => speed::trends(store, &selection, start, end),
        "speedDaily" => speed::daily(store, &selection, start, end, timezone),
        "summary" | "todaySummary" | "summaryByApp" | "sources" => {
            if matches!(kind, "summary" | "todaySummary") {
                if let Some(mut groups) =
                    range_cache::aggregate(store, &selection, timezone, start, end, |_| 0)?
                {
                    return Ok(groups.remove(&0).unwrap_or_default().summary.finish());
                }
            }
            let mut groups: BTreeMap<String, SummaryAccumulator> = BTreeMap::new();
            if matches!(kind, "summary" | "todaySummary") {
                groups.insert(String::new(), SummaryAccumulator::default());
            }
            selection.visit_rows(store, false, false, |r| {
                if legacy_allowed(
                    &r.grain,
                    r.legacy_date.as_deref(),
                    r.legacy_timezone.as_deref(),
                    start,
                    end,
                    timezone,
                ) {
                    let key = match kind {
                        "summaryByApp" => r.harness.clone(),
                        "sources" => r.record_source.clone(),
                        _ => String::new(),
                    };
                    groups.entry(key).or_default().add_row(&r);
                }
                Ok(())
            })?;
            match kind {
                "summary" | "todaySummary" => Ok(groups.remove("").unwrap().finish()),
                "summaryByApp" => Ok(json!(groups.into_iter().map(|(app, summary)| json!({"appType":app,"summary":summary.finish()})).collect::<Vec<_>>())),
                "sources" => Ok(json!(groups.into_iter().map(|(source, summary)| { let s=summary.finish(); json!({"dataSource":source,"requestCount":s["totalRequests"],"modelUsageCount":s["modelUsageCount"],"upperBoundCount":s["upperBoundCount"],"incompleteUsageCount":s["incompleteUsageCount"],"totalCostUsd":s["totalCost"],"costConverted":s["costConverted"],"unpricedCount":s["unpricedCount"],"pricedCount":s["pricedCount"],"unpricedTokens":s["unpricedTokens"]}) }).collect::<Vec<_>>())),
                _ => unreachable!(),
            }
        }
        "heatmap" => {
            let mut values = Vec::new();
            selection.visit_rows(store, false, false, |r| {
                if legacy_allowed(&r.grain, r.legacy_date.as_deref(), r.legacy_timezone.as_deref(), start, end, timezone) {
                    if let Some(d) = timezone.timestamp_opt(r.occurred_at,0).single() {
                        values.push(json!({"date":d.format("%Y-%m-%d").to_string(),"weekday":d.weekday().num_days_from_monday(),"count":r.count}));
                    }
                }
                Ok(())
            })?;
            Ok(json!(values))
        }
        _ => anyhow::bail!("Unknown usage query: {kind}"),
    }
}

fn request_mode(row: &Row) -> String {
    // A GPT model name alone cannot establish a request's configured tier.
    row.request_metadata
        .as_ref()
        .filter(|m| {
            row.harness == "codex"
                && m.service_tier_source
                    .as_deref()
                    .is_some_and(|s| ["thread_settings", "turn_context"].contains(&s))
        })
        .and_then(|m| m.service_tier.as_deref())
        .map(|tier| match tier {
            "default" => "standard",
            "priority" | "fast" => "fast",
            other => other,
        })
        .unwrap_or("unknown")
        .into()
}

#[derive(Default)]
struct GroupAccumulator {
    summary: SummaryAccumulator,
    timing: TimingAccumulator,
    harness: Option<String>,
    mixed: bool,
    provider_display: Option<(i64, String)>,
}
impl GroupAccumulator {
    fn add(&mut self, row: &Row, end_to_end: bool) {
        if let Some(p) = row.model_usage.as_ref().and_then(|m| m.provider.as_ref()) {
            let candidate = (row.occurred_at, p.display_name());
            if self
                .provider_display
                .as_ref()
                .is_none_or(|old| &candidate > old)
            {
                self.provider_display = Some(candidate);
            }
        }
        if let Some(first) = &self.harness {
            self.mixed |= first != &row.harness;
        } else {
            self.harness = Some(row.harness.clone());
        }
        self.summary.add_row(row);
        self.timing.add(row, end_to_end);
    }
}

fn grouped_stats(
    store: &Store,
    selection: &Selection,
    models: bool,
    start: i64,
    end: i64,
    timezone: chrono_tz::Tz,
    end_to_end: bool,
) -> Result<Value> {
    let mut groups: BTreeMap<(String, Option<String>), GroupAccumulator> = BTreeMap::new();
    selection.visit_rows(store, true, models, |row| {
        if !legacy_allowed(
            &row.grain,
            row.legacy_date.as_deref(),
            row.legacy_timezone.as_deref(),
            start,
            end,
            timezone,
        ) {
            return Ok(());
        }
        let mode = (models && row.harness == "codex").then(|| request_mode(&row));
        let key = if models {
            row.model.clone()
        } else {
            row.provider_name()
        };
        groups.entry((key, mode)).or_default().add(&row, end_to_end);
        Ok(())
    })?;
    Ok(json!(groups.into_iter().map(|((key, mode), group)| {
        let s = group.summary.finish();
        let requests = s["totalRequests"].as_u64().unwrap_or(0);
        let priced = s["pricedRequestCount"].as_u64().unwrap_or(0);
        let mut row = json!({"model":key,"providerId":key,"providerName":key,
            "appType":if !group.mixed { group.harness.as_deref().unwrap_or("all") } else {"all"},
            "requestCount":requests,"totalTokens":s["realTotalTokens"],"totalCost":s["totalCost"],
            "costConverted":s["costConverted"],"successRate":s["successRate"],
            "avgCostPerRequest":if priced>0{Some((group.summary.request_cost/Decimal::from(priced)).normalize().to_string())}else{None}});
        for field in ["unpricedCount","unpricedTokens","pricedCount","cacheBreakdownKnown","modelUsageCount","upperBoundCount","incompleteUsageCount","pricedRequestCount","requestCostUsd"] {row[field]=s[field].clone();}
        if !models { row["providerDisplayName"] = json!(group.provider_display.map(|(_, name)| name)); }
        if models {
            row["rowKey"] = json!(json!([key, mode]).to_string());
            row["requestMode"] = json!(mode);
        }
        row.as_object_mut().unwrap().extend(group.timing.finish().as_object().unwrap().clone());
        row
    }).collect::<Vec<_>>()))
}

fn legacy_allowed(
    grain: &str,
    date: Option<&str>,
    zone: Option<&str>,
    start: i64,
    end: i64,
    timezone: chrono_tz::Tz,
) -> bool {
    if grain != "legacy_day" {
        return true;
    }
    let Some(date) = date.and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
    else {
        return false;
    };
    let zone = zone
        .and_then(|z| z.parse::<chrono_tz::Tz>().ok())
        .unwrap_or(timezone);
    let begin = zone
        .from_local_datetime(&date.and_hms_opt(0, 0, 0).unwrap())
        .earliest()
        .map(|d| d.timestamp());
    let next = date
        .succ_opt()
        .and_then(|day| {
            zone.from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
                .earliest()
        })
        .map(|d| d.timestamp());
    matches!((begin,next),(Some(b),Some(n)) if start<=b&&end>=n-1)
}
fn read_log(
    store: &Store,
    origin: &str,
    device: &str,
    id: &str,
    end_to_end: bool,
) -> Result<Value> {
    use rusqlite::OptionalExtension;
    let table = if origin == "local" {
        "records"
    } else {
        "remote_records"
    };
    let payload: String = store
        .conn
        .prepare_cached(&format!(
            "SELECT payload FROM {table} WHERE device_id=?1 AND id=?2"
        ))?
        .query_row([device, id], |r| r.get(0))?;
    let record: UsageRecord = serde_json::from_str(&payload)?;
    let timing: Option<String> = store
        .conn
        .prepare_cached("SELECT payload FROM record_timings WHERE device_id=?1 AND id=?2")?
        .query_row([device, id], |r| r.get(0))
        .optional()?;
    let timing: Option<UsageTiming> = timing.map(|s| serde_json::from_str(&s)).transpose()?;
    Ok(log(&record, timing.as_ref(), end_to_end))
}
fn logs(
    store: &Store,
    selection: &Selection,
    args: &Value,
    range: (i64, i64),
    end_to_end: bool,
) -> Result<Value> {
    use rusqlite::{params_from_iter, types::Value as SqlValue};
    let condition = format!("{} AND u.grain='event'", selection.sql);
    let count_selection;
    let count_filter = if args["scope"] == "all" {
        count_selection = Selection::for_range(store, args, range.0, range.1, true)?;
        &count_selection
    } else {
        selection
    };
    let total: u64 = store
        .conn
        .prepare_cached(&format!(
            "SELECT COUNT(*) FROM usage_rows u WHERE {} AND u.grain='event'",
            count_filter.sql
        ))?
        .query_row(params_from_iter(count_filter.params.iter()), |r| r.get(0))?;
    let page = args["page"].as_u64().unwrap_or(0);
    let size = args["pageSize"].as_u64().unwrap_or(20).clamp(1, 200);
    let mut params = selection.params.clone();
    params.extend([
        SqlValue::Integer(size as i64),
        SqlValue::Integer(page.saturating_mul(size).min(i64::MAX as u64) as i64),
    ]);
    // Assemble only fields consumed by log(), using the same renderer as full detail.
    let mut stmt=store.conn.prepare_cached(&format!("WITH page AS MATERIALIZED (
      SELECT u.* FROM usage_rows u WHERE {condition} ORDER BY u.occurred_at DESC,u.id LIMIT ? OFFSET ?
      ) SELECT json_object(
      'deviceId',u.device_id,'id',u.id,'harness',u.harness,'provider',u.provider,
      'parserVersion','','occurredAt',u.occurred_at,'model',u.model,'grain',u.grain,'count',u.request_count,
      'tokens',json_object('input',u.input_tokens,'output',u.output_tokens,'cacheRead',u.cache_read,
        'cacheWrite',u.cache_write,'cacheWrite1h',u.cache_write_1h,'reasoning',u.reasoning),
      'cost',json_set(p.payload,'$.amountUsd',u.amount_usd,'$.pricedAt',0),
      'recordSource',u.record_source,'revision',0,'deleted',json('false'),'statusCode',u.status_code,
      'requestMetadata',json((SELECT value FROM usage_metadata WHERE id=u.metadata_key)),'modelUsage',json(u.model_usage)),t.payload
      FROM page u JOIN list_prices p ON p.id=u.list_price
      LEFT JOIN record_timings t ON t.device_id=u.device_id AND t.id=u.id
      ORDER BY u.occurred_at DESC,u.id"))?;
    let mut cursor = stmt.query(params_from_iter(params.iter()))?;
    let mut rows = Vec::new();
    while let Some(row) = cursor.next()? {
        let record = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
        let timing = row
            .get::<_, Option<String>>(1)?
            .map(|s| serde_json::from_str(&s))
            .transpose()?;
        rows.push(log(&record, timing.as_ref(), end_to_end));
    }
    Ok(json!({"data":rows,"total":total,"page":page,"pageSize":size}))
}
fn detail(store: &Store, selection: &Selection, end_to_end: bool) -> Result<Value> {
    use rusqlite::{params_from_iter, OptionalExtension};
    let key = store
        .conn
        .prepare_cached(&format!(
            "SELECT u.origin,u.device_id,u.id FROM usage_rows u WHERE {} LIMIT 1",
            selection.sql
        ))?
        .query_row(params_from_iter(selection.params.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .optional()?;
    key.map(|(origin, device, id)| read_log(store, &origin, &device, &id, end_to_end))
        .transpose()
        .map(|v| v.unwrap_or(Value::Null))
}
fn first_date(
    store: &Store,
    selection: &Selection,
    start: i64,
    end: i64,
    timezone: chrono_tz::Tz,
) -> Result<Value> {
    use rusqlite::params_from_iter;
    let mut stmt=store.conn.prepare_cached(&format!("SELECT u.occurred_at,u.grain,u.legacy_date,u.legacy_timezone FROM usage_rows u WHERE {} ORDER BY u.occurred_at",selection.sql))?;
    let mut rows = stmt.query(params_from_iter(selection.params.iter()))?;
    while let Some(row) = rows.next()? {
        let grain: String = row.get(1)?;
        let date: Option<String> = row.get(2)?;
        let zone: Option<String> = row.get(3)?;
        if legacy_allowed(
            &grain,
            date.as_deref(),
            zone.as_deref(),
            start,
            end,
            timezone,
        ) {
            if let Some(time) = timezone.timestamp_opt(row.get(0)?, 0).single() {
                return Ok(json!(time.format("%Y-%m-%d").to_string()));
            }
        }
    }
    Ok(Value::Null)
}
