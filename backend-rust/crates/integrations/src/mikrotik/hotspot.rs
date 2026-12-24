//! Hotspot vouchers and their profiles on the router (`hotspot-voucher.service.ts`, `hotspot-profile.service.ts`).
//!
//! The legacy code opens a connection and lists every hotspot user again for each voucher. Here one connection and one
//! list serve a whole batch; the changes made on the router are the same.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use tokio::net::TcpStream;

use super::{
    Endpoint, Error, Record, Session,
    access::{id, send},
    connect,
};

type Conn = Session<TcpStream>;

/// For the connection with its login, and for each command after it. A batch as a whole has no limit.
const STEP: Duration = Duration::from_secs(20);

async fn step<T>(work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    tokio::time::timeout(STEP, work)
        .await
        .map_err(|_| Error::Timeout)?
}

async fn list(session: &mut Conn, command: &str) -> Result<Vec<Record>, Error> {
    step(session.command(&[command])).await
}

fn row_id(row: &Record) -> Result<String, Error> {
    Ok(format!(
        "=.id={}",
        id(row).ok_or(Error::Protocol("row without id"))?
    ))
}

async fn change(session: &mut Conn, words: Vec<String>) -> Result<(), Error> {
    step(send(session, &words)).await
}

async fn remove(session: &mut Conn, command: &str, row: &Record) -> Result<(), Error> {
    change(session, vec![command.to_owned(), row_id(row)?]).await
}

/// A refusal concerns one row; anything else means the connection is gone.
fn refused(result: Result<(), Error>) -> Result<Option<String>, Error> {
    match result {
        Ok(()) => Ok(None),
        Err(error @ (Error::Refused(_) | Error::Protocol("row without id"))) => {
            Ok(Some(error.to_string()))
        }
        Err(error) => Err(error),
    }
}

pub struct Voucher {
    pub code: String,
    pub password: String,
    pub profile: String,
    pub comment: String,
}

/// Adds the vouchers as hotspot users, or updates the ones the router has. Returns the refusals by code.
pub async fn put_vouchers(
    endpoint: &Endpoint,
    vouchers: &[Voucher],
) -> Result<HashMap<String, String>, Error> {
    let mut session = step(connect(endpoint)).await?;
    let users = list(&mut session, "/ip/hotspot/user/print").await?;
    let known: HashMap<&str, &Record> = users
        .iter()
        .filter_map(|row| Some((row.get("name")?.as_str(), row)))
        .collect();
    let mut refusals = HashMap::new();
    for voucher in vouchers {
        let mut words = match known.get(voucher.code.as_str()) {
            Some(row) => vec!["/ip/hotspot/user/set".to_owned(), row_id(row)?],
            None => vec![
                "/ip/hotspot/user/add".to_owned(),
                format!("=name={}", voucher.code),
            ],
        };
        words.push(format!("=password={}", voucher.password));
        words.push(format!("=profile={}", voucher.profile));
        words.push(format!("=comment={}", voucher.comment));
        if let Some(reason) = refused(change(&mut session, words).await)? {
            refusals.insert(voucher.code.clone(), reason);
        }
    }
    Ok(refusals)
}

/// Takes hotspot users away together with their sessions, cookies and expiry schedulers. Returns the refusals by code.
pub async fn remove_vouchers(
    endpoint: &Endpoint,
    codes: &HashSet<&str>,
) -> Result<HashMap<String, String>, Error> {
    let mut session = step(connect(endpoint)).await?;
    let users = list(&mut session, "/ip/hotspot/user/print").await?;
    take_away(&mut session, &users, codes).await
}

async fn take_away(
    session: &mut Conn,
    users: &[Record],
    codes: &HashSet<&str>,
) -> Result<HashMap<String, String>, Error> {
    let named = |row: &Record, key: &str| row.get(key).is_some_and(|v| codes.contains(v.as_str()));
    let users: Vec<&Record> = users.iter().filter(|row| named(row, "name")).collect();
    let mut refusals = HashMap::new();
    if users.is_empty() {
        return Ok(refusals);
    }
    for (print, key, command) in [
        (
            "/ip/hotspot/active/print",
            "user",
            "/ip/hotspot/active/remove",
        ),
        (
            "/ip/hotspot/cookie/print",
            "user",
            "/ip/hotspot/cookie/remove",
        ),
    ] {
        for row in list(session, print).await?.iter().filter(|r| named(r, key)) {
            refused(remove(session, command, row).await)?;
        }
    }
    for row in users {
        if let Some(reason) = refused(remove(session, "/ip/hotspot/user/remove", row).await)? {
            refusals.insert(row.get("name").cloned().unwrap_or_default(), reason);
        }
    }
    for row in list(session, "/system/scheduler/print")
        .await?
        .iter()
        .filter(|r| named(r, "name"))
    {
        refused(remove(session, "/system/scheduler/remove", row).await)?;
    }
    Ok(refusals)
}

pub struct Profile {
    pub name: String,
    pub speed: String,
    /// A RouterOS time such as `30d`.
    pub validity: String,
    pub shared_users: i32,
    pub cost: i32,
    pub price: i32,
}

/// Starts the voucher's clock at the first login: a scheduler that removes the user again, and a line in the day's
/// sales script.
fn on_login(profile: &Profile) -> String {
    let Profile {
        validity,
        cost,
        price,
        ..
    } = profile;
    [
        format!(":local validity \"{validity}\";"),
        format!(":local price \"{cost}\";"),
        format!(":local sales \"{price}\";"),
        ":if ([:len [/system scheduler find name=$user]] = 0) do={".to_owned(),
        "  :local date [/system clock get date];".to_owned(),
        "  :local time [/system clock get time];".to_owned(),
        "  :local comment [/ip hotspot user get [find name=$user] comment];".to_owned(),
        "  :local phone [:pick $comment 0 [:find $comment \"-\"]];".to_owned(),
        "  :local seller [:pick $comment ([:find $comment \"-\"] + 1) [:len $comment]];".to_owned(),
        format!("  /system scheduler add name=$user interval=\"{validity}\" on-event=\"/ip hotspot user remove [find name=$user]; /ip hotspot active remove [find user=$user]; /ip hotspot cookie remove [find user=$user]; /system scheduler remove [find name=$user]\" policy=read,write;"),
        "  :local trx \"$user/$price/$sales/$date/$time/$phone/$seller\";".to_owned(),
        "  :if ([:len [/system script find name=$date]] = 0) do={".to_owned(),
        "    /system script add name=$date source=$trx policy=read,write;".to_owned(),
        "  } else={".to_owned(),
        "    :local oldContent [/system script get [find name=$date] source];".to_owned(),
        "    /system script set [find name=$date] source=($oldContent . \"\\n\" . $trx);".to_owned(),
        "  }".to_owned(),
        "}".to_owned(),
    ]
    .concat()
}

/// Whether the router had the profile already.
pub async fn put_profile(endpoint: &Endpoint, profile: &Profile) -> Result<bool, Error> {
    let mut session = step(connect(endpoint)).await?;
    let profiles = list(&mut session, "/ip/hotspot/user/profile/print").await?;
    let existing = profiles
        .iter()
        .find(|row| row.get("name").is_some_and(|n| *n == profile.name));
    let mut words = match existing {
        Some(row) => {
            clear_script(&mut session, row).await?;
            vec!["/ip/hotspot/user/profile/set".to_owned(), row_id(row)?]
        }
        None => vec![
            "/ip/hotspot/user/profile/add".to_owned(),
            format!("=name={}", profile.name),
        ],
    };
    words.extend([
        format!("=rate-limit={}", profile.speed),
        format!("=session-timeout={}", profile.validity),
        "=idle-timeout=none".to_owned(),
        "=keepalive-timeout=00:02:00".to_owned(),
        format!("=mac-cookie-timeout={}", profile.validity),
        format!("=on-login={}", on_login(profile)),
    ]);
    if profile.shared_users > 1 {
        words.push(format!("=shared-users={}", profile.shared_users));
    } else if existing.is_some() {
        words.push("=shared-users=1".to_owned());
    }
    change(&mut session, words).await?;
    Ok(existing.is_some())
}

async fn clear_script(session: &mut Conn, row: &Record) -> Result<(), Error> {
    let words = vec![
        "/ip/hotspot/user/profile/set".to_owned(),
        row_id(row)?,
        "=on-login=".to_owned(),
    ];
    refused(change(session, words).await).map(|_| ())
}

/// Takes a profile away with every user that has it. `false` when the router had none.
pub async fn remove_profile(endpoint: &Endpoint, name: &str) -> Result<bool, Error> {
    let mut session = step(connect(endpoint)).await?;
    let profiles = list(&mut session, "/ip/hotspot/user/profile/print").await?;
    let Some(row) = profiles
        .iter()
        .find(|row| row.get("name").is_some_and(|n| n == name))
    else {
        return Ok(false);
    };
    clear_script(&mut session, row).await?;
    let users = list(&mut session, "/ip/hotspot/user/print").await?;
    let codes: HashSet<&str> = users
        .iter()
        .filter(|row| row.get("profile").is_some_and(|p| p == name))
        .filter_map(|row| row.get("name").map(String::as_str))
        .collect();
    take_away(&mut session, &users, &codes).await?;
    remove(&mut session, "/ip/hotspot/user/profile/remove", row).await?;
    Ok(true)
}

/// What a router knows about its vouchers.
pub struct Status {
    /// Names with a running session.
    pub active: HashSet<String>,
    /// Names whose expiry scheduler, made at the first login, still runs.
    pub scheduled: HashSet<String>,
    pub users: HashSet<String>,
    /// Name and text of every script, some of which are the sales of a day.
    pub scripts: Vec<(String, String)>,
}

pub async fn status(endpoint: &Endpoint) -> Result<Status, Error> {
    let mut session = step(connect(endpoint)).await?;
    let names = |rows: Vec<Record>, key: &str| -> HashSet<String> {
        rows.into_iter()
            .filter(|row| row.get("disabled").is_none_or(|d| d != "true"))
            .filter_map(|mut row| row.remove(key))
            .filter(|name| !name.is_empty())
            .collect()
    };
    let active = names(
        list(&mut session, "/ip/hotspot/active/print").await?,
        "user",
    );
    let scheduled = names(list(&mut session, "/system/scheduler/print").await?, "name");
    let users = list(&mut session, "/ip/hotspot/user/print")
        .await?
        .into_iter()
        .filter_map(|mut row| row.remove("name"))
        .collect();
    let scripts = list(&mut session, "/system/script/print")
        .await?
        .into_iter()
        .filter_map(|mut row| Some((row.remove("name")?, row.remove("source")?)))
        .collect();
    Ok(Status {
        active,
        scheduled,
        users,
        scripts,
    })
}

/// Hotspot users that Salfanet made, by name; `profile` keeps only the ones with that profile.
pub async fn own_users(endpoint: &Endpoint, profile: Option<&str>) -> Result<Vec<String>, Error> {
    const SYSTEM: [&str; 4] = ["admin", "default", "guest", "operator"];
    let mut session = step(connect(endpoint)).await?;
    Ok(list(&mut session, "/ip/hotspot/user/print")
        .await?
        .into_iter()
        .filter(|row| {
            profile.is_none_or(|wanted| row.get("profile").is_some_and(|p| p == wanted))
                && row
                    .get("comment")
                    .is_some_and(|c| c.starts_with("salfanet:"))
        })
        .filter_map(|mut row| row.remove("name"))
        .filter(|name| !name.is_empty() && !SYSTEM.contains(&name.to_lowercase().as_str()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_script_carries_the_validity_and_prices() {
        let script = on_login(&Profile {
            name: "p".to_owned(),
            speed: "2M/2M".to_owned(),
            validity: "1d".to_owned(),
            shared_users: 1,
            cost: 3000,
            price: 5000,
        });
        assert!(script.starts_with(
            ":local validity \"1d\";:local price \"3000\";:local sales \"5000\";:if (["
        ));
        assert!(script.contains("interval=\"1d\" on-event="));
        // A backslash and an n, which RouterOS reads as a line break.
        assert!(script.contains("$oldContent . \"\\n\" . $trx"));
        assert!(script.ends_with("  }}"));
    }
}
