//! The router changes that give a customer their access back, as in the legacy `ppp-secret.service.ts`,
//! `arp-hotspot.service.ts` and `coa-handler.service.ts`. Every function opens its own connection.

use std::time::Duration;

use tokio::net::TcpStream;

use super::{Endpoint, Error, Record, Session, connect};

/// Connect, login and every command of one change; the legacy limits are 15 to 20 seconds.
const DEADLINE: Duration = Duration::from_secs(20);

pub(super) async fn within<T>(work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    tokio::time::timeout(DEADLINE, work)
        .await
        .map_err(|_| Error::Timeout)?
}

pub(super) fn id(row: &Record) -> Option<&str> {
    row.get(".id").map(String::as_str).filter(|v| !v.is_empty())
}

/// Enables the PPP secret of a customer with the given password and profile, or adds it when the router has none.
pub async fn enable_ppp_secret(
    endpoint: &Endpoint,
    username: &str,
    password: &str,
    profile: &str,
    comment: Option<&str>,
) -> Result<(), Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let secrets = session.command(&["/ppp/secret/print"]).await?;
        let existing = secrets
            .iter()
            .find(|row| row.get("name").is_some_and(|name| name == username));
        let mut words = match existing {
            Some(row) => vec![
                "/ppp/secret/set".to_owned(),
                format!("=.id={}", id(row).ok_or(Error::Protocol("row without id"))?),
                "=disabled=no".to_owned(),
            ],
            None => vec![
                "/ppp/secret/add".to_owned(),
                format!("=name={username}"),
                format!("=password={password}"),
                "=service=pppoe".to_owned(),
                "=disabled=no".to_owned(),
            ],
        };
        if !profile.is_empty() {
            words.push(format!("=profile={profile}"));
        }
        // An empty password would blank the one on the router.
        if existing.is_some() && !password.is_empty() {
            words.push(format!("=password={password}"));
        }
        // Like the legacy service, only a new secret gets the comment.
        if let (None, Some(comment)) = (existing, comment) {
            words.push(format!("=comment={comment}"));
        }
        send(&mut session, &words).await
    })
    .await
}

/// Disables the PPP secret of a customer, leaving its profile and password, or adds a disabled one when the router
/// has none.
pub async fn disable_ppp_secret(
    endpoint: &Endpoint,
    username: &str,
    password: &str,
    comment: Option<&str>,
) -> Result<(), Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let secrets = session.command(&["/ppp/secret/print"]).await?;
        let existing = secrets
            .iter()
            .find(|row| row.get("name").is_some_and(|name| name == username));
        let mut words = match existing {
            Some(row) => vec![
                "/ppp/secret/set".to_owned(),
                format!("=.id={}", id(row).ok_or(Error::Protocol("row without id"))?),
                "=disabled=yes".to_owned(),
            ],
            None => vec![
                "/ppp/secret/add".to_owned(),
                format!("=name={username}"),
                format!("=password={password}"),
                "=service=pppoe".to_owned(),
                "=disabled=yes".to_owned(),
            ],
        };
        if let (None, Some(comment)) = (existing, comment) {
            words.push(format!("=comment={comment}"));
        }
        send(&mut session, &words).await
    })
    .await
}

/// Writes password, profile and enabled state to an existing PPP secret. A router without the secret is left alone.
pub async fn update_ppp_secret(
    endpoint: &Endpoint,
    username: &str,
    password: &str,
    profile: &str,
    disabled: bool,
    comment: Option<&str>,
) -> Result<(), Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let secrets = session.command(&["/ppp/secret/print"]).await?;
        let Some(row) = secrets
            .iter()
            .find(|row| row.get("name").is_some_and(|name| name == username))
        else {
            return Ok(());
        };
        let mut words = vec![
            "/ppp/secret/set".to_owned(),
            format!("=.id={}", id(row).ok_or(Error::Protocol("row without id"))?),
            format!("=disabled={}", if disabled { "yes" } else { "no" }),
        ];
        // An empty password would blank the one on the router.
        if !password.is_empty() {
            words.push(format!("=password={password}"));
        }
        if !profile.is_empty() {
            words.push(format!("=profile={profile}"));
        }
        if let Some(comment) = comment {
            words.push(format!("=comment={comment}"));
        }
        send(&mut session, &words).await
    })
    .await
}

/// The names of the PPP secrets a router holds.
pub async fn ppp_secret_names(endpoint: &Endpoint) -> Result<Vec<String>, Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let secrets = session.command(&["/ppp/secret/print"]).await?;
        Ok(secrets
            .iter()
            .filter_map(|row| row.get("name").cloned())
            .collect())
    })
    .await
}

/// Sets the hotspot user of a customer to enabled or disabled, or adds it when the router has none.
pub async fn set_hotspot_user(
    endpoint: &Endpoint,
    username: &str,
    password: &str,
    disabled: bool,
    comment: Option<&str>,
) -> Result<(), Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let filter = format!("?name={username}");
        let users = session
            .command(&["/ip/hotspot/user/print", &filter])
            .await?;
        let disabled = format!("=disabled={}", if disabled { "yes" } else { "no" });
        let password = format!("=password={password}");
        let mut words = match users.first() {
            Some(row) => vec![
                "/ip/hotspot/user/set".to_owned(),
                format!("=.id={}", id(row).ok_or(Error::Protocol("row without id"))?),
                disabled,
                password,
            ],
            None => vec![
                "/ip/hotspot/user/add".to_owned(),
                format!("=name={username}"),
                password,
                disabled,
            ],
        };
        if let Some(comment) = comment {
            words.push(format!("=comment={comment}"));
        }
        send(&mut session, &words).await
    })
    .await
}

/// Puts an address on a firewall address list unless it is there already.
pub async fn add_to_address_list(
    endpoint: &Endpoint,
    list: &str,
    address: &str,
) -> Result<(), Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let of_list = format!("?list={list}");
        let of_address = format!("?address={address}");
        let found = session
            .command(&["/ip/firewall/address-list/print", &of_list, &of_address])
            .await?;
        if !found.is_empty() {
            return Ok(());
        }
        let words = [
            "/ip/firewall/address-list/add".to_owned(),
            format!("=list={list}"),
            format!("=address={address}"),
            "=comment=auto-isolated".to_owned(),
        ];
        send(&mut session, &words).await
    })
    .await
}

pub(super) async fn send(session: &mut Session<TcpStream>, words: &[String]) -> Result<(), Error> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    session.command(&words).await.map(|_| ())
}

/// Removes the rows `print` returns for `filter`, at most `limit` of them, and says how many went. A row that
/// cannot be removed does not stop the others.
async fn remove(
    endpoint: &Endpoint,
    print: &str,
    filter: String,
    removal: &str,
    limit: usize,
) -> Result<usize, Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let rows = session.command(&[print, &filter]).await?;
        let mut removed = 0;
        for row_id in rows.iter().filter_map(id).take(limit) {
            let word = format!("=.id={row_id}");
            match session.command(&[removal, &word]).await {
                Ok(_) => removed += 1,
                Err(error @ Error::Refused(_)) => {
                    tracing::warn!(host = %endpoint.host, %error, removal, "session not removed");
                }
                Err(error) => return Err(error),
            }
        }
        Ok(removed)
    })
    .await
}

/// Disconnects every PPP session of the user.
pub async fn kick_ppp(endpoint: &Endpoint, username: &str) -> Result<usize, Error> {
    let filter = format!("?name={username}");
    remove(
        endpoint,
        "/ppp/active/print",
        filter,
        "/ppp/active/remove",
        usize::MAX,
    )
    .await
}

/// Why a hotspot session was not removed.
#[derive(Debug, thiserror::Error)]
pub enum HotspotKick {
    #[error("{0}")]
    Unreachable(#[from] Error),
    #[error("Failed to remove: {0}")]
    Remove(String),
}

/// Removes every hotspot session of the user, looking through the whole list when the router's own filter finds
/// none, as the legacy session route does. `false`: the user is not online there.
pub async fn kick_hotspot_listed(endpoint: &Endpoint, username: &str) -> Result<bool, HotspotKick> {
    let work = async {
        let mut session = connect(endpoint).await?;
        let filter = format!("?user={username}");
        let mut rows = session
            .command(&["/ip/hotspot/active/print", &filter])
            .await?;
        if rows.is_empty() {
            rows = session.print("/ip/hotspot/active/print").await?;
            rows.retain(|row| {
                ["user", "username", "name"]
                    .iter()
                    .any(|key| row.get(*key).is_some_and(|v| v == username))
            });
        }
        let found = !rows.is_empty();
        for row_id in rows.iter().filter_map(id) {
            let word = format!("=.id={row_id}");
            if let Err(error) = session.command(&["/ip/hotspot/active/remove", &word]).await {
                let said = match error {
                    Error::Refused(message) => message,
                    other => other.to_string(),
                };
                return Ok(Err(HotspotKick::Remove(said)));
            }
        }
        Ok(Ok(found))
    };
    within(work).await?
}

/// Disconnects the first PPP session of the user, as the legacy CoA handler does after its packet.
pub async fn kick_first_ppp(endpoint: &Endpoint, username: &str) -> Result<usize, Error> {
    let filter = format!("?name={username}");
    remove(
        endpoint,
        "/ppp/active/print",
        filter,
        "/ppp/active/remove",
        1,
    )
    .await
}

/// Disconnects every hotspot session of the user.
pub async fn kick_hotspot(endpoint: &Endpoint, username: &str) -> Result<usize, Error> {
    let filter = format!("?user={username}");
    remove(
        endpoint,
        "/ip/hotspot/active/print",
        filter,
        "/ip/hotspot/active/remove",
        usize::MAX,
    )
    .await
}

/// Reads every PPP profile and, over the same connection, rewrites the `on-up` and `on-down` scripts of those
/// `change` answers for.
pub async fn rewrite_ppp_scripts(
    endpoint: &Endpoint,
    change: impl Fn(&Record) -> Option<(String, String)>,
) -> Result<(), Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let profiles = session.command(&["/ppp/profile/print"]).await?;
        for profile in &profiles {
            let Some(row_id) = id(profile) else {
                continue;
            };
            if let Some((up, down)) = change(profile) {
                let words = [
                    "/ppp/profile/set".to_owned(),
                    format!("=.id={row_id}"),
                    format!("=on-up={up}"),
                    format!("=on-down={down}"),
                ];
                send(&mut session, &words).await?;
            }
        }
        Ok(())
    })
    .await
}

/// The PPP profiles of a router.
pub async fn ppp_profiles(endpoint: &Endpoint) -> Result<Vec<Record>, Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        session.command(&["/ppp/profile/print"]).await
    })
    .await
}
