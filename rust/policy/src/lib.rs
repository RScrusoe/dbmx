//! Capability and access-policy boundaries.

/// Stable identifier for this workspace component.
pub const COMPONENT_NAME: &str = "policy";

/// Returns the component this rule layer builds upon.
#[must_use]
pub const fn domain_component() -> &'static str {
    my_dbms_domain::COMPONENT_NAME
}

#[cfg(test)]
mod tests {
    use super::{domain_component, COMPONENT_NAME};

    #[test]
    fn component_name_is_stable() {
        assert_eq!(COMPONENT_NAME, "policy");
    }

    #[test]
    fn domain_component_matches_domain_crate() {
        assert_eq!(domain_component(), "domain");
    }
}
