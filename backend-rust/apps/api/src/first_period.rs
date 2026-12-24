//! The first bill and expiry of a new customer (`billing/first-period-quote.ts`). Both come from one quote, so what is
//! billed and how long the service runs always match.
//!
//! As in the legacy code the calendar day of an instant is read in `NEXT_PUBLIC_TIMEZONE`, while a day ends in the
//! company's zone.

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;

use crate::collector_pay::after_validity;

/// With fewer days than this left, the first bill also covers the next whole cycle.
const MIN_DAYS: i64 = 7;

pub(crate) struct Calendar {
    /// Reads the day of an instant.
    pub days: CompanyClock,
    /// Says when a day ends.
    pub company: CompanyClock,
}

impl Calendar {
    fn day(&self, at: NaiveDateTime) -> NaiveDate {
        self.days
            .today(DateTime::from_naive_utc_and_offset(at, Utc))
    }
}

pub(crate) struct Input<'a> {
    pub prepaid: bool,
    /// The operator's choice. Without it the first bill is one whole package price.
    pub prorate: bool,
    pub activation: NaiveDateTime,
    pub billing_day: i64,
    pub price: i64,
    pub discount: f64,
    pub unit: &'a str,
    pub value: i64,
    pub tax_rate: Option<i64>,
    pub installation_fee: i64,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Quote {
    pub prorated: bool,
    pub from: NaiveDate,
    pub until: NaiveDate,
    pub expires: NaiveDateTime,
    pub days: i64,
    pub cycle_days: i64,
    /// The bill also covers the whole next cycle.
    pub bundled: bool,
    pub base: i64,
    pub tax_rate: Option<i64>,
    pub total: i64,
    /// Postpaid: only the installation fee is billed now, the service from the next month.
    pub deferred: bool,
}

/// The billing day in the month `by` months after that of `day`, on the month's last day when it is shorter.
fn anchor(day: NaiveDate, by: i32, billing_day: i64) -> Option<NaiveDate> {
    let index = day.year().checked_mul(12)? + i32::try_from(day.month0()).ok()? + by;
    let first = NaiveDate::from_ymd_opt(
        index.div_euclid(12),
        u32::try_from(index.rem_euclid(12)).ok()? + 1,
        1,
    )?;
    let wanted = u32::try_from(billing_day.clamp(1, 31)).ok()?;
    (1..=wanted).rev().find_map(|d| first.with_day(d))
}

/// `Math.round`.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn js_round(value: f64) -> i64 {
    (value + 0.5).floor() as i64
}

/// `price x days / cycle`, rounded up to the next Rp 100.
fn part_of(price: i64, days: i64, cycle: i64) -> i64 {
    let cents = js_round(price as f64 * days as f64 / cycle as f64 * 100.0);
    (cents + 9_999).div_euclid(10_000) * 100
}

fn quote(calendar: &Calendar, input: &Input<'_>) -> Option<Quote> {
    let from = calendar.day(input.activation);
    let price = (input.price - js_round(input.discount).max(0)).max(0);
    let (mut days, mut cycle_days, mut bundled) = (0, 0, false);
    let mut service = price;
    // A prepaid renewal adds the package's validity; only a one month package then stays on the billing day.
    let prorate = input.prorate && (!input.prepaid || (input.unit == "MONTHS" && input.value == 1));
    let (until, expires) = if prorate {
        let this_month = anchor(from, 0, input.billing_day)?;
        let next = if from < this_month {
            this_month
        } else {
            anchor(from, 1, input.billing_day)?
        };
        let previous = anchor(next, -1, input.billing_day)?;
        days = (next - from).num_days();
        cycle_days = (next - previous).num_days();
        service = if days >= cycle_days {
            price
        } else {
            part_of(price, days, cycle_days).min(price)
        };
        let mut until = next;
        if days < MIN_DAYS {
            bundled = true;
            service += price;
            until = anchor(next, 1, input.billing_day)?;
        }
        (until, calendar.company.end_of_day(until)?)
    } else if input.prepaid {
        let end = after_validity(
            &calendar.days,
            &calendar.company,
            input.activation,
            input.unit,
            input.value,
        )?;
        let expires = calendar.company.end_of_day(calendar.day(end))?;
        (calendar.day(expires), expires)
    } else {
        let until = anchor(from, 1, input.billing_day)?;
        (until, calendar.company.end_of_day(until)?)
    };
    let deferred = !input.prepaid;
    if deferred {
        service = 0;
    }
    let base = service + input.installation_fee;
    let tax_rate = input.tax_rate.filter(|rate| *rate > 0);
    let tax = tax_rate.map_or(0, |rate| js_round(base as f64 * rate as f64 / 100.0));
    Some(Quote {
        prorated: prorate,
        from,
        until,
        expires,
        days,
        cycle_days,
        bundled,
        base,
        tax_rate,
        total: base + tax,
        deferred,
    })
}

/// `quoteSignup`: a past start is billed from that day while the service then still runs, else from `now`.
pub(crate) fn sign_up(calendar: &Calendar, input: Input<'_>, now: NaiveDateTime) -> Option<Quote> {
    let first = quote(calendar, &input)?;
    if input.activation < now && first.expires <= now {
        return quote(
            calendar,
            &Input {
                activation: now,
                ..input
            },
        );
    }
    Some(first)
}

/// When an installation-only bill is due.
pub(crate) fn installation_due(now: NaiveDateTime) -> NaiveDateTime {
    now + Duration::days(7)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn calendar() -> Calendar {
        let clock = CompanyClock::new(chrono_tz::Asia::Jakarta);
        Calendar {
            days: clock,
            company: clock,
        }
    }

    fn day(month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, month, day).unwrap()
    }

    fn input(on: NaiveDate, billing_day: i64) -> Input<'static> {
        Input {
            prepaid: true,
            prorate: true,
            activation: on.and_hms_opt(5, 0, 0).unwrap(),
            billing_day,
            price: 150_000,
            discount: 0.0,
            unit: "MONTHS",
            value: 1,
            tax_rate: None,
            installation_fee: 0,
        }
    }

    #[test]
    fn bills_the_days_until_the_billing_day() {
        let q = quote(&calendar(), &input(day(11, 15), 5)).unwrap();
        assert_eq!((q.until, q.days, q.cycle_days), (day(12, 5), 20, 30));
        assert_eq!(q.total, 100_000);
        assert_eq!(
            q.expires,
            day(12, 5).and_hms_milli_opt(16, 59, 59, 999).unwrap()
        );
        // 150000 x 20 / 31 = 96774 is rounded up to the next hundred.
        let q = quote(&calendar(), &input(day(12, 16), 5)).unwrap();
        assert_eq!((q.days, q.cycle_days, q.total), (20, 31, 96_800));
    }

    #[test]
    fn a_short_period_takes_the_next_cycle_along() {
        let q = quote(&calendar(), &input(day(11, 2), 5)).unwrap();
        assert!(q.bundled);
        assert_eq!((q.days, q.until), (3, day(12, 5)));
        assert_eq!(q.total, 14_600 + 150_000);
    }

    #[test]
    fn the_billing_day_itself_starts_a_whole_cycle() {
        let q = quote(&calendar(), &input(day(11, 5), 5)).unwrap();
        assert_eq!((q.days, q.cycle_days, q.total), (30, 30, 150_000));
    }

    #[test]
    fn a_missing_billing_day_falls_on_the_last_of_the_month() {
        assert_eq!(anchor(day(1, 31), 1, 31), Some(day(2, 28)));
        assert_eq!(
            anchor(day(12, 3), 1, 28),
            NaiveDate::from_ymd_opt(2027, 1, 28)
        );
    }

    #[test]
    fn postpaid_bills_only_the_installation_fee() {
        let q = quote(
            &calendar(),
            &Input {
                prepaid: false,
                prorate: false,
                installation_fee: 250_000,
                tax_rate: Some(11),
                ..input(day(11, 15), 20)
            },
        )
        .unwrap();
        assert!(q.deferred);
        assert_eq!((q.base, q.total), (250_000, 277_500));
        assert_eq!(q.until, day(12, 20));
    }

    #[test]
    fn a_start_too_long_ago_bills_from_now() {
        let now = day(11, 15).and_hms_opt(5, 0, 0).unwrap();
        let q = sign_up(&calendar(), input(day(3, 1), 5), now).unwrap();
        assert_eq!(q.from, day(11, 15));
        let q = sign_up(&calendar(), input(day(11, 6), 5), now).unwrap();
        assert_eq!(q.from, day(11, 6));
    }
}
