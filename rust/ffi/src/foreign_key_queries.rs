//! Dispatch for process-lifetime foreign-key metadata.
//!
//! Foreign keys are only present on the `MySQL` catalog today. D1 has no FK
//! metadata path yet, so it reports an empty catalog rather than failing a
//! browse or menu build. This module is Rust-only: nothing here is exported to
//! `UniFFI`, so the Swift surface stays unchanged.

use crate::profile_explorer::ProfileExplorer;
use my_dbms_connectors::{ConnectorError, ForeignKeyDescription};

pub(crate) async fn fetch_foreign_keys(
    explorer: &ProfileExplorer,
    database: &str,
    table: &str,
) -> Result<Vec<ForeignKeyDescription>, ConnectorError> {
    match explorer {
        ProfileExplorer::MySql(explorer) => explorer.foreign_keys(database, table).await,
        ProfileExplorer::D1(_) => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ConnectionProfileInput, ExplorerEngine, ProfileAccessMode, ProfileEngine, ProfileTlsMode,
    };
    use my_dbms_connectors::d1::D1Explorer;

    #[test]
    fn d1_foreign_key_catalog_is_empty_without_running_wrangler() {
        let explorer = ProfileExplorer::D1(D1Explorer::new(
            "/nonexistent/wrangler-for-tests",
            "shop1",
            None,
        ));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");

        let keys = runtime
            .block_on(fetch_foreign_keys(&explorer, "shop1", "shops"))
            .expect("absent FK metadata is not an error");

        assert!(keys.is_empty());
    }

    #[test]
    #[ignore = "requires MYSQL_TEST_HOST and MYSQL_TEST_DATABASE"]
    fn mysql_foreign_key_catalog_is_read_from_the_live_explorer() {
        let host = std::env::var("MYSQL_TEST_HOST").expect("host must be set");
        let port = std::env::var("MYSQL_TEST_PORT")
            .expect("port must be set")
            .parse()
            .expect("port parses");
        let username = std::env::var("MYSQL_TEST_USERNAME").expect("username must be set");
        let password = std::env::var("MYSQL_TEST_PASSWORD").expect("password must be set");
        let database = std::env::var("MYSQL_TEST_DATABASE").expect("database must be set");

        let directory = tempfile::tempdir().expect("temporary state directory");
        let engine = ExplorerEngine::open(
            directory
                .path()
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("engine state should open");
        let profile = engine
            .save_profile(ConnectionProfileInput {
                id: "fk-live".to_owned(),
                name: "IT foreign keys".to_owned(),
                host,
                port,
                username,
                password,
                replace_saved_password: true,
                access_mode: ProfileAccessMode::ReadOnly,
                tls_mode: ProfileTlsMode::Disabled,
                default_database: Some(database.clone()),
                folder: None,
                engine: ProfileEngine::MySql,
                d1_account_id: None,
            })
            .expect("live MySQL profile saves");
        let (explorer, _, _) = engine
            .explorer_for_profile(&profile.id)
            .expect("live MySQL explorer opens");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .expect("test runtime");

        let keys = runtime
            .block_on(fetch_foreign_keys(&explorer, &database, "no_pk"))
            .expect("live FK catalog read succeeds");

        assert!(
            keys.is_empty(),
            "the fixture table has no declared foreign keys"
        );
    }
}
