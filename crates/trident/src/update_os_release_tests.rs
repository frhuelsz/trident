use osutils::osrelease::OsRelease;
use trident_api::{
    config::{HostConfiguration, ImageSha384, Operation, Operations, OsImage as ConfigOsImage},
    error::{ErrorKind, InvalidInputError, TridentError},
};
use url::Url;

/// Builds an os-release value containing only the compared fields.
fn release(id: Option<&str>, variant_id: Option<&str>) -> OsRelease {
    OsRelease {
        id: id.map(str::to_owned),
        variant_id: variant_id.map(str::to_owned),
        ..OsRelease::default()
    }
}

/// Checks mismatch diagnostics without requiring exact punctuation or quoting.
fn assert_mismatch_diagnostic(
    diagnostic: &str,
    field: &str,
    host_value: Option<&str>,
    cosi_value: Option<&str>,
) {
    let labels = diagnostic.to_ascii_lowercase();
    assert!(labels.contains(&field.to_ascii_lowercase()));

    let host_label = labels.find("host").expect("diagnostic names host");
    let cosi_label = labels.find("cosi").expect("diagnostic names COSI");
    assert!(
        host_label < cosi_label,
        "host value must precede COSI value"
    );

    let host_segment = &diagnostic[host_label..cosi_label];
    let cosi_segment = &diagnostic[cosi_label..];
    assert_value_is_reported(host_segment, host_value);
    assert_value_is_reported(cosi_segment, cosi_value);
}

/// Checks that a value is distinguished from a missing value in the diagnostic.
fn assert_value_is_reported(segment: &str, value: Option<&str>) {
    match value {
        Some(value) => assert!(segment.contains(value)),
        None => assert!(segment.contains("(blank)")),
    }
}

/// Extracts the source cause separately from the structured Trident error message and context.
fn source_diagnostic(error: &TridentError) -> String {
    serde_yaml::to_value(error)
        .unwrap()
        .get("cause")
        .and_then(serde_yaml::Value::as_str)
        .expect("structured error includes its source cause")
        .to_owned()
}

/// Tests that equal host and COSI distro fields pass the update policy.
#[test]
fn test_update_os_release_match_is_accepted() {
    let matching = release(Some("azurelinux"), Some("azurecontainerlinux"));
    assert!(crate::ensure_update_os_release_matches(Ok(matching.clone()), &matching).is_ok());
}

/// Tests mismatch conversion to the structured invalid-input error with context and source.
#[test]
fn test_update_os_release_mismatch_is_invalid_input() {
    let host = release(Some("azurelinux"), Some("azurecontainerlinux"));
    let cosi = release(Some("azurelinux"), Some("plain-azurelinux"));

    let error = crate::ensure_update_os_release_matches(Ok(host), &cosi).unwrap_err();

    assert_eq!(
        error.kind(),
        &ErrorKind::InvalidInput(InvalidInputError::MismatchedOsRelease)
    );
    assert_eq!(
        InvalidInputError::MismatchedOsRelease.to_string(),
        "Host OS release does not match COSI OS release"
    );
    let diagnostic = format!("{error:?}");
    assert!(diagnostic.contains("Cannot run A/B Update due to OS release mismatch"));
    assert_mismatch_diagnostic(
        &source_diagnostic(&error),
        "VARIANT_ID",
        Some("azurecontainerlinux"),
        Some("plain-azurelinux"),
    );
}

/// Tests that an unreadable host release defaults to empty and mismatches a populated COSI ID.
#[test]
fn test_update_os_release_read_failure_uses_empty_release() {
    let cosi = release(Some("azurelinux"), None);
    let error = crate::ensure_update_os_release_matches(
        Err(anyhow::anyhow!("host os-release unavailable")),
        &cosi,
    )
    .unwrap_err();

    assert_eq!(
        error.kind(),
        &ErrorKind::InvalidInput(InvalidInputError::MismatchedOsRelease)
    );
    assert_mismatch_diagnostic(&source_diagnostic(&error), "ID", None, Some("azurelinux"));
}

/// Tests that an unreadable host release matches a COSI with absent compared fields.
#[test]
fn test_update_os_release_read_failure_matches_empty_cosi() {
    let error = crate::ensure_update_os_release_matches(
        Err(anyhow::anyhow!("host os-release unavailable")),
        &OsRelease::default(),
    );
    assert!(error.is_ok());
}

/// Tests that a real update invocation rejects a mismatching loaded COSI without servicing.
#[test]
fn test_update_rejects_mismatched_cosi_without_staging() {
    let host_id = OsRelease::read().ok().and_then(|release| release.id);
    let cosi_id = format!(
        "{}-issue-336-mismatch",
        host_id.as_deref().unwrap_or("unknown")
    );
    let cosi = crate::osimage::create_test_cosi_file(&format!("ID={cosi_id}\n"));
    let image_url = Url::from_file_path(cosi.path()).unwrap();

    let mut host_config: HostConfiguration = serde_yaml::from_str(include_str!(
        "../../../tests/e2e_tests/trident_configurations/simple/trident-config.yaml"
    ))
    .unwrap();
    host_config.image = Some(ConfigOsImage {
        url: image_url,
        sha384: ImageSha384::Ignored,
    });
    host_config.validate().unwrap();

    let directory = tempfile::tempdir().unwrap();
    let datastore_path = directory.path().join("datastore.sqlite");
    let mut datastore = crate::DataStore::open_or_create(&datastore_path).unwrap();
    datastore.persist(&datastore_path).unwrap();
    assert_ne!(host_config, datastore.host_status().spec);
    let servicing_state_before = datastore.host_status().servicing_state;

    let mut trident = crate::Trident {
        host_config: Some(host_config),
        orchestrator: None,
    };
    let error = trident
        .update(&mut datastore, Operations::from(Operation::Finalize))
        .unwrap_err();

    assert_eq!(
        error.kind(),
        &ErrorKind::InvalidInput(InvalidInputError::MismatchedOsRelease)
    );
    assert_eq!(
        datastore.host_status().servicing_state,
        servicing_state_before
    );
}
