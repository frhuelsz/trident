// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Configuration types for OS modifier operations.
//!
//! These types were originally in `osutils::osmodifier` and are the Rust
//! equivalents of the Go `osmodifierapi` types.

use std::{collections::HashSet, net::IpAddr};

use serde::{Deserialize, Serialize};
use trident_api::config::{KernelCommandLine, Module, Selinux, Services};

/// OS modification configuration.
///
/// Covers users, hostname, modules, services, kernel command line, and SELinux.
#[derive(Serialize, Deserialize, Default, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OSModifierConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<MICUser>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<Module>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<Services>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel_command_line: Option<KernelCommandLine>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selinux: Option<Selinux>,
}

impl OSModifierConfig {
    /// Validate the hostname configured for OS modification.
    pub fn validate(&self) -> Result<(), anyhow::Error> {
        if let Some(hostname) = self
            .hostname
            .as_deref()
            .filter(|hostname| !hostname.is_empty())
        {
            validate_hostname(hostname)?;
        }

        Ok(())
    }
}

fn validate_hostname(hostname: &str) -> Result<(), anyhow::Error> {
    if hostname.is_empty() {
        anyhow::bail!("hostname must not be empty");
    }
    if hostname.parse::<IpAddr>().is_ok() {
        anyhow::bail!("hostname must not be an IP address");
    }
    if !hostname.is_ascii() {
        anyhow::bail!("hostname must contain only ASCII characters");
    }
    if hostname
        .chars()
        .filter(|character| *character != '.')
        .count()
        > 255
    {
        anyhow::bail!("hostname must not exceed 255 characters excluding dots");
    }

    let hostname = hostname.strip_suffix('.').unwrap_or(hostname);
    for label in hostname.split('.') {
        if label.is_empty() {
            anyhow::bail!("hostname labels must not be empty");
        }
        if label.len() > 63 {
            anyhow::bail!("hostname labels must not exceed 63 characters");
        }
        if label.starts_with('-') || label.ends_with('-') {
            anyhow::bail!("hostname labels must not start or end with a hyphen");
        }
        if !label
            .bytes()
            .all(|character| character.is_ascii_alphanumeric() || character == b'-')
        {
            anyhow::bail!("hostname labels may contain only ASCII letters, digits, and hyphens");
        }
    }

    Ok(())
}

/// Password type for user configuration.
///
/// Go has 5 variants (PlainText, Hashed, PlainTextFile, HashedFile, plus
/// locked-via-empty). This crate only needs 3 because trident passes
/// passwords via the API config, never as file paths. File-path variants
/// are not supported.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PasswordType {
    Locked,
    PlainText,
    Hashed,
}

/// User password configuration.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MICPassword {
    #[serde(rename = "type")]
    pub password_type: PasswordType,
    pub value: String,
}

/// User configuration in the MIC (Microsoft Image Customizer) format.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MICUser {
    pub name: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<i32>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<MICPassword>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_expires_days: Option<u64>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_public_keys: Vec<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_group: Option<String>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secondary_groups: Vec<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_command: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_directory: Option<String>,
}

/// Overlay filesystem configuration.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Overlay {
    pub lower_dir: String,
    pub upper_dir: String,
    pub work_dir: String,
    pub partition: IdentifiedPartition,
}

/// A partition identified by an ID string.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdentifiedPartition {
    pub id: String,
}

/// dm-verity configuration.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Verity {
    pub id: String,
    pub name: String,
    pub data_device: String,
    pub hash_device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corruption_option: Option<CorruptionOption>,
}

/// Corruption handling behavior for dm-verity.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum CorruptionOption {
    IoError,
    Ignore,
    Panic,
    Restart,
}

/// Boot-specific configuration (overlays, verity, SELinux, root device).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BootConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selinux: Option<Selinux>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlays: Vec<Overlay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verity: Option<Verity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_device: Option<String>,
}

impl BootConfig {
    /// Validate that overlay upper and work directories are unique.
    pub fn validate(&self) -> Result<(), anyhow::Error> {
        let mut upper_dirs = HashSet::new();
        let mut work_dirs = HashSet::new();

        for (index, overlay) in self.overlays.iter().enumerate() {
            if !upper_dirs.insert(overlay.upper_dir.as_str()) {
                anyhow::bail!(
                    "duplicate upperDir ({}) found in overlay at index {}",
                    overlay.upper_dir,
                    index
                );
            }
            if !work_dirs.insert(overlay.work_dir.as_str()) {
                anyhow::bail!(
                    "duplicate workDir ({}) found in overlay at index {}",
                    overlay.work_dir,
                    index
                );
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_hostname, BootConfig, IdentifiedPartition, OSModifierConfig, Overlay};

    fn hostname_with_label_lengths(lengths: &[usize]) -> String {
        lengths
            .iter()
            .map(|length| "a".repeat(*length))
            .collect::<Vec<_>>()
            .join(".")
    }

    fn overlay(upper_dir: &str, work_dir: &str) -> Overlay {
        Overlay {
            lower_dir: "/lower".to_owned(),
            upper_dir: upper_dir.to_owned(),
            work_dir: work_dir.to_owned(),
            partition: IdentifiedPartition::default(),
        }
    }

    fn boot_config(overlays: Vec<Overlay>) -> BootConfig {
        BootConfig {
            selinux: None,
            overlays,
            verity: None,
            root_device: None,
        }
    }

    #[test]
    fn os_modifier_config_hostname_optional_and_empty_values_are_valid() {
        assert!(OSModifierConfig::default().validate().is_ok());
        assert!(OSModifierConfig {
            hostname: Some(String::new()),
            ..OSModifierConfig::default()
        }
        .validate()
        .is_ok());
        assert!(validate_hostname("").is_err());
        assert!(OSModifierConfig {
            hostname: Some("valid.example".to_owned()),
            ..OSModifierConfig::default()
        }
        .validate()
        .is_ok());
        assert!(OSModifierConfig {
            hostname: Some("host_name".to_owned()),
            ..OSModifierConfig::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn hostname_validation_rejects_invalid_names() {
        assert!(validate_hostname("host_name").is_err());
        assert!(validate_hostname("-host").is_err());
        assert!(validate_hostname("host..example").is_err());
        assert!(validate_hostname("192.168.1.1").is_err());
        assert!(validate_hostname(&"a".repeat(64)).is_err());
        assert!(validate_hostname("::1").is_err());
        assert!(validate_hostname(".").is_err());
        assert!(validate_hostname("host!name").is_err());
        assert!(validate_hostname("höst").is_err());
        assert!(validate_hostname(&hostname_with_label_lengths(&[63, 63, 63, 63, 4])).is_err());
        assert!(validate_hostname(".host").is_err());
        assert!(validate_hostname("host..").is_err());
        assert!(validate_hostname("host-").is_err());
    }

    #[test]
    fn hostname_validation_accepts_valid_names_and_boundaries() {
        assert!(validate_hostname("host.example.com.").is_ok());
        assert!(validate_hostname("host1.2nd.example").is_ok());
        assert!(validate_hostname("a").is_ok());
        assert!(validate_hostname("123").is_ok());
        assert!(validate_hostname("host-name").is_ok());
        assert!(validate_hostname("Host.Example").is_ok());
        assert!(validate_hostname(&"a".repeat(63)).is_ok());

        let hostname_255 = hostname_with_label_lengths(&[63, 63, 63, 63, 3]);
        assert_eq!(
            hostname_255
                .chars()
                .filter(|character| *character != '.')
                .count(),
            255
        );
        assert!(validate_hostname(&hostname_255).is_ok());
        assert!(validate_hostname(&format!("{hostname_255}.")).is_ok());
    }

    #[test]
    fn boot_config_accepts_empty_distinct_and_cross_category_reuse() {
        assert!(boot_config(Vec::new()).validate().is_ok());
        assert!(boot_config(vec![
            overlay("/upper/a", "/work/a"),
            overlay("/upper/b", "/work/b")
        ])
        .validate()
        .is_ok());
        assert!(boot_config(vec![
            overlay("/shared", "/work/a"),
            overlay("/upper/b", "/shared")
        ])
        .validate()
        .is_ok());
    }

    #[test]
    fn boot_config_reports_duplicate_upper_directory_with_index() {
        let error = boot_config(vec![
            overlay("/upper/shared", "/work/a"),
            overlay("/upper/shared", "/work/b"),
        ])
        .validate()
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "duplicate upperDir (/upper/shared) found in overlay at index 1"
        );
    }

    #[test]
    fn boot_config_reports_duplicate_work_directory_with_index() {
        let error = boot_config(vec![
            overlay("/upper/a", "/work/shared"),
            overlay("/upper/b", "/work/shared"),
        ])
        .validate()
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "duplicate workDir (/work/shared) found in overlay at index 1"
        );
    }

    #[test]
    fn boot_config_reports_later_duplicate_upper_directory_index() {
        let error = boot_config(vec![
            overlay("/upper/a", "/work/a"),
            overlay("/upper/b", "/work/b"),
            overlay("/upper/c", "/work/c"),
            overlay("/upper/b", "/work/d"),
        ])
        .validate()
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "duplicate upperDir (/upper/b) found in overlay at index 3"
        );
    }

    #[test]
    fn boot_config_reports_later_duplicate_work_directory_index() {
        let error = boot_config(vec![
            overlay("/upper/a", "/work/a"),
            overlay("/upper/b", "/work/b"),
            overlay("/upper/c", "/work/c"),
            overlay("/upper/d", "/work/b"),
        ])
        .validate()
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "duplicate workDir (/work/b) found in overlay at index 3"
        );
    }

    #[test]
    fn boot_config_checks_upper_before_work_in_each_overlay() {
        let error = boot_config(vec![
            overlay("/upper/shared", "/work/shared"),
            overlay("/upper/shared", "/work/shared"),
        ])
        .validate()
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "duplicate upperDir (/upper/shared) found in overlay at index 1"
        );
    }

    #[test]
    fn boot_config_checks_overlays_in_input_order() {
        let error = boot_config(vec![
            overlay("/upper/a", "/work/a"),
            overlay("/upper/b", "/work/a"),
            overlay("/upper/a", "/work/c"),
        ])
        .validate()
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "duplicate workDir (/work/a) found in overlay at index 1"
        );
    }
}
