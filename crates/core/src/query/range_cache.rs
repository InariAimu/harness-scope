//! Reader-local summaries for repeated date presets with identical filters.
use super::*;
use rusqlite::types::Value as SqlValue;
use std::collections::VecDeque;

#[derive(Default)]
pub(crate) struct RangeCache {
    version: Option<i64>,
    filters: VecDeque<Filter>,
}
struct Filter {
    sql: String,
    params: Vec<SqlValue>,
    zone: chrono_tz::Tz,
    start: i64,
    end: i64,
    buckets: Option<Buckets>,
    too_large: bool,
}
#[derive(Default)]
struct Buckets {
    groups: BTreeMap<(chrono::NaiveDate, Option<i64>), Bucket>,
    legacy: Vec<Row>,
}
struct Bucket {
    first: i64,
    last: i64,
    totals: TrendAccumulator,
}

fn clipped(selection: &Selection, start: i64, end: i64) -> Selection {
    let mut selection = selection.clone();
    selection.params[0] = start.into();
    selection.params[1] = end.into();
    selection
}

impl Buckets {
    fn build(store: &Store, selection: &Selection, zone: chrono_tz::Tz) -> Result<Option<Self>> {
        let recent = chrono::Utc::now().timestamp() - 2 * 86400;
        let mut buckets = Self::default();
        let mut groups = 0;
        // Bound high-cardinality model/filter sets as well as minute and legacy rows.
        const LIMIT: usize = 8192;
        selection.visit_rows(store, false, false, |r| {
            if groups > LIMIT {
                return Ok(());
            }
            if r.grain == "legacy_day" {
                buckets.legacy.push(r);
                groups += 1;
                return Ok(());
            }
            let Some(date) = zone.timestamp_opt(r.occurred_at, 0).single() else {
                groups = LIMIT + 1;
                return Ok(());
            };
            let minute = (r.occurred_at >= recent).then(|| r.occurred_at.div_euclid(60));
            let group = buckets
                .groups
                .entry((date.date_naive(), minute))
                .or_insert_with(|| Bucket {
                    first: r.occurred_at,
                    last: r.occurred_at,
                    totals: Default::default(),
                });
            group.first = group.first.min(r.occurred_at);
            group.last = group.last.max(r.occurred_at);
            groups += usize::from(!group.totals.models.contains_key(&r.model));
            group.totals.add_row(&r);
            Ok(())
        })?;
        Ok((groups <= LIMIT).then_some(buckets))
    }
}

/// Returns None on first use and on writer connections. Only committed snapshots
/// are memoized. Partial buckets always use the original projection and time bounds.
pub(super) fn aggregate(
    store: &Store,
    selection: &Selection,
    zone: chrono_tz::Tz,
    start: i64,
    end: i64,
    bucket: impl Fn(i64) -> i64,
) -> Result<Option<BTreeMap<i64, TrendAccumulator>>> {
    let Some(cache) = &store.range_cache else {
        return Ok(None);
    };
    if start > end || store.conn.is_autocommit() {
        return Ok(None);
    }
    let mut cache = cache.borrow_mut();
    let version = store.usage_version()?;
    if cache.version != Some(version) {
        cache.filters.clear();
        cache.version = Some(version);
    }
    let Some(index) = cache.filters.iter().position(|f| {
        f.sql == selection.sql && f.params == selection.params[2..] && f.zone == zone
    }) else {
        if cache.filters.len() >= 4 {
            cache.filters.pop_back();
        }
        cache.filters.push_front(Filter {
            sql: selection.sql.clone(),
            params: selection.params[2..].to_vec(),
            zone,
            start,
            end,
            buckets: None,
            too_large: false,
        });
        return Ok(None);
    };
    let hit = cache.filters.remove(index).unwrap();
    cache.filters.push_front(hit);
    let filter = cache.filters.front_mut().unwrap();
    if filter.too_large {
        return Ok(None);
    }
    if filter.buckets.is_none() || start < filter.start || end > filter.end {
        let build_start = filter.start.min(start);
        let mut build_end = filter.end.max(end);
        // Include scheduled/future records once, then clip them at each read.
        if build_end >= chrono::Utc::now().timestamp() - 60 {
            build_end = i64::MAX;
        }
        filter.buckets = Buckets::build(store, &clipped(selection, build_start, build_end), zone)?;
        filter.start = build_start;
        filter.end = build_end;
    }
    let Some(data) = &filter.buckets else {
        filter.too_large = true;
        return Ok(None);
    };
    let mut result = BTreeMap::<i64, TrendAccumulator>::new();
    for group in data
        .groups
        .values()
        .filter(|g| g.first <= end && g.last >= start)
    {
        let key = bucket(group.first);
        if start <= group.first && group.last <= end && key == bucket(group.last) {
            result.entry(key).or_default().merge(&group.totals);
        } else {
            let mut partial = clipped(selection, start.max(group.first), end.min(group.last));
            partial.sql.push_str(" AND u.grain<>'legacy_day'");
            partial.visit_rows(store, false, false, |r| {
                result.entry(bucket(r.occurred_at)).or_default().add_row(&r);
                Ok(())
            })?;
        }
    }
    for r in &data.legacy {
        if (start..=end).contains(&r.occurred_at)
            && legacy_allowed(
                &r.grain,
                r.legacy_date.as_deref(),
                r.legacy_timezone.as_deref(),
                start,
                end,
                zone,
            )
        {
            result.entry(bucket(r.occurred_at)).or_default().add_row(r);
        }
    }
    Ok(Some(result))
}
