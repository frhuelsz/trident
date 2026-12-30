use super::*;
use strum::IntoEnumIterator;

#[test]
fn reference_name_and_to_name_or_uuid_cover_every_variant() {
    let expected_names = [
        (DiscoverablePartitionType::Esp, "esp"),
        (DiscoverablePartitionType::Xbootldr, "xbootldr"),
        (DiscoverablePartitionType::Swap, "swap"),
        (DiscoverablePartitionType::Home, "home"),
        (DiscoverablePartitionType::Srv, "srv"),
        (DiscoverablePartitionType::Var, "var"),
        (DiscoverablePartitionType::Tmp, "tmp"),
        (DiscoverablePartitionType::LinuxGeneric, "linux-generic"),
        (DiscoverablePartitionType::Root, "root"),
        (DiscoverablePartitionType::RootVerity, "root-verity"),
        (DiscoverablePartitionType::RootVeritySig, "root-verity-sig"),
        (DiscoverablePartitionType::Usr, "usr"),
        (DiscoverablePartitionType::UsrVerity, "usr-verity"),
        (DiscoverablePartitionType::UsrVeritySig, "usr-verity-sig"),
        (DiscoverablePartitionType::RootAmd64, "root-x86-64"),
        (
            DiscoverablePartitionType::RootAmd64Verity,
            "root-x86-64-verity",
        ),
        (
            DiscoverablePartitionType::RootAmd64VeritySig,
            "root-x86-64-verity-sig",
        ),
        (DiscoverablePartitionType::UsrAmd64, "usr-x86-64"),
        (
            DiscoverablePartitionType::UsrAmd64Verity,
            "usr-x86-64-verity",
        ),
        (
            DiscoverablePartitionType::UsrAmd64VeritySig,
            "usr-x86-64-verity-sig",
        ),
        (DiscoverablePartitionType::RootArm64, "root-arm64"),
        (
            DiscoverablePartitionType::RootArm64Verity,
            "root-arm64-verity",
        ),
        (
            DiscoverablePartitionType::RootArm64VeritySig,
            "root-arm64-verity-sig",
        ),
        (DiscoverablePartitionType::UsrArm64, "usr-arm64"),
        (
            DiscoverablePartitionType::UsrArm64Verity,
            "usr-arm64-verity",
        ),
        (
            DiscoverablePartitionType::UsrArm64VeritySig,
            "usr-arm64-verity-sig",
        ),
    ];

    let known_count = DiscoverablePartitionType::iter()
        .filter(|partition_type| !partition_type.is_unknown())
        .count();
    assert_eq!(known_count, expected_names.len());

    for (partition_type, expected) in expected_names {
        assert_eq!(partition_type.name(), expected);
        assert_eq!(partition_type.to_name_or_uuid(), expected);
    }

    let custom_uuid = Uuid::parse_str("123e4567-e89b-12d3-a456-426614174000").unwrap();
    let custom = DiscoverablePartitionType::Unknown(custom_uuid);
    assert_eq!(custom.name(), "unknown");
    assert_eq!(
        custom.to_name_or_uuid(),
        "123e4567-e89b-12d3-a456-426614174000"
    );

    let nil = DiscoverablePartitionType::Unknown(Uuid::nil());
    assert_eq!(nil.name(), "unknown");
    assert_eq!(
        nil.to_name_or_uuid(),
        "00000000-0000-0000-0000-000000000000"
    );
}
