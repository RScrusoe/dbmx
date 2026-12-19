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
    connection_id != 0 && u32::try_from(connection_id).is_ok()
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
    use std::error::Error as StdError;

    use my_dbms_domain::{AccessMode, ConnectionConfig, TlsMode};
    use sqlx::error::{DatabaseError, ErrorKind};
    use tokio::{io::AsyncReadExt, net::TcpListener};

    use super::{
        cancel_mysql_query, is_cancel_permission_error, mysql_error_number, valid_connection_id,
    };
    use crate::ConnectorError;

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

    fn config(port: u16, connect_timeout_secs: Option<u32>) -> ConnectionConfig {
        ConnectionConfig {
            host: "127.0.0.1".to_owned(),
            port,
            username: "cancel-test".to_owned(),
            password: "not-a-real-secret".to_owned(),
            access_mode: AccessMode::ReadWrite,
            tls_mode: TlsMode::Disabled,
            connect_timeout_secs,
            query_timeout_secs: Some(1),
        }
    }

    #[tokio::test]
    async fn missing_or_out_of_range_connection_id_is_rejected_before_any_connect() {
        for invalid in [0_u64, u64::from(u32::MAX) + 1, u64::MAX] {
            assert_eq!(
                cancel_mysql_query(&config(1, Some(1)), invalid).await,
                Err(ConnectorError::BoundExceeded {
                    kind: "connection id",
                    maximum: u32::MAX,
                }),
                "id {invalid} must be rejected before a connection is opened"
            );
        }
    }

    #[tokio::test]
    async fn refused_kill_connection_maps_to_a_connection_failure() {
        // Port 1 is closed on the test host; no MySQL server is involved.
        assert_eq!(
            cancel_mysql_query(&config(1, Some(2)), 42).await,
            Err(ConnectorError::ConnectionFailed {
                operation: "kill query connect",
            })
        );
    }

    #[tokio::test]
    async fn stalled_kill_connection_times_out_instead_of_issuing_a_kill() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("local listener should bind");
        let port = listener
            .local_addr()
            .expect("bound listener has an address")
            .port();
        let stalled = tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut probe = [0_u8; 1];
                let _ = socket.read(&mut probe).await;
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            }
        });

        assert_eq!(
            cancel_mysql_query(&config(port, Some(1)), 42).await,
            Err(ConnectorError::OperationTimedOut {
                operation: "kill query connect",
            })
        );
        stalled.abort();
    }

    #[derive(Debug)]
    struct ForeignDatabaseError;

    impl std::fmt::Display for ForeignDatabaseError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("foreign database error")
        }
    }

    impl StdError for ForeignDatabaseError {}

    impl DatabaseError for ForeignDatabaseError {
        fn message(&self) -> &'static str {
            "foreign database error"
        }

        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    #[test]
    fn non_mysql_errors_have_no_mysql_error_number() {
        assert_eq!(mysql_error_number(&sqlx::Error::RowNotFound), None);
        assert_eq!(
            mysql_error_number(&sqlx::Error::Database(Box::new(ForeignDatabaseError))),
            None,
            "a non-MySQL database error must not be read as a MySQL error code"
        );
    }
}

/// Live repro for Q12: Stop (`KILL QUERY`) then an immediate browse on a pool
/// forced to one connection. A delayed or misdirected kill flag must not
/// interrupt the browse that inherits the cancelled connection.
#[cfg(test)]
mod live_tests {
    use std::{env, time::Duration};

    use my_dbms_domain::{AccessMode, ConnectionConfig, QueryRequest, TableBrowseRequest, TlsMode};
    use sqlx::mysql::MySqlPoolOptions;

    use super::{cancel_mysql_query, MysqlCancelOutcome};
    use crate::{mysql_connect_options, DatabaseExplorer, MySqlExplorer};

    const FIXTURE_DB: &str = "mydbms_it";
    const TABLE: &str = "types_kitchen";

    fn env_or(name: &str, fallback: &str) -> String {
        env::var(name).unwrap_or_else(|_| fallback.to_owned())
    }

    fn live_config() -> ConnectionConfig {
        ConnectionConfig {
            host: env_or("MYSQL_TEST_HOST", "127.0.0.1"),
            port: env::var("MYSQL_TEST_PORT")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(13306),
            username: env_or("MYSQL_TEST_USERNAME", "root"),
            password: env_or("MYSQL_TEST_PASSWORD", "mydbms-test"),
            access_mode: AccessMode::ReadWrite,
            tls_mode: TlsMode::Disabled,
            connect_timeout_secs: None,
            query_timeout_secs: None,
        }
    }

    fn browse_request() -> TableBrowseRequest {
        TableBrowseRequest {
            offset: 0,
            page_size: 25,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        }
    }

    #[tokio::test]
    #[ignore = "requires live MySQL (MYDBMS_TEST_MYSQL_URL / MYSQL_TEST_*)"]
    async fn stop_then_immediate_browse_does_not_interrupt_reused_connection() {
        let config = live_config();
        let pool = MySqlPoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .connect_with(mysql_connect_options(&config))
            .await
            .expect("live MySQL should accept the single pooled connection");
        assert_eq!(
            pool.size(),
            1,
            "the repro needs exactly one pooled connection"
        );
        let explorer = MySqlExplorer::from_pool(pool);

        // One long-running statement owns the only pooled connection. `join!`
        // keeps it concurrent with Stop without borrowing a 'static future.
        let long_request = QueryRequest {
            sql: "SELECT SLEEP(3)".to_owned(),
            row_limit: 1,
        };
        let long_query = explorer.execute_query(FIXTURE_DB, &long_request);
        let stop_and_browse = async {
            let connection_id = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(id) = explorer.last_query_connection_id() {
                        return id;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the running query must capture its server connection id");

            let outcome = cancel_mysql_query(&config, connection_id)
                .await
                .expect("KILL QUERY should reach the server");
            assert_eq!(outcome, MysqlCancelOutcome::Killed);

            // No yield or delay: the browse waits for the one connection and
            // must not inherit a kill flag or be killed by a late KILL.
            let page = explorer
                .fetch_page(FIXTURE_DB, TABLE, &browse_request())
                .await;
            assert!(
                page.is_ok(),
                "immediate browse after Stop must not be interrupted: {page:?}"
            );
        };
        let (query_result, ()) = tokio::join!(long_query, stop_and_browse);
        // The interrupted statement may fail; the browse must not.
        let _ = query_result;

        // A follow-up browse proves no delayed kill landed on the reused socket.
        let second = explorer
            .fetch_page(FIXTURE_DB, TABLE, &browse_request())
            .await;
        assert!(
            second.is_ok(),
            "reused connection must stay healthy after Stop: {second:?}"
        );
    }
}
