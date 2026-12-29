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

fn path_is_empty(path: &Path) -> bool {
    path.as_os_str().is_empty()
}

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
    #[serde(default, skip_serializing_if = "path_is_empty")]
    pub device: PathBuf,

    /// Optional declarative selector metadata for choosing this disk target.
    /// This API metadata does not resolve or select a physical disk at runtime.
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

/// Declarative selector metadata for a disk target.
/// Runtime disk resolution is not implemented by this API change.
#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(JsonSchema))]
pub struct DiskSelector {
    pub strategy: DiskSelectionStrategy,
}

/// The disk-selection strategy.
#[derive(Serialize, Deserialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(JsonSchema))]
pub enum DiskSelectionStrategy {
    #[default]
    SmallestFit,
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

    #[test]
    fn disk_selector_yaml_round_trip() {
        let yaml = r#"id: os
selector:
  strategy: tiered-smallest-fit
partitionTableType: gpt
partitions: []
"#;

        let disk: Disk = serde_yaml::from_str(yaml).unwrap();
        assert!(disk.device.as_os_str().is_empty());
        assert_eq!(
            disk.selector,
            Some(DiskSelector {
                strategy: DiskSelectionStrategy::TieredSmallestFit,
            })
        );

        let serialized = serde_yaml::to_string(&disk).unwrap();
        assert!(!serialized.contains("device:"));
        assert!(serialized.contains("strategy: tiered-smallest-fit"));
    }

    #[test]
    fn disk_selector_requires_strategy() {
        let yaml = r#"id: os
selector: {}
partitionTableType: gpt
partitions: []
"#;
        assert!(serde_yaml::from_str::<Disk>(yaml).is_err());
    }

    #[test]
    fn disk_selector_rejects_unknown_strategy() {
        let yaml = r#"id: os
selector:
  strategy: largest
partitionTableType: gpt
partitions: []
"#;
        assert!(serde_yaml::from_str::<Disk>(yaml).is_err());
    }

    #[test]
    fn device_disk_yaml_shape_is_unchanged() {
        let yaml = r#"id: os
device: /dev/sda
partitionTableType: gpt
partitions: []
"#;

        let disk: Disk = serde_yaml::from_str(yaml).unwrap();
        let serialized = serde_yaml::to_string(&disk).unwrap();
        assert!(serialized.contains("device: /dev/sda"));
        assert!(!serialized.contains("selector:"));
    }
}
