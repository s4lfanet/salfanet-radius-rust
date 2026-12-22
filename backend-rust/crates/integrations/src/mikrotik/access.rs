//! The router changes that give a customer their access back, as in the legacy `ppp-secret.service.ts`,
//! `arp-hotspot.service.ts` and `coa-handler.service.ts`. Every function opens its own connection.

use std::time::Duration;

use tokio::net::TcpStream;

use super::{Endpoint, Error, Record, Session, connect};

/// Connect, login and every command of one change; the legacy limits are 15 to 20 seconds.
const DEADLINE: Duration = Duration::from_secs(20);

async fn within<T>(work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    tokio::time::timeout(DEADLINE, work)
        .await
        .map_err(|_| Error::Timeout)?
}

fn id(row: &Record) -> Option<&str> {
    row.get(".id").map(String::as_str).filter(|v| !v.is_empty())
}

/// Enables the PPP secret of a customer with the given password and profile, or adds it when the router has none.
pub async fn enable_ppp_secret(
    endpoint: &Endpoint,
    username: &str,
    password: &str,
    profile: &str,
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
        send(&mut session, &words).await
    })
    .await
}

/// Enables the hotspot user of a customer with the given password, or adds it when the router has none.
pub async fn enable_hotspot_user(
    endpoint: &Endpoint,
    username: &str,
    password: &str,
) -> Result<(), Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let filter = format!("?name={username}");
        let users = session
            .command(&["/ip/hotspot/user/print", &filter])
            .await?;
        let words = match users.first() {
            Some(row) => vec![
                "/ip/hotspot/user/set".to_owned(),
                format!("=.id={}", id(row).ok_or(Error::Protocol("row without id"))?),
                "=disabled=no".to_owned(),
                format!("=password={password}"),
            ],
            None => vec![
                "/ip/hotspot/user/add".to_owned(),
                format!("=name={username}"),
                format!("=password={password}"),
                "=disabled=no".to_owned(),
            ],
        };
        send(&mut session, &words).await
    })
    .await
}

async fn send(session: &mut Session<TcpStream>, words: &[String]) -> Result<(), Error> {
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
