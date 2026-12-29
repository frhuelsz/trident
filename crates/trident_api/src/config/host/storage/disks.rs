use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[cfg(feature = "schemars")]
use schemars::JsonSchema;

use crate::{
    config::{AdoptedPartition, Partition},
    BlockDeviceId,
};

#[cfg(feature = "schemars")]
use crate::schema::block_device_id_schema;

/// Per disk configuration.
#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(JsonSchema))]
pub struct Disk {
    /// A unique identifier for the disk. This is a user defined string that
    /// allows to link the disk to what is consuming it and also to results in the
    /// Host Status. The identifier needs to be unique across all types of
    /// devices, not just disks.
    ///
    /// TBD: At the moment, the partition table is created from scratch. In the
    /// future, it will be possible to consume an existing partition table.
    #[cfg_attr(feature = "schemars", schemars(schema_with = "block_device_id_schema"))]
    pub id: BlockDeviceId,

    /// The device path of the disk. Points to the disk device in the host. It is
    /// recommended to use stable paths, such as the ones under `/dev/disk/by-path/`
    /// or [WWNs](https://en.wikipedia.org/wiki/World_Wide_Name).
    #[serde(default, skip_serializing_if = "is_empty_path")]
    pub device: PathBuf,

    /// Selects a disk based on the configured strategy instead of a fixed device path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<DiskSelector>,

    /// The partition table type of the disk. Supported values are: `gpt`.
    pub partition_table_type: PartitionTableType,

    /// A list of partitions that will be created on the disk.
    pub partitions: Vec<Partition>,

    /// A list of pre-existing partitions that will be adopted from the disk.
    ///
    /// Several options are available to match a partition to adopt. If more
    /// than one option is specified, ALL the provided criteria will be used to
    /// match the partition.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adopted_partitions: Vec<AdoptedPartition>,
}

fn is_empty_path(path: &Path) -> bool {
    path.as_os_str().is_empty()
}

/// Disk selection configuration.
#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(JsonSchema))]
pub struct DiskSelector {
    /// The strategy used to select a disk.
    pub strategy: DiskSelectionStrategy,
}

/// Strategies for selecting a disk.
#[derive(Serialize, Deserialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(JsonSchema))]
pub enum DiskSelectionStrategy {
    /// Use the smallest-fit selection strategy.
    #[default]
    SmallestFit,
    /// Use the tiered-smallest-fit selection strategy.
    TieredSmallestFit,
}

/// Partition table type. Currently only GPT is supported.
#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(JsonSchema))]
pub enum PartitionTableType {
    /// # GPT
    ///
    /// Disk should be formatted with a GUID Partition Table (GPT).
    #[default]
    Gpt,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(device: &str, selector: Option<DiskSelector>) -> Disk {
        Disk {
            id: "disk-1".to_string(),
            device: PathBuf::from(device),
            selector,
            partition_table_type: PartitionTableType::Gpt,
            partitions: Vec::new(),
            adopted_partitions: Vec::new(),
        }
    }

    #[test]
    fn test_smallest_fit_selector_yaml_round_trip() {
        let yaml = "id: disk-1\npartitionTableType: gpt\npartitions: []\nselector:\n  strategy: smallest-fit\n";
        let parsed: Disk = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            parsed.selector,
            Some(DiskSelector {
                strategy: DiskSelectionStrategy::SmallestFit
            })
        );
        let serialized = serde_yaml::to_string(&parsed).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&serialized).unwrap();
        assert_eq!(value["selector"]["strategy"], "smallest-fit");
        assert_eq!(serde_yaml::from_str::<Disk>(&serialized).unwrap(), parsed);
    }

    #[test]
    fn test_tiered_smallest_fit_selector_yaml_round_trip() {
        let yaml = "id: disk-1\npartitionTableType: gpt\npartitions: []\nselector:\n  strategy: tiered-smallest-fit\n";
        let parsed: Disk = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            parsed.selector,
            Some(DiskSelector {
                strategy: DiskSelectionStrategy::TieredSmallestFit
            })
        );
        let serialized = serde_yaml::to_string(&parsed).unwrap();
        let value: serde_yaml::Value = serde_yaml::from_str(&serialized).unwrap();
        assert_eq!(value["selector"]["strategy"], "tiered-smallest-fit");
        assert_eq!(serde_yaml::from_str::<Disk>(&serialized).unwrap(), parsed);
    }

    #[test]
    fn test_selector_yaml_missing_device_round_trip() {
        let yaml = "id: disk-1\npartitionTableType: gpt\npartitions: []\nselector:\n  strategy: smallest-fit\n";
        let parsed: Disk = serde_yaml::from_str(yaml).unwrap();
        assert!(parsed.device.as_os_str().is_empty());
        let serialized = serde_yaml::to_string(&parsed).unwrap();
        assert!(!serialized.contains("device:"));
        assert_eq!(serde_yaml::from_str::<Disk>(&serialized).unwrap(), parsed);
    }

    #[test]
    fn test_selector_yaml_requires_strategy() {
        let yaml = "id: disk-1\npartitionTableType: gpt\npartitions: []\nselector: {}\n";
        serde_yaml::from_str::<Disk>(yaml).unwrap_err();
    }

    #[test]
    fn test_selector_yaml_rejects_unknown_strategy() {
        let yaml = "id: disk-1\npartitionTableType: gpt\npartitions: []\nselector:\n  strategy: fastest-fit\n";
        serde_yaml::from_str::<Disk>(yaml).unwrap_err();
    }

    #[test]
    fn test_device_only_serialization_is_unchanged() {
        let disk = disk("/dev/sda", None);

        let yaml = serde_yaml::to_string(&disk).unwrap();
        assert!(yaml.contains("device: /dev/sda"));
        assert!(!yaml.contains("selector:"));
    }

    #[test]
    fn test_empty_device_is_omitted_from_yaml() {
        let disk = disk("", None);

        let yaml = serde_yaml::to_string(&disk).unwrap();
        assert!(!yaml.contains("device:"));
    }

    #[cfg(feature = "schema")]
    #[test]
    fn test_device_only_json_serialization_is_unchanged() {
        let disk = disk("/dev/sda", None);

        let json = serde_json::to_value(&disk).unwrap();
        assert_eq!(json["device"], "/dev/sda");
        assert!(json.get("selector").is_none());
    }

    #[cfg(feature = "schema")]
    #[test]
    fn test_empty_device_is_omitted_from_json() {
        let disk = disk("", None);

        let json = serde_json::to_value(&disk).unwrap();
        assert!(json.get("device").is_none());
    }
}
