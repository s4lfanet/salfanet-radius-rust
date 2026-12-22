//! `new Date(value)` for dates that clients send.

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde_json::Value;

/// `new Date(value)` for what a client can send. Strings are read as ISO 8601 (`2026-12-31`, with or without a time
/// and an offset; a time without an offset is on the wall clock
/// `offset` ahead of UTC: company time, which is the legacy server's zone in the shipped deployment), numbers as
/// milliseconds, `true` as 1 ms. Anything else, and any other date format, counts as an invalid date.
pub(crate) fn parse_js_date(value: &Value, offset: TimeDelta) -> Option<DateTime<Utc>> {
    match value {
        Value::String(s) => parse_iso(s, offset),
        Value::Number(n) => {
            let ms = n.as_f64()?;
            if !ms.is_finite() || ms.abs() > 8.64e15 {
                return None;
            }
            #[allow(clippy::cast_possible_truncation)]
            DateTime::from_timestamp_millis(ms.trunc() as i64)
        }
        Value::Bool(true) => DateTime::from_timestamp_millis(1),
        _ => None,
    }
}

fn digits(part: &str, len: usize) -> Option<u32> {
    if part.len() == len && part.bytes().all(|b| b.is_ascii_digit()) {
        part.parse().ok()
    } else {
        None
    }
}

fn parse_iso(s: &str, offset: TimeDelta) -> Option<DateTime<Utc>> {
    let (date, rest) = match s.split_once(['T', ' ']) {
        Some((d, r)) => (d, Some(r)),
        None => (s, None),
    };
    let mut parts = date.split('-');
    let year = digits(parts.next()?, 4)?;
    let month = digits(parts.next()?, 2)?;
    let day = digits(parts.next()?, 2)?;
    if parts.next().is_some() {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(i32::try_from(year).ok()?, month, day)?;
    let Some(rest) = rest else {
        return Some(date.and_hms_opt(0, 0, 0)?.and_utc());
    };
    // `Z`, `+HH:MM`, `-HH:MM` or nothing.
    let (clock, offset_secs) = if let Some(c) = rest.strip_suffix('Z') {
        (c, 0)
    } else if let Some(at) = rest.rfind(['+', '-']) {
        let (c, zone) = rest.split_at(at);
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let (h, m) = zone[1..].split_once(':')?;
        (
            c,
            sign * (i64::from(digits(h, 2)?) * 3600 + i64::from(digits(m, 2)?) * 60),
        )
    } else {
        (rest, offset.num_seconds())
    };
    let mut fields = clock.split(':');
    let hour = digits(fields.next()?, 2)?;
    let minute = digits(fields.next()?, 2)?;
    let (second, millis) = match fields.next() {
        None => (0, 0),
        Some(sec) => {
            let (whole, fraction) = sec.split_once('.').unwrap_or((sec, ""));
            let frac = if fraction.is_empty() {
                0
            } else if fraction.bytes().all(|b| b.is_ascii_digit()) {
                digits(&format!("{:0<3}", &fraction[..fraction.len().min(3)]), 3)?
            } else {
                return None;
            };
            (digits(whole, 2)?, frac)
        }
    };
    if fields.next().is_some() {
        return None;
    }
    let local = date.and_hms_milli_opt(hour, minute, second, millis)?;
    Some(DateTime::from_naive_utc_and_offset(local, Utc) - chrono::Duration::seconds(offset_secs))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ms(text: &str) -> i64 {
        parse_iso(text, TimeDelta::zero())
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn reads_iso_dates_like_javascript() {
        assert_eq!(ms("2026-12-31"), 1_798_675_200_000);
        assert_eq!(ms("2026-12-31T00:00:00Z"), 1_798_675_200_000);
        assert_eq!(ms("2026-12-31T07:00:00+07:00"), 1_798_675_200_000);
        assert_eq!(ms("2026-12-30T17:00:00-07:00"), 1_798_675_200_000);
        assert_eq!(ms("2026-12-31T00:00:00.5Z"), 1_798_675_200_500);
        assert_eq!(ms("2026-12-31T00:00:00.123456Z"), 1_798_675_200_123);
        assert_eq!(ms("2026-12-31 00:00"), 1_798_675_200_000);
        for bad in [
            "",
            "besok",
            "31-12-2026",
            "2026-13-01",
            "2026-12-31T25:00",
            "2026-12-31T00:00:00X",
        ] {
            assert!(parse_iso(bad, TimeDelta::zero()).is_none(), "{bad}");
        }
    }

    #[test]
    fn numbers_and_other_types() {
        assert_eq!(
            parse_js_date(&json!(1_798_675_200_000_i64), TimeDelta::zero())
                .unwrap()
                .timestamp(),
            1_798_675_200
        );
        assert_eq!(
            parse_js_date(&json!(true), TimeDelta::zero())
                .unwrap()
                .timestamp_millis(),
            1
        );
        assert!(parse_js_date(&json!(1e20), TimeDelta::zero()).is_none());
        assert!(parse_js_date(&json!({}), TimeDelta::zero()).is_none());
    }

    #[test]
    fn a_time_without_an_offset_is_local_and_a_bare_date_is_not() {
        let jakarta = TimeDelta::hours(7);
        let read = |text| parse_iso(text, jakarta).unwrap().timestamp();
        assert_eq!(read("2026-12-31T07:00:00.000"), 1_798_675_200);
        assert_eq!(read("2026-12-31"), 1_798_675_200);
        assert_eq!(read("2026-12-31T00:00:00Z"), 1_798_675_200);
    }
}
