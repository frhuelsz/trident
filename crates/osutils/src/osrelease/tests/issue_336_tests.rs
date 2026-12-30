use super::super::OsRelease;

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
        Some(value) if !value.is_empty() => {
            assert!(segment.contains(value));
        }
        Some("") => {
            assert!(!segment.contains("(blank)"));
        }
        None => assert!(segment.contains("(blank)")),
        Some(_) => unreachable!(),
    }
}

/// Tests exact matches and confirms unrelated release metadata is ignored.
#[test]
fn test_ensure_matching_distro_accepts_equal_fields() {
    let matching = [
        (
            release(Some("azurelinux"), Some("azurecontainerlinux")),
            release(Some("azurelinux"), Some("azurecontainerlinux")),
        ),
        (
            release(Some("azurelinux"), None),
            release(Some("azurelinux"), None),
        ),
        (release(None, None), release(None, None)),
    ];

    for (host, cosi) in matching {
        OsRelease::ensure_matching_distro(&host, &cosi).unwrap();
    }

    let host = OsRelease {
        name: Some("Azure Linux 2".into()),
        version_id: Some("2.0".into()),
        ..release(Some("azurelinux"), Some("azurecontainerlinux"))
    };
    let cosi = OsRelease {
        name: Some("Azure Linux 3".into()),
        version_id: Some("3.0".into()),
        ..release(Some("azurelinux"), Some("azurecontainerlinux"))
    };
    OsRelease::ensure_matching_distro(&host, &cosi).unwrap();
}

/// Tests ID mismatch diagnostics, exact comparison, and ID-first precedence.
#[test]
fn test_ensure_matching_distro_reports_id_mismatch() {
    let cases = [
        (
            release(Some("azurelinux"), Some("same")),
            release(Some("notmatching"), Some("different")),
            Some("azurelinux"),
            Some("notmatching"),
        ),
        (
            release(Some("azurelinux"), Some("host-variant")),
            release(None, Some("cosi-variant")),
            Some("azurelinux"),
            None,
        ),
        (
            release(None, Some("host-variant")),
            release(Some("azurelinux"), Some("cosi-variant")),
            None,
            Some("azurelinux"),
        ),
        (
            release(Some("AzureLinux"), None),
            release(Some("azurelinux"), None),
            Some("AzureLinux"),
            Some("azurelinux"),
        ),
        (
            release(Some(""), Some("same")),
            release(None, Some("same")),
            Some(""),
            None,
        ),
        (
            release(None, Some("same")),
            release(Some(""), Some("same")),
            None,
            Some(""),
        ),
    ];

    for (host, cosi, host_id, cosi_id) in cases {
        let error = OsRelease::ensure_matching_distro(&host, &cosi).unwrap_err();
        assert_mismatch_diagnostic(&error.to_string(), "ID", host_id, cosi_id);
        if host.id != cosi.id {
            assert!(
                !error.to_string().contains("VARIANT_ID"),
                "ID mismatch must take precedence over a variant mismatch"
            );
        }
    }
}

/// Tests variant mismatch diagnostics, including missing and differently cased values.
#[test]
fn test_ensure_matching_distro_reports_variant_id_mismatch() {
    let cases = [
        (
            release(Some("azurelinux"), Some("azurecontainerlinux")),
            release(Some("azurelinux"), Some("notmatching")),
            Some("azurecontainerlinux"),
            Some("notmatching"),
        ),
        (
            release(Some("azurelinux"), Some("azurecontainerlinux")),
            release(Some("azurelinux"), None),
            Some("azurecontainerlinux"),
            None,
        ),
        (
            release(Some("azurelinux"), None),
            release(Some("azurelinux"), Some("azurecontainerlinux")),
            None,
            Some("azurecontainerlinux"),
        ),
        (
            release(Some("azurelinux"), Some("AzureContainerLinux")),
            release(Some("azurelinux"), Some("azurecontainerlinux")),
            Some("AzureContainerLinux"),
            Some("azurecontainerlinux"),
        ),
        (
            release(Some("azurelinux"), Some("")),
            release(Some("azurelinux"), None),
            Some(""),
            None,
        ),
        (
            release(Some("azurelinux"), None),
            release(Some("azurelinux"), Some("")),
            None,
            Some(""),
        ),
    ];

    for (host, cosi, host_variant, cosi_variant) in cases {
        let error = OsRelease::ensure_matching_distro(&host, &cosi).unwrap_err();
        assert_mismatch_diagnostic(&error.to_string(), "VARIANT_ID", host_variant, cosi_variant);
    }
}
