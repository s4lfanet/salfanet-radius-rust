//! The `payments` row of a bill. A payment link leaves one as `pending`, and a bill has only one, so whatever
//! settles the bill finishes that row. The legacy backend leaves it `pending`.

use chrono::NaiveDateTime;
use sqlx::MySqlConnection;

/// Finishes the pending row of a bill just settled; `method` `None` keeps the row's own. No row, nothing done.
pub(crate) async fn finish_pending(
    connection: &mut MySqlConnection,
    invoice: &str,
    amount: i64,
    method: Option<&str>,
    status: &str,
    paid_at: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE payments SET amount = ?, method = COALESCE(?, method), status = ?, paidAt = ?
          WHERE invoiceId = ? AND status = 'pending'",
    )
    .bind(amount)
    .bind(method)
    .bind(status)
    .bind(paid_at)
    .bind(invoice)
    .execute(connection)
    .await?;
    Ok(())
}
