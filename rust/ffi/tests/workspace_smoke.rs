#[test]
fn boundary_links_every_engine_component() {
    assert_eq!(
        my_dbms_ffi::linked_components(),
        ["domain", "connectors", "persistence", "policy"]
    );

    assert_eq!(my_dbms_connectors::domain_component(), "domain");
    assert_eq!(my_dbms_persistence::domain_component(), "domain");
    assert_eq!(my_dbms_policy::domain_component(), "domain");
}
