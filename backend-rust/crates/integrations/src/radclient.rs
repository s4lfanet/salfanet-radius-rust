//! A RADIUS Disconnect-Request (RFC 5176) through FreeRADIUS `radclient`, as the legacy backend sends it.

use std::{process::Stdio, time::Duration};

use secrecy::{ExposeSecret, SecretString};
use tokio::{io::AsyncWriteExt, process::Command};

const DEADLINE: Duration = Duration::from_secs(8);

/// Sends the attributes to port 3799 of `address`; `true` when the router acknowledged. The program is run without
/// a shell.
pub async fn disconnect(
    address: &str,
    secret: &SecretString,
    attributes: &[(&str, &str)],
) -> std::io::Result<bool> {
    let packet = packet(attributes);
    let mut child = Command::new("radclient")
        .args(["-d", "/usr/share/freeradius", "-t", "2", "-r", "1", "-x"])
        .arg(format!("{address}:3799"))
        .arg("disconnect")
        .arg(secret.expose_secret())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let work = async {
        if let Some(mut input) = child.stdin.take() {
            input.write_all(packet.as_bytes()).await?;
        }
        child.wait_with_output().await
    };
    let output = tokio::time::timeout(DEADLINE, work)
        .await
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
    let said = String::from_utf8_lossy(&output.stdout);
    Ok(output.status.success() && (said.contains("Disconnect-ACK") || said.contains("code 44")))
}

/// What `radclient` printed, or why it did not finish. The command line holds the secret, so it is never part of
/// the error text.
pub struct Output {
    pub ok: bool,
    pub text: String,
}

/// A CoA-Request (`kind` = `coa`) or Disconnect-Request (`disconnect`) with the timing of the legacy CoA route.
/// The program is run without a shell, so no argument is ever read as a command.
pub async fn send(
    address: &str,
    port: &str,
    kind: &str,
    secret: &SecretString,
    attributes: &[(&str, &str)],
) -> std::io::Result<Output> {
    if address.starts_with('-') {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
    }
    let packet = packet(attributes);
    let mut command = Command::new("radclient");
    command
        .args(["-x", "-d", "/usr/share/freeradius", "-t", "3", "-r", "1"])
        .arg(format!("{address}:{port}"))
        .arg(kind);
    if !secret.expose_secret().is_empty() {
        command.arg(secret.expose_secret());
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let work = async {
        if let Some(mut input) = child.stdin.take() {
            input.write_all(packet.as_bytes()).await?;
        }
        child.wait_with_output().await
    };
    let output = tokio::time::timeout(Duration::from_secs(10), work)
        .await
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Ok(Output {
        ok: output.status.success(),
        text,
    })
}

/// Whether `radclient` is installed.
pub fn available() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("radclient").is_file()))
}

/// One `name=value` line per attribute. Line breaks are dropped, so a value cannot add an attribute.
fn packet(attributes: &[(&str, &str)]) -> String {
    attributes
        .iter()
        .map(|(name, value)| format!("{name}={}\n", value.replace(['\r', '\n'], "")))
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_value_cannot_add_a_line() {
        assert_eq!(
            super::packet(&[("User-Name", "a\nClass=x"), ("NAS-IP-Address", "1.2.3.4")]),
            "User-Name=aClass=x\nNAS-IP-Address=1.2.3.4\n"
        );
    }
}
