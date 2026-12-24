//! Calendar days in the company's timezone, as UTC bounds for Prisma columns.
//! Mirrors `startOfDayWIBtoUTC` / `endOfDayWIBtoUTC` in `lib/timezone.ts`,
//! including their use of the zone's offset as of now.

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc};
use chrono_tz::Tz;
use sqlx::MySqlPool;

#[derive(Clone, Copy)]
pub struct CompanyClock {
    zone: Tz,
    offset: Duration,
}

impl CompanyClock {
    pub fn new(zone: Tz) -> Self {
        let seconds = zone
            .offset_from_utc_datetime(&Utc::now().naive_utc())
            .fix()
            .local_minus_utc();
        Self {
            zone,
            offset: Duration::seconds(seconds.into()),
        }
    }

    /// Company setting, else `fallback` (`NEXT_PUBLIC_TIMEZONE` or Jakarta).
    pub async fn load(pool: &MySqlPool, fallback: Tz) -> Result<Self, sqlx::Error> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT timezone FROM companies LIMIT 1")
                .fetch_optional(pool)
                .await?;
        let zone = row
            .and_then(|(name,)| name)
            .and_then(|name| name.parse().ok())
            .unwrap_or(fallback);
        Ok(Self::new(zone))
    }

    /// How far the company's wall clock is ahead of UTC.
    pub fn offset(&self) -> Duration {
        self.offset
    }

    /// The company-local calendar day that `instant` falls on.
    pub fn today(&self, instant: DateTime<Utc>) -> NaiveDate {
        self.local_date(instant)
    }

    /// The company's wall clock at `instant`.
    pub fn local(&self, instant: DateTime<Utc>) -> NaiveDateTime {
        instant.with_timezone(&self.zone).naive_local()
    }

    fn local_date(&self, instant: DateTime<Utc>) -> NaiveDate {
        instant.with_timezone(&self.zone).date_naive()
    }

    fn start_of(&self, day: NaiveDate) -> Option<NaiveDateTime> {
        day.and_hms_opt(0, 0, 0)?.checked_sub_signed(self.offset)
    }

    fn end_of(&self, day: NaiveDate) -> Option<NaiveDateTime> {
        day.and_hms_milli_opt(23, 59, 59, 999)?
            .checked_sub_signed(self.offset)
    }

    /// The last millisecond of a company-local day (`endOfCompanyDay`).
    pub fn end_of_day(&self, day: NaiveDate) -> Option<NaiveDateTime> {
        self.end_of(day)
    }

    /// Start of the company-local day that `instant` falls on.
    pub fn start_of_today(&self, instant: DateTime<Utc>) -> Option<NaiveDateTime> {
        self.start_of(self.local_date(instant))
    }

    /// `YYYY-MM`. Out-of-range months roll over as `Date.UTC` does.
    pub fn month(&self, year: i32, month: u32) -> Option<(NaiveDateTime, NaiveDateTime)> {
        let index = i64::from(year) * 12 + i64::from(month) - 1;
        let first_of = |index: i64| {
            NaiveDate::from_ymd_opt(
                i32::try_from(index.div_euclid(12)).ok()?,
                u32::try_from(index.rem_euclid(12)).ok()? + 1,
                1,
            )
        };
        let first = first_of(index)?;
        let last = first_of(index + 1)?.pred_opt()?;
        // The legacy code builds both ends at 00:00 UTC and only then asks
        // which company-local day that is.
        let local = |day: NaiveDate| Some(self.local_date(day.and_hms_opt(0, 0, 0)?.and_utc()));
        Some((self.start_of(local(first)?)?, self.end_of(local(last)?)?))
    }

    /// Like [`days`](Self::days) for the strings the legacy `parseDay` accepts: `new Date("YYYY-MM-DDT00:00:00Z")`
    /// is valid for months 1-12 and days 1-31 and rolls a day past the month's end into the next month
    /// (`2026-02-30` is 2 March). Four digits, a dash, two digits, a dash, two digits; nothing else.
    pub fn days_lenient(&self, from: &str, to: &str) -> Option<(NaiveDateTime, NaiveDateTime)> {
        Some((
            self.start_of(lenient_day(from)?)?,
            self.end_of(lenient_day(to)?)?,
        ))
    }

    /// Two `YYYY-MM-DD` company-local days, inclusive.
    pub fn days(&self, from: &str, to: &str) -> Option<(NaiveDateTime, NaiveDateTime)> {
        let day = |text: &str| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok();
        Some((self.start_of(day(from)?)?, self.end_of(day(to)?)?))
    }
}

/// `YYYY-MM-DD` as V8 reads it inside an ISO date-time: month 1-12, day 1-31, overflow rolls on.
pub fn lenient_day(text: &str) -> Option<NaiveDate> {
    let bytes = text.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    if !shaped {
        return None;
    }
    let year: i32 = text.get(0..4)?.parse().ok()?;
    let month: u32 = text.get(5..7)?.parse().ok()?;
    let day: i64 = text.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    NaiveDate::from_ymd_opt(year, month, 1)?.checked_add_signed(Duration::days(day - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(range: Option<(NaiveDateTime, NaiveDateTime)>) -> Option<(String, String)> {
        range.map(|(a, b)| (a.to_string(), b.to_string()))
    }

    #[test]
    fn jakarta_month_starts_the_evening_before_in_utc() {
        let clock = CompanyClock::new(chrono_tz::Asia::Jakarta);
        let expected = Some((
            "2026-01-31 17:00:00".to_owned(),
            "2026-02-28 16:59:59.999".to_owned(),
        ));
        assert_eq!(text(clock.month(2026, 2)), expected);
        assert_eq!(text(clock.days("2026-02-01", "2026-02-28")), expected);
        // Month 13 is January of the next year.
        assert_eq!(clock.month(2026, 13), clock.month(2027, 1));
        assert_eq!(clock.days("2026-02-30", "2026-03-01"), None);
        // V8 rolls 30 February into March.
        assert_eq!(
            text(clock.days_lenient("2026-02-30", "2026-02-30")),
            text(clock.days("2026-03-02", "2026-03-02"))
        );
        assert_eq!(clock.days_lenient("2026-1-5", "2026-01-05"), None);
        assert_eq!(clock.days_lenient("2026-13-01", "2026-01-05"), None);
        assert_eq!(clock.days_lenient("2026-01-32", "2026-01-05"), None);
    }
}
