use super::*;
use uuid::Uuid;

#[test]
fn reference_unknown_type_is_uuid_in_generated_config() {
    let custom_uuid = Uuid::parse_str("123e4567-e89b-12d3-a456-426614174000").unwrap();
    let unknown = RepartPartitionEntry {
        id: "custom".to_owned(),
        partition_type: DiscoverablePartitionType::Unknown(custom_uuid),
        label: None,
        uuid: None,
        size_min_bytes: None,
        size_max_bytes: None,
    };
    let esp = RepartPartitionEntry {
        id: "esp".to_owned(),
        partition_type: DiscoverablePartitionType::Esp,
        label: None,
        uuid: None,
        size_min_bytes: None,
        size_max_bytes: None,
    };
    let generic = RepartPartitionEntry {
        id: "generic".to_owned(),
        partition_type: DiscoverablePartitionType::LinuxGeneric,
        label: None,
        uuid: None,
        size_min_bytes: None,
        size_max_bytes: None,
    };

    let repart_root = tempfile::tempdir().unwrap();
    SystemdRepartInvoker::new("/dev/null", RepartEmptyMode::Force)
        .with_partition_entries(vec![unknown, esp, generic])
        .generate_config(repart_root.path())
        .unwrap();

    let mut unknown_config = Ini::new_cs();
    unknown_config
        .load(repart_root.path().join("000.conf"))
        .unwrap();
    assert_eq!(
        unknown_config.get("Partition", "Type").as_deref(),
        Some("123e4567-e89b-12d3-a456-426614174000")
    );

    let mut esp_config = Ini::new_cs();
    esp_config
        .load(repart_root.path().join("001.conf"))
        .unwrap();
    assert_eq!(
        esp_config.get("Partition", "Type").as_deref(),
        Some("esp")
    );

    let mut generic_config = Ini::new_cs();
    generic_config
        .load(repart_root.path().join("002.conf"))
        .unwrap();
    assert_eq!(
        generic_config.get("Partition", "Type").as_deref(),
        Some("linux-generic")
    );
}

#[test]
fn reference_write_error_names_unknown_uuid_and_known_name() {
    for (partition_type, expected) in [
        (
            DiscoverablePartitionType::Unknown(
                Uuid::parse_str("123e4567-e89b-12d3-a456-426614174000").unwrap(),
            ),
            "123e4567-e89b-12d3-a456-426614174000",
        ),
        (DiscoverablePartitionType::Esp, "esp"),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("000.conf")).unwrap();
        let invoker = SystemdRepartInvoker::new("/dev/null", RepartEmptyMode::Force)
            .with_partition_entries(vec![RepartPartitionEntry {
                id: "test".to_owned(),
                partition_type,
                label: None,
                uuid: None,
                size_min_bytes: None,
                size_max_bytes: None,
            }]);

        let error = invoker.generate_config(root.path()).unwrap_err();
        let chain = format!("{error:#}");
        assert!(
            chain.contains(expected),
            "error chain did not contain {expected:?}: {chain}"
        );
    }
}
