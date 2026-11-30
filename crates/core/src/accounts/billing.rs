use super::{Result, Subscription};
use anyhow::Context;
use chrono::{Datelike, Months, NaiveDate};

/// Resolve from the original dates each time so a short February never shifts March.
pub(super) fn period(sub: &Subscription, today: NaiveDate) -> Result<(NaiveDate, NaiveDate)> {
    let parse = |value: &Option<String>| {
        value
            .as_deref()
            .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d"))
            .transpose()
    };
    let start = parse(&sub.period_start)?;
    let renewal = parse(&sub.renewal_date)?;
    let next_month = |date: NaiveDate| {
        date.checked_add_months(Months::new(1))
            .context("Invalid next billing month")
    };
    if let Some(start) = start {
        let end = match renewal {
            Some(end) => end,
            None => next_month(start)?,
        };
        if today < end {
            return Ok((start, end));
        }
    }
    let day = match (start, renewal) {
        (Some(s), Some(r)) if next_month(s)? == r => s.day(),
        (_, Some(r)) => r.day(),
        (Some(s), None) => s.day(),
        _ => 1,
    };
    let month = today.with_day(1).context("Invalid billing month")?;
    let boundary = |first: NaiveDate| -> Result<NaiveDate> {
        let last = next_month(first)?
            .pred_opt()
            .context("Invalid billing month")?;
        Ok(first.with_day(day.min(last.day())).unwrap())
    };
    let current = boundary(month)?;
    if today >= current {
        Ok((current, boundary(next_month(month)?)?))
    } else {
        let previous = month
            .checked_sub_months(Months::new(1))
            .context("Invalid previous billing month")?;
        Ok((boundary(previous)?, current))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn monthly_anchors_survive_short_months_and_nonstandard_first_cycles() {
        let check =
            |start: Option<&str>, renewal: Option<&str>, now: &str, expected: (&str, &str)| {
                let sub = Subscription {
                    period_start: start.map(str::to_owned),
                    renewal_date: renewal.map(str::to_owned),
                    ..Default::default()
                };
                let (a, b) = period(&sub, now.parse().unwrap()).unwrap();
                assert_eq!(
                    (a.to_string(), b.to_string()),
                    (expected.0.to_owned(), expected.1.to_owned())
                );
            };
        check(None, None, "2026-12-01", ("2026-12-01", "2027-01-01"));
        check(
            Some("2024-01-31"),
            Some("2024-02-29"),
            "2024-02-29",
            ("2024-02-29", "2024-03-31"),
        );
        check(
            Some("2024-01-31"),
            None,
            "2026-03-30",
            ("2026-02-28", "2026-03-31"),
        );
        check(
            None,
            Some("2026-10-15"),
            "2026-12-14",
            ("2026-11-15", "2026-12-15"),
        );
        check(
            Some("2026-10-08"),
            Some("2026-10-20"),
            "2026-10-19",
            ("2026-10-08", "2026-10-20"),
        );
        check(
            Some("2026-10-08"),
            Some("2026-10-20"),
            "2026-12-20",
            ("2026-12-20", "2027-01-20"),
        );
    }
}
