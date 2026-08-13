//! Capability and access-policy boundaries.

/// Stable identifier for this workspace component.
pub const COMPONENT_NAME: &str = "policy";

/// Returns the component this rule layer builds upon.
#[must_use]
pub const fn domain_component() -> &'static str {
    my_dbms_domain::COMPONENT_NAME
}
