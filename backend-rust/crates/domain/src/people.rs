//! Short lists of staff accounts that the admin screens offer in drop-downs.

use serde::Serialize;
use sqlx::{FromRow, MySqlPool};

#[derive(Serialize)]
pub struct Person {
    id: String,
    name: String,
    phone: String,
}

#[derive(Serialize)]
pub struct Assignees {
    technicians: Vec<Person>,
    collectors: Vec<Person>,
}

#[derive(FromRow)]
struct Row {
    id: String,
    name: String,
    phone: Option<String>,
}

fn people(rows: Vec<Row>) -> Vec<Person> {
    rows.into_iter()
        .map(|r| Person {
            id: r.id,
            name: r.name,
            phone: r.phone.unwrap_or_default(),
        })
        .collect()
}

/// Who an ONT removal task can be given to: technicians of both account kinds
/// (admin-side first), then collectors, each list by name.
pub async fn ont_removal_assignees(pool: &MySqlPool) -> Result<Assignees, sqlx::Error> {
    let admin_techs: Vec<Row> = sqlx::query_as(
        "SELECT id, name, phone FROM admin_users
         WHERE role = 'TECHNICIAN' AND isActive = 1 ORDER BY name ASC",
    )
    .fetch_all(pool)
    .await?;
    let field_techs: Vec<Row> = sqlx::query_as(
        "SELECT id, name, phoneNumber AS phone FROM technicians
         WHERE isActive = 1 ORDER BY name ASC",
    )
    .fetch_all(pool)
    .await?;
    let collectors: Vec<Row> = sqlx::query_as(
        "SELECT id, name, phone FROM admin_users
         WHERE role = 'COLLECTOR' AND isActive = 1 ORDER BY name ASC",
    )
    .fetch_all(pool)
    .await?;
    let mut technicians = people(admin_techs);
    technicians.extend(people(field_techs));
    Ok(Assignees {
        technicians,
        collectors: people(collectors),
    })
}

#[derive(Serialize, FromRow)]
pub struct Collector {
    id: String,
    name: String,
    username: String,
}

/// Active collectors for choosing who took a payment.
pub async fn active_collectors(pool: &MySqlPool) -> Result<Vec<Collector>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, name, username FROM admin_users
         WHERE role = 'COLLECTOR' AND isActive = 1 ORDER BY name ASC",
    )
    .fetch_all(pool)
    .await
}
