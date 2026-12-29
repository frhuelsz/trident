use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};

use anyhow::{anyhow, Context, Error};
use log::{trace, warn};
use uuid::Uuid;

use osutils::{
    lsblk::{self, BlockDevice},
    osrelease::OsRelease,
    sfdisk::SfDisk,
};

use trident_api::{
    config::{
        AbUpdate, AbVolumePair, Disk, FileSystem, FileSystemSource, HostConfiguration,
        MountOptions, MountPoint, Partition, PartitionSize, PartitionTableType, PartitionType,
        Storage, VerityDevice,
    },
    status::{AbVolumeSelection, HostStatus, ServicingState},
    BlockDeviceId,
};

/// Returns whether the host is running the CIH image.
pub fn is_cih() -> Result<bool, Error> {
    let os_release = OsRelease::read().context("Failed to read OS release information")?;

    Ok(os_release.variant_id == Some("azurecontainerlinux".to_string()))
}

/// Gathers information about the host's disk and partitions, framed by
/// the expectations of the CIH image layout, and returns a HostStatus
/// representing the current state of the host. This will be used to
/// initialize the Trident datastore if it has not been created yet.
pub fn initial_host_status() -> Result<HostStatus, Error> {
    let blk_devices = lsblk::list().context("Failed to run lsblk")?;
    let root_blk_device = blk_devices
        .into_iter()
        .find(|d| {
            d.children
                .iter()
                .filter_map(|p| p.mountpoint.as_ref())
                .any(|m| m == Path::new("/"))
        })
        .context("Failed to find root disk with lsblk")?;

    let disk_information = SfDisk::get_info(root_blk_device.device_path()).context(format!(
        "Failed to get information for disk '{}'",
        root_blk_device.device_path().display()
    ))?;

    inner_initial_host_status(&disk_information, &root_blk_device)
}

/// Internal function that does much of the work of creating the
/// initial CIH HostStatus, separated from the code that gets the
/// Host's current disk information. This allows for easier testing
/// of the HostStatus creation logic.
fn inner_initial_host_status(
    disk_information: &SfDisk,
    root_blk_device: &BlockDevice,
) -> Result<HostStatus, Error> {
    let disk_name = "disk-0".to_string();
    // Construct the HostStatus disk UUID struct
    let mut disk_uuids: HashMap<BlockDeviceId, Uuid> = HashMap::new();
    disk_uuids.insert(
        disk_name.clone(),
        root_blk_device
            .clone()
            .ptuuid
            .context("Root disk is missing ptuuid")?
            .as_uuid()
            .context("Root disk has invalid ptuuid")?,
    );

    let mut expected_partition_info: Vec<(&str, PartitionType, Option<Partition>)> = vec![
        ("efi-system", PartitionType::Esp, None),
        // Note: this seems to be user-a currently
        ("usr-a", PartitionType::Usr, None),
        // Note: this doesn't seem to be present in images today
        ("hash-a", PartitionType::UsrVerity, None),
        // Note: this seems to be user-b currently
        ("usr-b", PartitionType::Usr, None),
        // Note: this doesn't seem to be present in images today
        ("hash-b", PartitionType::UsrVerity, None),
        // Note: this doesn't seem to be present in images today
        ("oem", PartitionType::LinuxGeneric, None),
        ("root", PartitionType::Root, None),
    ];
    let mut optional_signature_partition_info: Vec<(&str, PartitionType, Option<Partition>)> = vec![
        ("hash-sig-a", PartitionType::UsrVeritySig, None),
        ("hash-sig-b", PartitionType::UsrVeritySig, None),
    ];

    // Iterate through the current Host's partitions and create
    // Partition structs for the expected partitions. Also, check
    // to ensure that no label is used more than once.
    for p in disk_information.partitions.iter() {
        // Ensure that partition has both a name and UUID, as both are expected to
        // exist and are needed to create the HostStatus.
        let _partition_uuid = p.id.as_uuid().context("Partition is missing UUID")?;
        let label = p
            .name
            .clone()
            .context("Partition is missing name")?
            .to_lowercase();
        // Find corresponding partition entry in expected_partition_info based on label.
        //   * ignore case for comparison: expected labels are all lowercase, actual label has
        //     been lowercased above.
        let expected_partition = if let Some(partition) = expected_partition_info
            .iter_mut()
            .find(|(expected_label, _, _)| *expected_label == label)
        {
            partition
        } else if let Some(partition) = optional_signature_partition_info
            .iter_mut()
            .find(|(expected_label, _, _)| *expected_label == label)
        {
            partition
        } else {
            return Err(anyhow!(
                "Unexpected partition label '{}' found on root disk",
                label
            ));
        };
        // Ensure there are not any duplicate partition labels.
        if expected_partition.2.is_some() {
            return Err(anyhow!(
                "Multiple identical partition labels found on root disk: '{}'",
                label
            ));
        }
        trace!("Found partition '{}' on root disk", label);
        expected_partition.2 = Some(Partition {
            id: label.clone(),
            size: PartitionSize::from(p.size),
            partition_type: expected_partition.1,
            label: p.name.clone(),
            uuid: p.id.as_uuid(),
        });
    }

    // Construct the HostStatus partition paths struct
    let partition_paths: BTreeMap<BlockDeviceId, PathBuf> = disk_information
        .partitions
        .iter()
        .map(|p| {
            // Note: Name and id have already been validated in the loop above, so it's safe to unwrap here.
            //       Also, using lower-case label.
            (
                p.name
                    .clone()
                    .unwrap_or("unknown".to_string())
                    .to_lowercase(),
                PathBuf::from(format!(
                    "/dev/disk/by-partuuid/{}",
                    p.id.as_uuid().unwrap_or(Uuid::nil())
                )),
            )
        })
        .collect();

    // Make sure that all the expected CIH partitions were found
    // and Partition structs were created for them. If any were not
    // created, return error.
    let missing_partitions: Vec<_> = expected_partition_info
        .iter()
        .filter(|k| k.2.is_none())
        .map(|(label, _, _)| *label)
        .collect();
    if !missing_partitions.is_empty() {
        return Err(anyhow!(
            "Missing partition labels found on root disk: {:#?}",
            missing_partitions
        ));
    }

    let signature_a = optional_signature_partition_info
        .iter()
        .find(|(label, _, _)| *label == "hash-sig-a")
        .and_then(|(_, _, partition)| partition.as_ref());
    let signature_b = optional_signature_partition_info
        .iter()
        .find(|(label, _, _)| *label == "hash-sig-b")
        .and_then(|(_, _, partition)| partition.as_ref());

    match (signature_a, signature_b) {
        (Some(_), Some(_)) => {}
        (Some(_), None) => {
            warn!("Incomplete usr-verity-signature partition layout: only hash-sig-a is present")
        }
        (None, Some(_)) => {
            warn!("Incomplete usr-verity-signature partition layout: only hash-sig-b is present")
        }
        (None, None) => {}
    }

    let mut volume_pairs = vec![
        AbVolumePair {
            id: "usr-data".to_string(),
            volume_a_id: "usr-a".to_string(),
            volume_b_id: "usr-b".to_string(),
        },
        AbVolumePair {
            id: "usr-hash".to_string(),
            volume_a_id: "hash-a".to_string(),
            volume_b_id: "hash-b".to_string(),
        },
    ];
    if signature_a.is_some() && signature_b.is_some() {
        volume_pairs.push(AbVolumePair {
            id: "usr-hash-sig".to_string(),
            volume_a_id: "hash-sig-a".to_string(),
            volume_b_id: "hash-sig-b".to_string(),
        });
    }

    Ok(HostStatus {
        spec: HostConfiguration {
            storage: Storage {
                disks: vec![Disk {
                    id: disk_name.clone(),
                    device: root_blk_device.clone().device_path(),
                    partition_table_type: PartitionTableType::Gpt,
                    partitions: expected_partition_info
                        .iter()
                        .filter_map(|(_, _, p)| p.clone())
                        .chain(
                            optional_signature_partition_info
                                .iter()
                                .filter_map(|(_, _, p)| p.clone()),
                        )
                        .collect(),
                    ..Default::default()
                }],
                filesystems: vec![
                    FileSystem {
                        device_id: Some("efi-system".to_string()),
                        mount_point: Some(MountPoint {
                            path: PathBuf::from("/boot"),
                            options: MountOptions("umask=0077".to_string()),
                        }),
                        source: FileSystemSource::Image,
                        is_esp: true,
                    },
                    FileSystem {
                        device_id: Some("usr".to_string()),
                        mount_point: Some(MountPoint {
                            path: PathBuf::from("/usr"),
                            options: MountOptions("defaults,ro".to_string()),
                        }),
                        source: FileSystemSource::Image,
                        is_esp: false,
                    },
                    FileSystem {
                        device_id: Some("oem".to_string()),
                        mount_point: Some(MountPoint {
                            path: PathBuf::from("/oem"),
                            options: MountOptions("defaults".to_string()),
                        }),
                        source: FileSystemSource::Image,
                        is_esp: false,
                    },
                    FileSystem {
                        device_id: Some("root".to_string()),
                        mount_point: Some(MountPoint {
                            path: PathBuf::from("/"),
                            options: MountOptions("defaults".to_string()),
                        }),
                        source: FileSystemSource::Image,
                        is_esp: false,
                    },
                ],
                verity: vec![VerityDevice {
                    id: "usr".to_string(),
                    name: "usr".to_string(),
                    data_device_id: "usr-data".to_string(),
                    hash_device_id: "usr-hash".to_string(),
                    ..Default::default()
                }],
                ab_update: Some(AbUpdate { volume_pairs }),
                ..Default::default()
            },
            ..Default::default()
        },
        servicing_state: ServicingState::Provisioned,
        install_index: 0,
        ab_active_volume: Some(AbVolumeSelection::VolumeA),
        disk_uuids,
        partition_paths,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{cell::RefCell, process::Command, str::FromStr, sync::OnceLock};

    use log::{Level, Log, Metadata, Record};

    use osutils::{
        lsblk::{BlockDevice, BlockDeviceType, PartitionTableType},
        sfdisk::{SfDisk, SfDiskLabel, SfDiskUnit, SfPartition},
    };
    use sysdefs::{osuuid::OsUuid, partition_types::DiscoverablePartitionType};

    enum TestPartitions {
        Correct,
        MissingOne,
        ExtraOne,
        Duplicate,
        SignatureA,
        SignatureB,
        SignatureAB,
        DuplicateSignatureA,
        DuplicateSignatureB,
    }

    #[derive(Clone, Debug)]
    struct CapturedLog {
        level: Level,
        target: String,
        message: String,
    }

    thread_local! {
        static LOG_CAPTURE: RefCell<Option<(std::thread::ThreadId, Vec<CapturedLog>)>> =
            const { RefCell::new(None) };
    }

    struct TestLogger;

    impl Log for TestLogger {
        fn enabled(&self, _: &Metadata) -> bool {
            true
        }

        fn log(&self, record: &Record) {
            LOG_CAPTURE.with(|capture| {
                let mut capture = capture.borrow_mut();
                if let Some((thread_id, records)) = capture.as_mut() {
                    if *thread_id == std::thread::current().id() {
                        records.push(CapturedLog {
                            level: record.level(),
                            target: record.target().to_string(),
                            message: record.args().to_string(),
                        });
                    }
                }
            });
        }

        fn flush(&self) {}
    }

    static LOGGER_SETUP: OnceLock<Result<(), String>> = OnceLock::new();

    struct LogCaptureGuard {
        previous_level: log::LevelFilter,
    }

    impl LogCaptureGuard {
        fn start() -> Self {
            let setup = LOGGER_SETUP.get_or_init(|| match log::set_logger(&TestLogger) {
                Ok(()) => Ok(()),
                Err(error) => Err(format!("{error:?}")),
            });
            if let Err(error) = setup {
                panic!("failed to install the CIH test logger: {error}");
            }
            let previous_level = log::max_level();
            log::set_max_level(log::LevelFilter::Trace);
            LOG_CAPTURE.with(|capture| {
                *capture.borrow_mut() = Some((std::thread::current().id(), Vec::new()));
            });
            Self { previous_level }
        }

        fn records(&self) -> Vec<CapturedLog> {
            LOG_CAPTURE.with(|capture| {
                capture
                    .borrow()
                    .as_ref()
                    .map(|(_, records)| records.clone())
                    .unwrap_or_default()
            })
        }

        fn clear(&self) {
            LOG_CAPTURE.with(|capture| {
                if let Some((_, records)) = capture.borrow_mut().as_mut() {
                    records.clear();
                }
            });
        }
    }

    impl Drop for LogCaptureGuard {
        fn drop(&mut self) {
            LOG_CAPTURE.with(|capture| *capture.borrow_mut() = None);
            log::set_max_level(self.previous_level);
        }
    }
    fn create_sfpart(
        label: String,
        path: &Path,
        partition_type: DiscoverablePartitionType,
        uuid: &str,
        number: usize,
    ) -> SfPartition {
        SfPartition {
            node: path.to_path_buf(),
            start: 0,
            size_sectors: 0,
            partition_type,
            id: OsUuid::from(uuid),
            name: Some(label),
            size: 4096,
            parent: path.to_path_buf(),
            number,
        }
    }
    fn create_sfdisk(first_part_name: &str, test_partitions: TestPartitions) -> SfDisk {
        let mut partitions = vec![
            create_sfpart(
                first_part_name.to_string(),
                &PathBuf::from("/dev/sda1"),
                DiscoverablePartitionType::Esp,
                "123e4567-e89b-12d3-a456-426614174001",
                1,
            ),
            create_sfpart(
                "usr-a".to_string(),
                &PathBuf::from("/dev/sda3"),
                DiscoverablePartitionType::Unknown(
                    Uuid::from_str("5dfbf5f4-2848-4bac-aa5e-0d9a20b745a6").unwrap(),
                ),
                "123e4567-e89b-12d3-a456-426614174002",
                2,
            ),
            create_sfpart(
                "hash-a".to_string(),
                &PathBuf::from("/dev/sda4"),
                DiscoverablePartitionType::UsrVerity,
                "123e4567-e89b-12d3-a456-426614174003",
                3,
            ),
            create_sfpart(
                "usr-b".to_string(),
                &PathBuf::from("/dev/sda5"),
                DiscoverablePartitionType::Unknown(
                    Uuid::from_str("5dfbf5f4-2848-4bac-aa5e-0d9a20b745a6").unwrap(),
                ),
                "123e4567-e89b-12d3-a456-426614174004",
                4,
            ),
            create_sfpart(
                "hash-b".to_string(),
                &PathBuf::from("/dev/sda6"),
                DiscoverablePartitionType::UsrVerity,
                "123e4567-e89b-12d3-a456-426614174005",
                5,
            ),
            create_sfpart(
                "oem".to_string(),
                &PathBuf::from("/dev/sda8"),
                DiscoverablePartitionType::LinuxGeneric,
                "123e4567-e89b-12d3-a456-426614174006",
                6,
            ),
            create_sfpart(
                "root".to_string(),
                &PathBuf::from("/dev/sda11"),
                DiscoverablePartitionType::Root,
                "123e4567-e89b-12d3-a456-426614174007",
                7,
            ),
        ];

        match test_partitions {
            TestPartitions::Correct => {}
            TestPartitions::MissingOne => {
                // Remove a partition
                partitions.remove(2);
            }
            TestPartitions::SignatureA => partitions.push(create_sfpart(
                "hash-sig-a".to_string(),
                &PathBuf::from("/dev/sda12"),
                DiscoverablePartitionType::UsrVeritySig,
                "123e4567-e89b-12d3-a456-426614174008",
                8,
            )),
            TestPartitions::SignatureB => partitions.push(create_sfpart(
                "hash-sig-b".to_string(),
                &PathBuf::from("/dev/sda12"),
                DiscoverablePartitionType::UsrVeritySig,
                "123e4567-e89b-12d3-a456-426614174008",
                8,
            )),
            TestPartitions::SignatureAB => {
                partitions.push(create_sfpart(
                    "hash-sig-a".to_string(),
                    &PathBuf::from("/dev/sda12"),
                    DiscoverablePartitionType::UsrVeritySig,
                    "123e4567-e89b-12d3-a456-426614174008",
                    8,
                ));
                partitions.push(create_sfpart(
                    "hash-sig-b".to_string(),
                    &PathBuf::from("/dev/sda13"),
                    DiscoverablePartitionType::UsrVeritySig,
                    "123e4567-e89b-12d3-a456-426614174009",
                    9,
                ));
            }
            TestPartitions::DuplicateSignatureA => {
                partitions.push(create_sfpart(
                    "hash-sig-a".to_string(),
                    &PathBuf::from("/dev/sda12"),
                    DiscoverablePartitionType::UsrVeritySig,
                    "123e4567-e89b-12d3-a456-426614174008",
                    8,
                ));
                partitions.push(create_sfpart(
                    "HASH-SIG-A".to_string(),
                    &PathBuf::from("/dev/sda13"),
                    DiscoverablePartitionType::UsrVeritySig,
                    "123e4567-e89b-12d3-a456-426614174009",
                    9,
                ));
            }
            TestPartitions::DuplicateSignatureB => {
                partitions.push(create_sfpart(
                    "hash-sig-b".to_string(),
                    &PathBuf::from("/dev/sda12"),
                    DiscoverablePartitionType::UsrVeritySig,
                    "123e4567-e89b-12d3-a456-426614174008",
                    8,
                ));
                partitions.push(create_sfpart(
                    "HASH-SIG-B".to_string(),
                    &PathBuf::from("/dev/sda13"),
                    DiscoverablePartitionType::UsrVeritySig,
                    "123e4567-e89b-12d3-a456-426614174009",
                    9,
                ));
            }
            TestPartitions::ExtraOne => {
                // Add extra partition
                partitions.push(create_sfpart(
                    "extra-one".to_string(),
                    &PathBuf::from("/dev/sda12"),
                    DiscoverablePartitionType::LinuxGeneric,
                    "123e4567-e89b-12d3-a456-426614174008",
                    8,
                ));
            }
            TestPartitions::Duplicate => {
                // Duplicate a partition label
                partitions.push(create_sfpart(
                    "usr-a".to_string(),
                    &PathBuf::from("/dev/sda12"),
                    DiscoverablePartitionType::Unknown(
                        Uuid::from_str("5dfbf5f4-2848-4bac-aa5e-0d9a20b745a6").unwrap(),
                    ),
                    "123e4567-e89b-12d3-a456-426614174009",
                    9,
                ));
            }
        };

        SfDisk {
            label: SfDiskLabel::Gpt,
            id: OsUuid::from("123e4567-e89b-12d3-a456-426614174000"),
            device: PathBuf::from("/dev/sda"),
            unit: SfDiskUnit::Sectors,
            firstlba: 0,
            lastlba: 0,
            sectorsize: 512,
            capacity: 0,
            partitions,
        }
    }

    fn create_blk_device() -> BlockDevice {
        BlockDevice {
            name: "/dev/sda".into(),
            fstype: None,
            fssize: None,
            fsuuid: None,
            ptuuid: Some("5f578d9b-bc43-4778-927b-d7e019586bc5".into()),
            part_uuid: None,
            partn: None,
            size: 17179869184,
            parent_kernel_name: None,
            readonly: false,
            blkdev_type: BlockDeviceType::Disk,
            mountpoint: None,
            mountpoints: vec![],
            partition_table_type: Some(PartitionTableType::Gpt),
            children: vec![],
        }
    }

    #[test]
    fn test_inner_initial_host_status_success() {
        let sfdisk = create_sfdisk("efi-system", TestPartitions::Correct);
        let blkdevice = create_blk_device();
        // Run
        let init_host_status = inner_initial_host_status(&sfdisk, &blkdevice).unwrap();

        init_host_status.spec.validate().unwrap();
        let pairs = &init_host_status
            .spec
            .storage
            .ab_update
            .unwrap()
            .volume_pairs;
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].id, "usr-data");
        assert_eq!(
            (pairs[0].volume_a_id.as_str(), pairs[0].volume_b_id.as_str()),
            ("usr-a", "usr-b")
        );
        assert_eq!(pairs[1].id, "usr-hash");
        assert_eq!(
            (pairs[1].volume_a_id.as_str(), pairs[1].volume_b_id.as_str()),
            ("hash-a", "hash-b")
        );

        assert_eq!(
            init_host_status.spec.storage.disks[0].partitions[0].label,
            Some("efi-system".to_string())
        );
        assert_eq!(
            init_host_status.spec.storage.disks[0].partitions[1].label,
            Some("usr-a".to_string())
        );
        assert_eq!(
            init_host_status.spec.storage.disks[0].partitions[2].label,
            Some("hash-a".to_string())
        );
        assert_eq!(
            init_host_status.spec.storage.disks[0].partitions[3].label,
            Some("usr-b".to_string())
        );
        assert_eq!(
            init_host_status.spec.storage.disks[0].partitions[4].label,
            Some("hash-b".to_string())
        );
        assert_eq!(
            init_host_status.spec.storage.disks[0].partitions[5].label,
            Some("oem".to_string())
        );
        assert_eq!(
            init_host_status.spec.storage.disks[0].partitions[6].label,
            Some("root".to_string())
        );
    }

    #[test]
    fn test_inner_initial_host_status_signature_pair() {
        let sfdisk = create_sfdisk("efi-system", TestPartitions::SignatureAB);
        let blkdevice = create_blk_device();
        let init_host_status = inner_initial_host_status(&sfdisk, &blkdevice).unwrap();
        init_host_status.spec.validate().unwrap();

        let signatures: Vec<_> = init_host_status.spec.storage.disks[0]
            .partitions
            .iter()
            .filter(|p| p.id.starts_with("hash-sig-"))
            .collect();
        assert_eq!(signatures.len(), 2);
        assert!(signatures
            .iter()
            .all(|p| p.partition_type == PartitionType::UsrVeritySig));

        let pairs = &init_host_status
            .spec
            .storage
            .ab_update
            .unwrap()
            .volume_pairs;
        assert_eq!(pairs.len(), 3);
        assert_eq!(pairs[0].id, "usr-data");
        assert_eq!(
            (pairs[0].volume_a_id.as_str(), pairs[0].volume_b_id.as_str()),
            ("usr-a", "usr-b")
        );
        assert_eq!(pairs[1].id, "usr-hash");
        assert_eq!(
            (pairs[1].volume_a_id.as_str(), pairs[1].volume_b_id.as_str()),
            ("hash-a", "hash-b")
        );
        assert_eq!(pairs[2].id, "usr-hash-sig");
        assert_eq!(pairs[2].volume_a_id, "hash-sig-a");
        assert_eq!(pairs[2].volume_b_id, "hash-sig-b");

        assert_eq!(
            signatures.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["hash-sig-a", "hash-sig-b"]
        );
        assert!(signatures
            .iter()
            .all(|p| p.label.as_deref() == Some(p.id.as_str())));
    }

    fn assert_lone_signature(
        capture: &LogCaptureGuard,
        test_partitions: TestPartitions,
        lone_label: &str,
    ) {
        let sfdisk = create_sfdisk("efi-system", test_partitions);
        let blkdevice = create_blk_device();
        let init_host_status = inner_initial_host_status(&sfdisk, &blkdevice).unwrap();
        init_host_status.spec.validate().unwrap();

        let signatures: Vec<_> = init_host_status.spec.storage.disks[0]
            .partitions
            .iter()
            .filter(|p| p.id.starts_with("hash-sig-"))
            .collect();
        assert_eq!(signatures.len(), 1);
        assert_eq!(signatures[0].id, lone_label);
        assert_eq!(signatures[0].label.as_deref(), Some(lone_label));
        assert_eq!(signatures[0].partition_type, PartitionType::UsrVeritySig);
        let pairs = &init_host_status
            .spec
            .storage
            .ab_update
            .unwrap()
            .volume_pairs;
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].id, "usr-data");
        assert_eq!(
            (pairs[0].volume_a_id.as_str(), pairs[0].volume_b_id.as_str()),
            ("usr-a", "usr-b")
        );
        assert_eq!(pairs[1].id, "usr-hash");
        assert_eq!(
            (pairs[1].volume_a_id.as_str(), pairs[1].volume_b_id.as_str()),
            ("hash-a", "hash-b")
        );
        assert!(pairs.iter().all(|p| p.id != "usr-hash-sig"));

        let warning = capture.records().into_iter().find(|record| {
            record.level == Level::Warn
                && record.target.contains("init::cih")
                && record.message.to_lowercase().contains("incomplete")
                && record.message.contains(lone_label)
        });
        assert!(
            warning.is_some(),
            "expected incomplete-layout warning for {}",
            lone_label
        );
    }

    #[test]
    fn test_inner_initial_host_status_lone_signature_layouts() {
        const TEST_NAME: &str =
            "init::cih::tests::test_inner_initial_host_status_lone_signature_layouts";
        const COMPLETION_SENTINEL: &str = "CIH_LONE_SIGNATURE_LAYOUTS_COMPLETED";

        if std::env::var_os("TRIDENT_CIH_LONE_LAYOUT_CHILD").is_none() {
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
                .env("TRIDENT_CIH_LONE_LAYOUT_CHILD", "1")
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "isolated lone-layout child failed: {}",
                String::from_utf8_lossy(&child.stderr)
            );
            let child_output = format!(
                "{}{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            assert!(
                child_output.contains(COMPLETION_SENTINEL),
                "lone-layout child did not execute the completion assertions"
            );

            let mismatch = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "init::cih::tests::nonexistent_lone_layout_test",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("TRIDENT_CIH_LONE_LAYOUT_CHILD", "1")
                .output()
                .unwrap();
            let mismatch_output = format!(
                "{}{}",
                String::from_utf8_lossy(&mismatch.stdout),
                String::from_utf8_lossy(&mismatch.stderr)
            );
            assert!(
                !mismatch_output.contains(COMPLETION_SENTINEL),
                "mismatched child selector falsely produced the lone-layout completion marker"
            );
            return;
        }

        let capture = LogCaptureGuard::start();
        std::thread::spawn(|| warn!("warning emitted from another test thread"))
            .join()
            .unwrap();
        assert!(
            capture.records().is_empty(),
            "capture received a record from another thread"
        );
        assert_lone_signature(&capture, TestPartitions::SignatureA, "hash-sig-a");
        capture.clear();
        assert_lone_signature(&capture, TestPartitions::SignatureB, "hash-sig-b");
        eprintln!("{COMPLETION_SENTINEL}");
    }

    #[test]
    fn test_inner_initial_host_status_missing_required_labels() {
        for label in [
            "efi-system",
            "usr-a",
            "hash-a",
            "usr-b",
            "hash-b",
            "oem",
            "root",
        ] {
            let mut sfdisk = create_sfdisk("efi-system", TestPartitions::Correct);
            sfdisk
                .partitions
                .retain(|p| p.name.as_deref() != Some(label));
            let error = inner_initial_host_status(&sfdisk, &create_blk_device())
                .unwrap_err()
                .root_cause()
                .to_string();
            assert!(
                error.contains("Missing partition labels found on root disk"),
                "{error}"
            );
            let missing_labels = error
                .strip_prefix("Missing partition labels found on root disk: ")
                .expect("missing-partition error should include its label list");
            assert!(
                missing_labels.contains(&format!("\"{label}\"")),
                "missing label {label:?} was not named in the missing-label list: {error}"
            );
        }
    }

    #[test]
    fn test_inner_initial_host_status_unexpected_part_name() {
        let wrong_label = "wrong-label";
        let unexpected_label = create_sfdisk(wrong_label, TestPartitions::Correct);
        let blkdevice = create_blk_device();
        // Run
        assert!(inner_initial_host_status(&unexpected_label, &blkdevice)
            .unwrap_err()
            .root_cause()
            .to_string()
            .contains(&format!(
                "Unexpected partition label '{}' found on root disk",
                wrong_label
            )));
    }

    #[test]
    fn test_inner_initial_host_status_missing_part() {
        let sfdisk = create_sfdisk("efi-system", TestPartitions::MissingOne);
        let blkdevice = create_blk_device();
        // Run
        assert!(inner_initial_host_status(&sfdisk, &blkdevice)
            .unwrap_err()
            .root_cause()
            .to_string()
            .contains("Missing partition labels found on root disk"));
    }

    #[test]
    fn test_inner_initial_host_status_extra_part() {
        let sfdisk = create_sfdisk("efi-system", TestPartitions::ExtraOne);
        let blkdevice = create_blk_device();
        // Run
        assert!(inner_initial_host_status(&sfdisk, &blkdevice)
            .unwrap_err()
            .root_cause()
            .to_string()
            .contains("Unexpected partition label 'extra-one' found on root disk"));
    }

    #[test]
    fn test_inner_initial_host_status_duplicate_part() {
        let sfdisk = create_sfdisk("efi-system", TestPartitions::Duplicate);
        let blkdevice = create_blk_device();
        // Run
        assert!(inner_initial_host_status(&sfdisk, &blkdevice)
            .unwrap_err()
            .root_cause()
            .to_string()
            .contains("Multiple identical partition labels found on root disk: 'usr-a'"));
    }

    #[test]
    fn test_inner_initial_host_status_duplicate_signature_part() {
        for (test_partitions, duplicate_label) in [
            (TestPartitions::DuplicateSignatureA, "hash-sig-a"),
            (TestPartitions::DuplicateSignatureB, "hash-sig-b"),
        ] {
            let sfdisk = create_sfdisk("efi-system", test_partitions);
            let error = inner_initial_host_status(&sfdisk, &create_blk_device())
                .unwrap_err()
                .root_cause()
                .to_string();
            assert!(
                error.contains("Multiple identical partition labels found on root disk"),
                "{error}"
            );
            assert!(error.contains(duplicate_label), "{error}");
        }
    }
}
