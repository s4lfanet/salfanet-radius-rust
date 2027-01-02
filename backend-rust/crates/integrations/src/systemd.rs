//! Asks the service manager about a unit, without going through a shell.

use std::time::Duration;

use tokio::process::Command;

const DEADLINE: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq, Eq)]
pub enum UnitState {
    Active,
    /// `systemctl` answered with another state (inactive, failed, …).
    NotActive,
    /// No answer: `systemctl` is missing, hung, or does not know the unit.
    Unknown,
}

pub async fn unit_state(unit: &str) -> UnitState {
    let mut command = Command::new("systemctl");
    command.args(["is-active", unit]).kill_on_drop(true);
    let Ok(Ok(output)) = tokio::time::timeout(DEADLINE, command.output()).await else {
        return UnitState::Unknown;
    };
    // A non-zero exit still prints the state on stdout.
    match String::from_utf8_lossy(&output.stdout).trim() {
        "active" => UnitState::Active,
        "" | "unknown" => UnitState::Unknown,
        _ => UnitState::NotActive,
    }
}

/// Runs a program without a shell and returns what it printed, or `None` when it is missing, hung or failed.
async fn printed(program: &str, args: &[&str], deadline: Duration) -> Option<String> {
    let mut command = Command::new(program);
    command.args(args).kill_on_drop(true);
    let output = tokio::time::timeout(deadline, command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// `systemctl start|stop|restart`. The outcome is judged by the unit state afterwards, as the legacy route does.
pub async fn control(action: &str, unit: &str) {
    // Stopping or starting a service can take far longer than asking about it.
    if printed("systemctl", &[action, unit], Duration::from_secs(60))
        .await
        .is_none()
    {
        tracing::warn!(action, unit, "systemctl did not succeed");
    }
}

/// What the status page shows about the running FreeRADIUS process.
#[derive(Debug, Default)]
pub struct Process {
    pub pid: Option<u32>,
    pub cpu: f64,
    pub memory: f64,
    pub memory_mb: f64,
    /// Seconds since 1970 at which the unit became active.
    pub since: Option<i64>,
}

pub async fn process(unit: &str) -> Process {
    let pid = printed("pgrep", &["-x", unit], DEADLINE)
        .await
        .and_then(|out| out.lines().next()?.trim().parse::<u32>().ok());
    let Some(id) = pid else {
        return Process::default();
    };
    let id = id.to_string();
    let load = printed(
        "ps",
        &["-p", &id, "-o", "%cpu,%mem", "--no-headers"],
        DEADLINE,
    )
    .await
    .unwrap_or_default();
    let mut load = load.split_whitespace().map(|v| v.parse().unwrap_or(0.0));
    let (cpu, memory) = (load.next(), load.next());
    let resident: f64 = printed("ps", &["-p", &id, "-o", "rss", "--no-headers"], DEADLINE)
        .await
        .and_then(|out| out.trim().parse().ok())
        .unwrap_or(0.0);
    let since = printed(
        "systemctl",
        &[
            "show",
            unit,
            "-p",
            "ActiveEnterTimestamp",
            "--value",
            "--timestamp=unix",
        ],
        DEADLINE,
    )
    .await
    .and_then(|out| out.strip_prefix('@')?.parse().ok());
    Process {
        pid,
        cpu: cpu.filter(|_| memory.is_some()).unwrap_or(0.0),
        memory: memory.unwrap_or(0.0),
        memory_mb: resident / 1024.0,
        since,
    }
}

/// The version number in the banner of `freeradius -v`, empty when it cannot be read.
pub async fn freeradius_version() -> String {
    let banner = printed("freeradius", &["-v"], DEADLINE)
        .await
        .unwrap_or_default();
    banner
        .split_once("Version ")
        .map(|(_, rest)| {
            rest.chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect()
        })
        .unwrap_or_default()
}

/// Runs `systemctl` and returns what it printed; a failure reads like the one the legacy route answers with.
pub async fn ran(args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("systemctl");
    command.args(args).kill_on_drop(true);
    let failed = |reason: &str| format!("Command failed: systemctl {}\n{reason}", args.join(" "));
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .map_err(|_| failed("timed out"))?
        .map_err(|error| failed(&error.to_string()))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(failed(&String::from_utf8_lossy(&output.stderr)))
    }
}
