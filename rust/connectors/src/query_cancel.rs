//! Rust-only server-side cancellation for `MySQL`.
//!
//! `KILL QUERY` is an administrative command, not user SQL: the engine never
//! interpolates user text or credentials into it. A short-lived connection is
//! opened from the same configuration as the profile pool so cancellation does
//! not compete with the pool's warm connections or its connection cap.

use std::time::Duration;

use my_dbms_domain::{AccessMode, ConnectionConfig};
use sqlx::{
    mysql::{MySqlConnection, MySqlDatabaseError},
    Connection as _,
};

use crate::{
    apply_read_only_session, map_sqlx_error, mysql_connect_options, ConnectorError,
    DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_QUERY_TIMEOUT_SECS,
};

/// Typed outcome of one engine-issued `KILL QUERY`.
///
/// `PermissionDenied` is the signal for the caller (UI) to stop exposing the
/// cancellation action for this profile; the engine never decides UI itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MysqlCancelOutcome {
    /// The server accepted the command for this connection id.
    Killed,
    /// The id was already gone when the command arrived; nothing was changed.
    AlreadyFinished,
    /// The account lacks the server privilege required to kill another session.
    PermissionDenied,
}

/// Issues `KILL QUERY <connection_id>` on a separate short-lived connection
/// built from the same profile configuration as the pool.
///
/// The id is bounded to a non-zero `u32` before it can reach the server, so the
/// generated statement contains only a decimal integer. No log record includes
/// the statement or the password. Read-only profiles get the same server-side
/// read-only session setup as their pooled connections; server privileges
/// remain the final authority.
///
/// # Errors
///
/// Returns a stable connector error when the id is out of range, the separate
/// connection cannot be opened, or the command fails for a reason other than a
/// missing thread or insufficient privilege.
pub async fn cancel_mysql_query(
    config: &ConnectionConfig,
    connection_id: u64,
) -> Result<MysqlCancelOutcome, ConnectorError> {
    if !valid_connection_id(connection_id) {
        return Err(ConnectorError::BoundExceeded {
            kind: "connection id",
            maximum: u32::MAX,
        });
    }

    let connect_timeout = Duration::from_secs(u64::from(
        config
            .connect_timeout_secs
            .unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECS),
    ));
    let query_timeout = Duration::from_secs(u64::from(
        config
            .query_timeout_secs
            .unwrap_or(DEFAULT_QUERY_TIMEOUT_SECS),
    ));
    let options = mysql_connect_options(config);

    let mut connection = match tokio::time::timeout(
        connect_timeout,
        MySqlConnection::connect_with(&options),
    )
    .await
    {
        Ok(Ok(connection)) => connection,
        Ok(Err(error)) => return Err(map_sqlx_error(&error, "kill query connect")),
        Err(_) => {
            return Err(ConnectorError::OperationTimedOut {
                operation: "kill query connect",
            })
        }
    };

    if config.access_mode == AccessMode::ReadOnly {
        apply_read_only_session(&mut connection)
            .await
            .map_err(|error| map_sqlx_error(&error, "kill query session"))?;
    }

    // The only interpolated value is the validated integer above. There is no
    // tracing call here: neither the statement nor the connection config is
    // ever written to a log.
    let statement = format!("KILL QUERY {connection_id}");
    match tokio::time::timeout(
        query_timeout,
        sqlx::raw_sql(&statement).execute(&mut connection),
    )
    .await
    {
        Ok(Ok(_)) => Ok(MysqlCancelOutcome::Killed),
        Ok(Err(error)) => {
            let code = mysql_error_number(&error);
            // `ER_NO_SUCH_THREAD`: the query finished before the command arrived.
            if code == Some(1094) {
                Ok(MysqlCancelOutcome::AlreadyFinished)
            } else if is_cancel_permission_error(code) {
                Ok(MysqlCancelOutcome::PermissionDenied)
            } else {
                Err(map_sqlx_error(&error, "kill query"))
            }
        }
        Err(_) => Err(ConnectorError::OperationTimedOut {
            operation: "kill query",
        }),
    }
}

pub(crate) fn valid_connection_id(connection_id: u64) -> bool {
    connection_id != 0 && connection_id <= u64::from(u32::MAX)
}

/// Server errors that mean this account cannot kill another session, including
/// `ER_KILL_DENIED_ERROR` (1095). Callers use the typed permission outcome to
/// hide the explicit Stop action instead of surfacing a confusing error.
fn is_cancel_permission_error(code: Option<u16>) -> bool {
    matches!(
        code,
        Some(1044 | 1045 | 1095 | 1130 | 1142 | 1227 | 1370 | 3168)
    )
}

fn mysql_error_number(error: &sqlx::Error) -> Option<u16> {
    let sqlx::Error::Database(database_error) = error else {
        return None;
    };
    database_error
        .as_error()
        .downcast_ref::<MySqlDatabaseError>()
        .map(MySqlDatabaseError::number)
}

#[cfg(test)]
mod tests {
    use super::{is_cancel_permission_error, valid_connection_id};

    #[test]
    fn connection_id_bounds_match_mysql_unsigned_32_bit_ids() {
        assert!(!valid_connection_id(0));
        assert!(valid_connection_id(1));
        assert!(valid_connection_id(u64::from(u32::MAX)));
        assert!(!valid_connection_id(u64::from(u32::MAX) + 1));
        assert!(!valid_connection_id(u64::MAX));
    }

    #[test]
    fn kill_denied_error_is_a_permission_denial() {
        assert!(is_cancel_permission_error(Some(1095)));
        for code in [1044, 1045, 1130, 1142, 1227, 1370, 3168] {
            assert!(is_cancel_permission_error(Some(code)), "code {code}");
        }
        assert!(!is_cancel_permission_error(Some(1094)));
        assert!(!is_cancel_permission_error(None));
    }
}
