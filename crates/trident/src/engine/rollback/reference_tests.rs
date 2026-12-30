use super::*;

use maplit::btreemap;

use osutils::osrelease::OsRelease;
use trident_api::{
    config::{
        AbUpdate, AbVolumePair, Disk, FileSystem, FileSystemSource, MountOptions, MountPoint,
        Partition, PartitionType, VerityDevice,
    },
    error::ErrorKind,
    status::AbVolumeSelection,
};

const ROOT: &str = "/dev/trident-reference-shared-root";
const A: &str = "/dev/trident-reference-usr-a";
const B: &str = "/dev/trident-reference-usr-b";
const HASH_A: &str = "/dev/trident-reference-hash-a";
const HASH_B: &str = "/dev/trident-reference-hash-b";

/// Builds an ACL-style layout independently of the selected host distro.
fn context(acl: bool, usr_verity: bool) -> EngineContext {
    let partition = |id: &str| Partition {
        id: id.into(),
        size: 4096.into(),
        partition_type: PartitionType::LinuxGeneric,
        uuid: None,
        label: None,
    };
    let mut ctx = EngineContext {
        servicing_type: ServicingType::CleanInstall,
        host_os_release: OsRelease {
            id: Some("azurelinux".into()),
            version_id: Some("3.0".into()),
            variant_id: acl.then(|| "azurecontainerlinux".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    ctx.spec.storage.disks.push(Disk {
        id: "disk".into(),
        device: "/dev/trident-reference-disk".into(),
        partitions: ["shared-root", "usr-a", "usr-b", "hash-a", "hash-b"]
            .into_iter()
            .map(partition)
            .collect(),
        ..Default::default()
    });
    ctx.partition_paths = btreemap! {
        "shared-root".into() => ROOT.into(),
        "usr-a".into() => A.into(),
        "usr-b".into() => B.into(),
        "hash-a".into() => HASH_A.into(),
        "hash-b".into() => HASH_B.into(),
    };
    ctx.spec.storage.ab_update = Some(AbUpdate {
        volume_pairs: vec![
            AbVolumePair {
                id: "usr-data".into(),
                volume_a_id: "usr-a".into(),
                volume_b_id: "usr-b".into(),
            },
            AbVolumePair {
                id: "usr-hash".into(),
                volume_a_id: "hash-a".into(),
                volume_b_id: "hash-b".into(),
            },
        ],
    });
    if usr_verity {
        ctx.spec.storage.verity.push(VerityDevice {
            id: "usr-verity".into(),
            name: "usr-verity".into(),
            data_device_id: "usr-data".into(),
            hash_device_id: "usr-hash".into(),
            ..Default::default()
        });
    }
    let filesystem = |mount: &str, device: &str| FileSystem {
        device_id: Some(device.into()),
        mount_point: Some(MountPoint {
            path: mount.into(),
            options: MountOptions::empty(),
        }),
        source: FileSystemSource::Image,
        is_esp: false,
    };
    ctx.spec.storage.filesystems = vec![
        filesystem("/", "shared-root"),
        filesystem("/usr", if usr_verity { "usr-verity" } else { "usr-data" }),
    ];
    ctx.storage_graph = ctx.spec.storage.build_graph().unwrap();
    ctx
}

/// Checks both update types and both active slots against the selected /usr data device.
fn check_acl_slots(verity: bool) {
    let mut non_acl = context(false, verity);
    non_acl.servicing_type = ServicingType::AbUpdate;
    non_acl.ab_active_volume = Some(AbVolumeSelection::VolumeA);
    assert_eq!(
        get_expected_device_path(&non_acl).unwrap(),
        PathBuf::from(ROOT)
    );
    let mut ctx = context(true, verity);
    for (servicing, active, expected, other) in [
        (ServicingType::CleanInstall, None, A, B),
        (
            ServicingType::AbUpdate,
            Some(AbVolumeSelection::VolumeA),
            B,
            A,
        ),
        (
            ServicingType::AbUpdate,
            Some(AbVolumeSelection::VolumeB),
            A,
            B,
        ),
        (
            ServicingType::ManualRollbackAb,
            Some(AbVolumeSelection::VolumeA),
            B,
            A,
        ),
        (
            ServicingType::ManualRollbackAb,
            Some(AbVolumeSelection::VolumeB),
            A,
            B,
        ),
    ] {
        ctx.servicing_type = servicing;
        ctx.ab_active_volume = active;
        let actual = get_expected_device_path(&ctx).unwrap();
        assert_eq!(actual, PathBuf::from(expected), "{servicing:?}, {active:?}");
        assert!(compare_device_paths(PathBuf::from(expected), actual.clone()).unwrap());
        assert!(!compare_device_paths(PathBuf::from(other), actual).unwrap());
    }
}

#[test]
fn acl_usr_ab_slots() {
    check_acl_slots(false);
}

#[test]
fn acl_verity_usr_ab_slots() {
    check_acl_slots(true);
}

#[test]
fn acl_usr_without_ab_pair() {
    let mut ctx = context(true, false);
    ctx.spec.storage.filesystems[1].device_id = Some("usr-a".into());
    ctx.spec.storage.ab_update = None;
    ctx.storage_graph = ctx.spec.storage.build_graph().unwrap();
    ctx.servicing_type = ServicingType::AbUpdate;
    ctx.ab_active_volume = Some(AbVolumeSelection::VolumeA);
    assert_eq!(get_expected_device_path(&ctx).unwrap(), PathBuf::from(A));
}

#[test]
fn acl_missing_usr_reports_root_device_error() {
    let mut ctx = context(true, false);
    ctx.spec.storage.filesystems.pop();
    ctx.storage_graph = ctx.spec.storage.build_graph().unwrap();
    assert_eq!(
        get_expected_device_path(&ctx).unwrap_err().kind(),
        &ErrorKind::Servicing(ServicingError::GetRootBlockDeviceId)
    );
}

#[test]
fn boot_filesystem_follows_host_distro_and_selected_verity() {
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for acl in [false, true] {
        for root_verity in [false, true] {
            for usr_verity in [false, true] {
                let mut ctx = context(acl, usr_verity);
                if root_verity {
                    ctx.spec.storage.disks[0].partitions.push(Partition {
                        id: "root-hash".into(),
                        size: 4096.into(),
                        partition_type: PartitionType::RootVerity,
                        uuid: None,
                        label: None,
                    });
                    ctx.spec.storage.verity.push(VerityDevice {
                        id: "root-verity".into(),
                        name: "root-verity".into(),
                        data_device_id: "shared-root".into(),
                        hash_device_id: "root-hash".into(),
                        ..Default::default()
                    });
                    ctx.spec.storage.filesystems[0].device_id = Some("root-verity".into());
                    ctx.storage_graph = ctx.spec.storage.build_graph().unwrap();
                }

                let (expected_id, expected_verity) = match (acl, root_verity, usr_verity) {
                    (true, _, true) => ("usr-verity", true),
                    (true, _, false) => ("usr-data", false),
                    (false, true, _) => ("root-verity", true),
                    (false, false, _) => ("shared-root", false),
                };
                actual.push((acl, root_verity, usr_verity, boot_filesystem(&ctx)));
                expected.push((
                    acl,
                    root_verity,
                    usr_verity,
                    (
                        Some(expected_id.to_owned()),
                        expected_verity,
                        if acl { "/usr" } else { "/" },
                    ),
                ));
            }
        }
    }

    let mut missing_usr = context(true, false);
    missing_usr.spec.storage.filesystems.pop();
    missing_usr.storage_graph = missing_usr.spec.storage.build_graph().unwrap();
    actual.push((true, false, false, boot_filesystem(&missing_usr)));
    expected.push((true, false, false, (None, false, "/usr")));
    assert_eq!(actual, expected);
}

#[test]
fn current_device_uses_host_distro_for_verity_usr() {
    let acl = context(true, true);
    let err = get_current_device_path(&acl).unwrap_err();
    assert_eq!(
        err.kind(),
        &ErrorKind::Servicing(ServicingError::GetRootVerityDataDevPath)
    );

    let non_acl = context(false, true);
    let expected = block_devices::get_root_device_path();
    let actual = get_current_device_path(&non_acl);
    match (expected, actual) {
        (Ok(expected), Ok(actual)) => {
            assert_eq!(actual, expected.canonicalize().unwrap_or(expected));
        }
        (Err(expected), Err(actual)) => assert_eq!(actual.kind(), expected.kind()),
        (expected, actual) => panic!("root probe {expected:?}, current device {actual:?}"),
    }
}
