use my_dbms_ffi::{engine_health, EngineHealthError, EngineStatus};

#[test]
fn exported_health_call_reports_the_crate_version() -> Result<(), EngineHealthError> {
    let health = engine_health()?;

    assert_eq!(health.status, EngineStatus::Ready);
    assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
    assert!(!health.version.is_empty());

    Ok(())
}
