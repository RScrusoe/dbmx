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
}
