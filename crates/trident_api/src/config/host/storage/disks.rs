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

    /// A strategy for selecting a disk instead of specifying a device path.
    ///
    /// Selector-based disk resolution is not yet implemented at runtime; this
    /// field currently defines the Host Configuration API shape only.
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

/// Disk selection configuration.
#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(feature = "schemars", derive(JsonSchema))]
pub struct DiskSelector {
    /// The strategy used to select a disk.
    pub strategy: DiskSelectionStrategy,
}

fn is_empty_path(path: &Path) -> bool {
    path.as_os_str().is_empty()
}

/// Supported strategies for selecting a disk.
#[derive(Serialize, Deserialize, Debug, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(feature = "schemars", derive(JsonSchema))]
pub enum DiskSelectionStrategy {
    /// Select the smallest disk that fits the requested layout.
    #[default]
    SmallestFit,
    /// Select the smallest fitting disk in tiered order.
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
    fn selector_disk_yaml_round_trips_without_device() {
        let yaml = r#"
id: os
selector:
  strategy: tiered-smallest-fit
partitionTableType: gpt
partitions: []
"#;
        let disk: Disk = serde_yaml::from_str(yaml).unwrap();
        assert!(disk.device.as_os_str().is_empty());
        assert_eq!(
            disk.selector.as_ref().unwrap().strategy,
            DiskSelectionStrategy::TieredSmallestFit
        );

        let serialized: serde_yaml::Value = serde_yaml::to_value(&disk).unwrap();
        let fields = serialized.as_mapping().unwrap();
        assert!(!fields.contains_key(serde_yaml::Value::String("device".into())));
        assert_eq!(
            fields[&serde_yaml::Value::String("selector".into())]
                [&serde_yaml::Value::String("strategy".into())],
            serde_yaml::Value::String("tiered-smallest-fit".into())
        );
    }

    #[test]
    fn selector_requires_known_strategy_and_fields() {
        assert!(serde_yaml::from_str::<DiskSelector>("{}").is_err());
        assert!(serde_yaml::from_str::<DiskSelector>("strategy: largest").is_err());
        assert!(
            serde_yaml::from_str::<DiskSelector>("strategy: smallest-fit\nunknown: value").is_err()
        );
    }

    #[test]
    fn explicit_device_serialization_is_unchanged() {
        let yaml = r#"
id: os
device: /dev/sda
partitionTableType: gpt
partitions: []
"#;
        let disk: Disk = serde_yaml::from_str(yaml).unwrap();
        let serialized: serde_yaml::Value = serde_yaml::to_value(disk).unwrap();
        let fields = serialized.as_mapping().unwrap();
        assert_eq!(
            fields[&serde_yaml::Value::String("device".into())],
            serde_yaml::Value::String("/dev/sda".into())
        );
        assert!(!fields.contains_key(serde_yaml::Value::String("selector".into())));
    }

    #[test]
    fn selector_defaults_to_smallest_fit() {
        assert_eq!(
            DiskSelectionStrategy::default(),
            DiskSelectionStrategy::SmallestFit
        );
        assert_eq!(
            DiskSelector::default().strategy,
            DiskSelectionStrategy::SmallestFit
        );
    }
}
