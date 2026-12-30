use std::cell::Cell;

use k8s_openapi::api::core::v1::Node;
use sysdefs::osuuid::OsUuid;

use super::{verify_node_identity, verify_node_identity_if_enabled, K8sClientError};

fn node_with_system_uuid(system_uuid: Option<&str>) -> Node {
    let value = match system_uuid {
        Some(system_uuid) => serde_json::json!({
            "status": {
                "nodeInfo": {
                    "systemUUID": system_uuid
                }
            }
        }),
        None => serde_json::json!({
            "status": {
                "nodeInfo": {}
            }
        }),
    };

    serde_json::from_value(value).expect("should deserialize a Kubernetes Node")
}

#[test]
fn verify_node_identity_local_uuid_error_skips() {
    verify_node_identity(
        &node_with_system_uuid(Some("different")),
        "node-a",
        Err(anyhow::anyhow!("DMI data unavailable")),
    )
    .unwrap();
}

#[test]
fn verify_node_identity_empty_local_uuid_skips() {
    for local_uuid in ["", " \t "] {
        verify_node_identity(
            &node_with_system_uuid(Some("different")),
            "node-a",
            Ok(OsUuid::from(local_uuid)),
        )
        .unwrap();
    }
}

#[test]
fn verify_node_identity_missing_status_skips() {
    let node: Node = serde_json::from_value(serde_json::json!({}))
        .expect("should deserialize Node without status");

    verify_node_identity(&node, "node-a", Ok(OsUuid::from("local"))).unwrap();
}

#[test]
fn verify_node_identity_missing_node_info_skips() {
    let node: Node = serde_json::from_value(serde_json::json!({"status": {}}))
        .expect("should deserialize Node without nodeInfo");

    verify_node_identity(&node, "node-a", Ok(OsUuid::from("local"))).unwrap();
}

#[test]
fn verify_node_identity_empty_system_uuid_skips() {
    verify_node_identity(
        &node_with_system_uuid(Some("")),
        "node-a",
        Ok(OsUuid::from("local")),
    )
    .unwrap();
}

#[test]
fn verify_node_identity_ascii_case_insensitive_match() {
    verify_node_identity(
        &node_with_system_uuid(Some("1234-ABCD")),
        "node-a",
        Ok(OsUuid::from("1234-abcd")),
    )
    .unwrap();
}

#[test]
fn verify_node_identity_surrounding_whitespace_mismatch() {
    assert!(matches!(
        verify_node_identity(
            &node_with_system_uuid(Some(" 1234-abcd")),
            "node-a",
            Ok(OsUuid::from("1234-abcd")),
        ),
        Err(K8sClientError::NodeGone)
    ));
    assert!(matches!(
        verify_node_identity(
            &node_with_system_uuid(Some("1234-abcd")),
            "node-a",
            Ok(OsUuid::from(" 1234-abcd")),
        ),
        Err(K8sClientError::NodeGone)
    ));
}

#[test]
fn verify_node_identity_whitespace_only_system_uuid_mismatch() {
    assert!(matches!(
        verify_node_identity(
            &node_with_system_uuid(Some(" \t")),
            "node-a",
            Ok(OsUuid::from("1234-abcd")),
        ),
        Err(K8sClientError::NodeGone)
    ));
}

#[test]
fn verify_node_identity_mismatch_is_node_gone() {
    assert!(matches!(
        verify_node_identity(
            &node_with_system_uuid(Some("other-hardware")),
            "node-a",
            Ok(OsUuid::from("local-hardware")),
        ),
        Err(K8sClientError::NodeGone)
    ));
}

#[test]
fn verify_node_identity_if_disabled_does_not_read_uuid() {
    let reads = Cell::new(0);
    let result = verify_node_identity_if_enabled(
        false,
        &node_with_system_uuid(Some("different")),
        "node-a",
        || {
            reads.set(reads.get() + 1);
            Ok(OsUuid::from("local"))
        },
    );

    result.unwrap();
    assert_eq!(reads.get(), 0);
}

#[test]
fn verify_node_identity_if_enabled_reads_once_and_returns_node_gone() {
    let reads = Cell::new(0);
    let result = verify_node_identity_if_enabled(
        true,
        &node_with_system_uuid(Some("different")),
        "node-a",
        || {
            reads.set(reads.get() + 1);
            Ok(OsUuid::from("local"))
        },
    );

    assert!(matches!(result, Err(K8sClientError::NodeGone)));
    assert_eq!(reads.get(), 1);
}

#[test]
fn verify_node_identity_repeated_watch_delivery_calls_read_each_time() {
    let reads = Cell::new(0);
    for (system_uuid, local_uuid, matches_local) in [
        ("local-1", "local-1", true),
        ("different", "local-2", false),
        ("local-3", "local-3", true),
    ] {
        let result = verify_node_identity_if_enabled(
            true,
            &node_with_system_uuid(Some(system_uuid)),
            "node-a",
            || {
                reads.set(reads.get() + 1);
                Ok(OsUuid::from(local_uuid))
            },
        );

        if matches_local {
            result.unwrap();
        } else {
            assert!(matches!(result, Err(K8sClientError::NodeGone)));
        }
    }

    assert_eq!(reads.get(), 3);
}
