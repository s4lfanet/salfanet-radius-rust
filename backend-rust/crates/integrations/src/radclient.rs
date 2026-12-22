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
