//! The router changes the outbox worker makes, as in the legacy `ppp-secret.service.ts` and
//! `arp-hotspot.service.ts`. Each call opens its own connection and can be run again safely. The returned text is the
//! legacy result message.

use super::{
    Endpoint, Error, Record, Session,
    access::{id, send, within},
    connect,
};
use tokio::net::TcpStream;

type Conn = Session<TcpStream>;

/// A PPP secret or hotspot user as the queued work describes it.
#[derive(Default)]
pub struct Account<'a> {
    pub username: &'a str,
    pub password: Option<&'a str>,
    pub profile: Option<&'a str>,
    pub address: Option<&'a str>,
    pub disabled: bool,
    pub comment: Option<&'a str>,
}

impl Account<'_> {
    fn disabled_word(&self) -> &'static str {
        if self.disabled { "yes" } else { "no" }
    }
}

fn filled(value: Option<&str>) -> Option<&str> {
    value.filter(|v| !v.is_empty())
}

fn row_id(row: &Record) -> Result<String, Error> {
    Ok(format!(
        "=.id={}",
        id(row).ok_or(Error::Protocol("row without id"))?
    ))
}

async fn run(session: &mut Conn, words: Vec<String>) -> Result<(), Error> {
    send(session, &words).await
}

async fn remove_all(session: &mut Conn, rows: &[Record], command: &str) -> Result<(), Error> {
    for row in rows {
        run(session, vec![command.to_owned(), row_id(row)?]).await?;
    }
    Ok(())
}

async fn find(session: &mut Conn, print: &str, filter: String) -> Result<Vec<Record>, Error> {
    session.command(&[print, &filter]).await
}

/// Adds the secret, or updates the one the router has. A comment written by hand stays.
pub async fn put_ppp_secret(endpoint: &Endpoint, account: &Account<'_>) -> Result<String, Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let secrets = session.command(&["/ppp/secret/print"]).await?;
        let existing = secrets
            .iter()
            .find(|row| row.get("name").is_some_and(|n| n == account.username));
        let disabled = account.disabled_word();
        let mut words = match existing {
            Some(row) => vec![
                "/ppp/secret/set".to_owned(),
                row_id(row)?,
                format!("=disabled={disabled}"),
            ],
            None => vec![
                "/ppp/secret/add".to_owned(),
                format!("=name={}", account.username),
                format!("=password={}", account.password.unwrap_or_default()),
                "=service=pppoe".to_owned(),
                format!("=disabled={disabled}"),
            ],
        };
        if existing.is_some()
            && let Some(password) = filled(account.password)
        {
            words.push(format!("=password={password}"));
        }
        if let Some(profile) = filled(account.profile) {
            words.push(format!("=profile={profile}"));
        }
        let ours = existing
            .and_then(|row| row.get("comment"))
            .is_none_or(|c| c.is_empty() || c.starts_with("Salfanet-"));
        if ours && let Some(comment) = account.comment {
            words.push(format!("=comment={comment}"));
        }
        let done = if existing.is_some() {
            "Updated existing secret"
        } else {
            "Created secret"
        };
        run(&mut session, words).await?;
        Ok(format!("{done} (disabled={disabled})"))
    })
    .await
}

/// With `only_comment` a secret whose comment does not start with it was made by someone else and stays.
pub async fn delete_ppp_secret(
    endpoint: &Endpoint,
    username: &str,
    only_comment: Option<&str>,
) -> Result<String, Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let secrets = session.command(&["/ppp/secret/print"]).await?;
        let Some(row) = secrets
            .iter()
            .find(|row| row.get("name").is_some_and(|n| n == username))
        else {
            return Ok("Already absent".to_owned());
        };
        if let Some(prefix) = filled(only_comment)
            && !row.get("comment").is_some_and(|c| c.starts_with(prefix))
        {
            return Ok(format!(
                "Dilewati: bukan secret buatan Salfanet (komentar tidak berawalan {prefix})"
            ));
        }
        run(
            &mut session,
            vec!["/ppp/secret/remove".to_owned(), row_id(row)?],
        )
        .await?;
        Ok("Deleted".to_owned())
    })
    .await
}

fn hotspot_words(command: &str, account: &Account<'_>) -> Vec<String> {
    vec![
        command.to_owned(),
        format!("=name={}", account.username),
        format!("=password={}", account.password.unwrap_or_default()),
        format!("=disabled={}", account.disabled_word()),
    ]
}

fn optional_words(words: &mut Vec<String>, account: &Account<'_>) {
    if let Some(profile) = filled(account.profile) {
        words.push(format!("=profile={profile}"));
    }
    if let Some(address) = filled(account.address) {
        words.push(format!("=address={address}"));
    }
    if let Some(comment) = account.comment {
        words.push(format!("=comment={comment}"));
    }
}

/// `create` and `update` of a hotspot user; `renamed_from` is the old name an update takes away first.
pub async fn put_hotspot_user(
    endpoint: &Endpoint,
    account: &Account<'_>,
    update: bool,
    renamed_from: Option<&str>,
) -> Result<String, Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let name = account.username;
        let renamed = filled(renamed_from).filter(|old| update && *old != name);
        if let Some(old) = renamed {
            let rows = find(
                &mut session,
                "/ip/hotspot/user/print",
                format!("?name={old}"),
            )
            .await?;
            remove_all(&mut session, &rows, "/ip/hotspot/user/remove").await?;
        }
        let existing = if renamed.is_some() {
            Vec::new()
        } else {
            find(
                &mut session,
                "/ip/hotspot/user/print",
                format!("?name={name}"),
            )
            .await?
        };
        let Some(row) = existing.first() else {
            let mut words = hotspot_words("/ip/hotspot/user/add", account);
            optional_words(&mut words, account);
            run(&mut session, words).await?;
            return Ok(match renamed {
                Some(old) => format!("Hotspot user renamed from {old} to {name}"),
                None if update => format!("Hotspot user {name} created (was missing on update)"),
                None => format!("Hotspot user {name} created"),
            });
        };
        let mut words = vec![
            "/ip/hotspot/user/set".to_owned(),
            row_id(row)?,
            format!("=disabled={}", account.disabled_word()),
        ];
        if let Some(password) = account.password {
            words.push(format!("=password={password}"));
        }
        if let Some(profile) = filled(account.profile) {
            words.push(format!("=profile={profile}"));
        }
        // An update may clear the address; a create over an existing user only sets one.
        let address = if update {
            account.address
        } else {
            filled(account.address)
        };
        if let Some(address) = address {
            words.push(format!("=address={address}"));
        }
        if let Some(comment) = account.comment {
            words.push(format!("=comment={comment}"));
        }
        run(&mut session, words).await?;
        Ok(if update {
            format!("Hotspot user {name} updated")
        } else {
            format!("Hotspot user {name} updated (was existing)")
        })
    })
    .await
}

pub async fn delete_hotspot_user(endpoint: &Endpoint, username: &str) -> Result<String, Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let filter = format!("?name={username}");
        let rows = find(&mut session, "/ip/hotspot/user/print", filter).await?;
        if rows.is_empty() {
            return Ok(format!("Hotspot user {username} already absent"));
        }
        remove_all(&mut session, &rows, "/ip/hotspot/user/remove").await?;
        Ok(format!("Hotspot user {username} deleted"))
    })
    .await
}

/// The ARP entry of a static-IP customer. `old_address` is taken away first when it differs; `update` only changes
/// the wording of the result.
pub async fn put_arp(
    endpoint: &Endpoint,
    address: &str,
    mac: Option<&str>,
    comment: Option<&str>,
    update: bool,
    old_address: Option<&str>,
) -> Result<String, Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        if let Some(old) = filled(old_address).filter(|old| update && *old != address) {
            let rows = find(&mut session, "/ip/arp/print", format!("?address={old}")).await?;
            remove_all(&mut session, &rows, "/ip/arp/remove").await?;
        }
        let existing = find(&mut session, "/ip/arp/print", format!("?address={address}")).await?;
        let mut words = match existing.first() {
            Some(row) => vec!["/ip/arp/set".to_owned(), row_id(row)?],
            None => vec!["/ip/arp/add".to_owned(), format!("=address={address}")],
        };
        if let Some(mac) = mac.filter(|m| !m.trim().is_empty()) {
            words.push(format!("=mac-address={mac}"));
        }
        if let Some(comment) = comment {
            words.push(format!("=comment={comment}"));
        }
        run(&mut session, words).await?;
        Ok(match (existing.is_empty(), update) {
            (false, false) => format!("ARP entry for {address} updated (was existing)"),
            (false, true) => format!("ARP entry for {address} updated"),
            (true, false) => format!("ARP entry for {address} created"),
            (true, true) => format!("ARP entry for {address} created (was missing on update)"),
        })
    })
    .await
}

pub async fn delete_arp(endpoint: &Endpoint, address: &str) -> Result<String, Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let filter = format!("?address={address}");
        let rows = find(&mut session, "/ip/arp/print", filter).await?;
        if rows.is_empty() {
            return Ok(format!("ARP entry for {address} already absent"));
        }
        remove_all(&mut session, &rows, "/ip/arp/remove").await?;
        Ok(format!("ARP entry for {address} deleted"))
    })
    .await
}

/// Whether the router takes this login.
pub async fn check_login(endpoint: &Endpoint) -> Result<(), Error> {
    within(async {
        connect(endpoint).await?;
        Ok(())
    })
    .await
}

/// Gives a running PPPoE session another speed: on the session itself (RouterOS 7), else on its queue. `false` when
/// the router has neither.
pub async fn set_ppp_rate(endpoint: &Endpoint, username: &str, rate: &str) -> Result<bool, Error> {
    within(async {
        let mut session = connect(endpoint).await?;
        let active = session.command(&["/ppp/active/print"]).await?;
        let running = active
            .iter()
            .find(|row| row.get("name").is_some_and(|n| n == username));
        if let Some(row) = running {
            let words = vec![
                "/ppp/active/set".to_owned(),
                row_id(row)?,
                format!("=rate-limit={rate}"),
            ];
            match run(&mut session, words).await {
                Ok(()) => return Ok(true),
                // Older versions cannot; the queue is next.
                Err(Error::Refused(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let queues = session.command(&["/queue/simple/print"]).await?;
        let wanted = format!("<pppoe-{username}>");
        let queue = queues.iter().find(|row| {
            row.get("name")
                .is_some_and(|n| *n == wanted || n == username)
        });
        let Some(queue) = queue else {
            return Ok(false);
        };
        let words = vec![
            "/queue/simple/set".to_owned(),
            row_id(queue)?,
            format!("=max-limit={rate}"),
        ];
        run(&mut session, words).await?;
        Ok(true)
    })
    .await
}
