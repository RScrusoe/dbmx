//! Core types and rules that are independent of storage, databases, and UI.

/// Stable identifier for this workspace component.
pub const COMPONENT_NAME: &str = "domain";

/// The application's allowed level of database access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessMode {
    ReadOnly,
    ReadWrite,
}

/// Transport security requested for a database connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TlsMode {
    Disabled,
    Preferred,
    Required,
}

/// Direction for the one user-selected table sort.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

/// The deliberately small set of filters supported by bounded table browsing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilterOperator {
    Contains,
    Equal,
    IsNull,
    IsNotNull,
}

/// A sort whose column is validated against the table metadata before use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableSort {
    pub column: String,
    pub direction: SortDirection,
}

/// A filter whose value is always bound as a query parameter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableFilter {
    pub column: String,
    pub operator: FilterOperator,
    pub value: Option<String>,
}

/// One bounded offset-page request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableBrowseRequest {
    pub offset: u64,
    pub page_size: u32,
    pub sort: Option<TableSort>,
    pub filter: Option<TableFilter>,
}

/// Non-secret configuration for a `MySQL` connection.
///
/// Passwords deliberately have no `Debug` implementation so logging the
/// configuration cannot reveal credentials accidentally.
#[derive(Clone, Eq, PartialEq)]
pub struct ConnectionConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub access_mode: AccessMode,
    pub tls_mode: TlsMode,
}

impl core::fmt::Debug for ConnectionConfig {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ConnectionConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("access_mode", &self.access_mode)
            .field("tls_mode", &self.tls_mode)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::COMPONENT_NAME;

    #[test]
    fn component_name_is_stable() {
        assert_eq!(COMPONENT_NAME, "domain");
    }
}
