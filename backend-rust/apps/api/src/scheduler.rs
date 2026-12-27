//! The scheduler, in place of the legacy `cron-runner.ts`: once a minute it starts the jobs whose schedule matches the
//! company's wall clock. It runs inside the backend, so an update of the binary brings it along. Only the jobs ported
//! to Rust are started; `cron_schedule_config` overrides the legacy default schedules, as in the legacy runner.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use chrono::{Datelike, NaiveDateTime, Timelike, Utc};
use salfanet_domain::period::CompanyClock;
use sqlx::Row;

use crate::{AppState, cron};

struct Def {
    job: &'static str,
    schedule: &'static str,
    /// Off until an admin turns it on.
    enabled: bool,
    /// A daily time that is made up for after a restart, if today's run did not happen.
    catch_up: Option<(u32, u32)>,
}

const fn def(job: &'static str, schedule: &'static str) -> Def {
    Def {
        job,
        schedule,
        enabled: true,
        catch_up: None,
    }
}

const fn daily(job: &'static str, schedule: &'static str, hour: u32) -> Def {
    Def {
        catch_up: Some((hour, 0)),
        ..def(job, schedule)
    }
}

const DEFS: [Def; 16] = [
    def("pppoe_auto_isolir", "0 * * * *"),
    daily("invoice_generate", "0 7 * * *", 7),
    def("invoice_reminder", "0 * * * *"),
    def("invoice_status_update", "0 * * * *"),
    def("invoice_auto_cancel", "0 6 * * *"),
    daily("auto_renewal", "0 8 * * *", 8),
    def("activity_log_cleanup", "0 2 * * *"),
    def("webhook_log_cleanup", "0 3 * * *"),
    def("tracking_cleanup", "15 4 * * *"),
    def("cron_history_cleanup", "0 4 * * *"),
    def("external_task_processor", "* * * * *"),
    def("hotspot_voucher_sync", "*/5 * * * *"),
    def("radpostauth_cleanup", "30 3 * * *"),
    def("pppoe_session_sync", "*/5 * * * *"),
    def("hotspot_sync", "* * * * *"),
    Def {
        enabled: false,
        ..daily("auto_stop", "0 5 * * *", 5)
    },
];

/// Whether one field (`*`, `5`, `1-5`, `*/10`, `1,15`) takes `value`. `None`: not a field this reads.
fn field(text: &str, value: u32, low: u32, high: u32) -> Option<bool> {
    let mut matched = false;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, step.parse::<u32>().ok().filter(|s| *s > 0)?),
            None => (part, 1),
        };
        let (from, to) = if range == "*" {
            (low, high)
        } else if let Some((from, to)) = range.split_once('-') {
            (from.parse().ok()?, to.parse().ok()?)
        } else {
            let one = range.parse().ok()?;
            (one, one)
        };
        if from < low || to > high || from > to {
            return None;
        }
        matched |= (from..=to).contains(&value) && (value - from).is_multiple_of(step);
    }
    Some(matched)
}

/// Five fields, all of which must match. `None`: an expression this does not read.
fn due(schedule: &str, at: NaiveDateTime) -> Option<bool> {
    let fields: Vec<&str> = schedule.split_whitespace().collect();
    let [minute, hour, day, month, weekday] = fields.as_slice() else {
        return None;
    };
    let today = at.weekday().num_days_from_sunday();
    // Sunday is both 0 and 7.
    let weekday = field(weekday, today, 0, 7)? || (today == 0 && field(weekday, 7, 0, 7)?);
    Some(
        field(minute, at.minute(), 0, 59)?
            & field(hour, at.hour(), 0, 23)?
            & field(day, at.day(), 1, 31)?
            & field(month, at.month(), 1, 12)?
            & weekday,
    )
}

/// The schedule and switch of a job: the admin's setting, else the default.
async fn effective(state: &AppState, def: &Def) -> Result<(String, bool), sqlx::Error> {
    let row = sqlx::query("SELECT schedule, enabled FROM cron_schedule_config WHERE jobType = ?")
        .bind(def.job)
        .fetch_optional(&state.pool)
        .await?;
    Ok(match row {
        Some(row) => (row.try_get("schedule")?, row.try_get("enabled")?),
        None => (def.schedule.to_owned(), def.enabled),
    })
}

type Running = Arc<Mutex<HashSet<&'static str>>>;

/// Starts a job in its own task, unless the last run of it is still going here.
fn launch(state: &Arc<AppState>, running: &Running, job: &'static str) {
    let lock = |set: &Running| {
        set.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(job)
    };
    if !lock(running) {
        return;
    }
    let (state, running) = (state.clone(), running.clone());
    tokio::spawn(async move {
        // A task of its own again, so that a panic in the job still frees its name.
        if let Err(error) = tokio::spawn(cron::scheduled(state, job)).await {
            tracing::error!(%error, job, "scheduled job stopped unexpectedly");
        }
        running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(job);
    });
}

async fn wall_clock(state: &AppState) -> Result<(CompanyClock, NaiveDateTime), sqlx::Error> {
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone).await?;
    let now = clock.local(Utc::now());
    Ok((clock, now))
}

async fn tick(state: &Arc<AppState>, running: &Running) -> Result<(), sqlx::Error> {
    let (_, now) = wall_clock(state).await?;
    for def in &DEFS {
        let (schedule, enabled) = effective(state, def).await?;
        if !enabled {
            continue;
        }
        match due(&schedule, now) {
            Some(true) => launch(state, running, def.job),
            Some(false) => {}
            None => {
                tracing::warn!(job = def.job, %schedule, "schedule not understood; job not run")
            }
        }
    }
    Ok(())
}

/// Runs the daily jobs whose time today has passed without a successful run, as after a server that was off.
async fn catch_up(state: &Arc<AppState>, running: &Running) -> Result<(), sqlx::Error> {
    let (clock, now) = wall_clock(state).await?;
    let Some(midnight) = clock.start_of_today(Utc::now()) else {
        return Ok(());
    };
    for def in &DEFS {
        let Some(time) = def.catch_up else {
            continue;
        };
        if (now.hour(), now.minute()) < time || !effective(state, def).await?.1 {
            continue;
        }
        let done: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cron_history WHERE jobType = ? AND status = 'success' AND startedAt >= ?",
        )
        .bind(def.job)
        .bind(midnight)
        .fetch_one(&state.pool)
        .await?;
        if done == 0 {
            tracing::info!(job = def.job, "running today's missed job");
            launch(state, running, def.job);
        }
    }
    Ok(())
}

/// Starts the scheduler. It lives as long as the process.
pub fn start(state: Arc<AppState>) {
    tokio::spawn(async move {
        let running = Running::default();
        if let Err(error) = catch_up(&state, &running).await {
            tracing::warn!(%error, "missed jobs not checked");
        }
        loop {
            // Just past the start of the next minute.
            let into = u64::from(Utc::now().second());
            tokio::time::sleep(Duration::from_secs(61 - into.min(59))).await;
            if let Err(error) = tick(&state, &running).await {
                tracing::warn!(%error, "scheduler could not read the schedules");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 12, day)
            .and_then(|date| date.and_hms_opt(hour, minute, 5))
            .unwrap_or_default()
    }

    #[test]
    fn reads_the_legacy_expressions() {
        assert_eq!(due("* * * * *", at(24, 9, 31)), Some(true));
        assert_eq!(due("0 * * * *", at(24, 9, 0)), Some(true));
        assert_eq!(due("0 * * * *", at(24, 9, 1)), Some(false));
        assert_eq!(due("*/15 * * * *", at(24, 9, 45)), Some(true));
        assert_eq!(due("15 4 * * *", at(24, 4, 15)), Some(true));
        assert_eq!(due("0 7 1,24 * *", at(24, 7, 0)), Some(true));
        assert_eq!(due("0 8-17/3 * * *", at(24, 14, 0)), Some(true));
        // 27 December 2026 is a Sunday.
        assert_eq!(due("0 0 * * 7", at(27, 0, 0)), Some(true));
        assert_eq!(due("0 0 * * 1-5", at(27, 0, 0)), Some(false));
    }

    #[test]
    fn refuses_what_it_cannot_read() {
        for text in [
            "",
            "* * * *",
            "0 0 0 * * *",
            "61 * * * *",
            "*/0 * * * *",
            "0 0 * JAN *",
        ] {
            assert_eq!(due(text, at(24, 0, 0)), None, "{text}");
        }
    }

    #[test]
    fn every_default_schedule_is_readable() {
        assert!(
            DEFS.iter()
                .all(|def| due(def.schedule, at(24, 0, 0)).is_some())
        );
    }
}
