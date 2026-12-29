// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Configuration types for OS modifier operations.
//!
//! These types were originally in `osutils::osmodifier` and are the Rust
//! equivalents of the Go `osmodifierapi` types.

use std::collections::HashSet;
use std::net::IpAddr;

use anyhow::{anyhow, bail, Result};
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
    /// Validate the OS modifier configuration.
    pub fn validate(&self) -> Result<()> {
        if let Some(hostname) = self.hostname.as_deref() {
            if !hostname.is_empty() {
                validate_hostname(hostname)?;
            }
        }

        Ok(())
    }
}

fn validate_hostname(hostname: &str) -> Result<()> {
    if hostname.is_empty() {
        bail!("hostname must not be empty");
    }
    if hostname.parse::<IpAddr>().is_ok() {
        bail!("hostname must not be an IP address");
    }

    let hostname = hostname.strip_suffix('.').unwrap_or(hostname);
    if hostname.is_empty() {
        bail!("hostname must contain at least one label");
    }

    let labels: Vec<&str> = hostname.split('.').collect();
    if labels.iter().map(|label| label.len()).sum::<usize>() > 255 {
        bail!("hostname must not exceed 255 characters excluding dots");
    }

    for label in labels {
        if label.is_empty() {
            bail!("hostname labels must not be empty");
        }
        if label.len() > 63 {
            bail!("hostname labels must not exceed 63 characters");
        }
        if label.starts_with('-') || label.ends_with('-') {
            bail!("hostname labels must not start or end with a hyphen");
        }
        if !label
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
        {
            bail!("hostname labels may only contain ASCII letters, digits, and hyphens");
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
    /// Validate the boot configuration.
    pub fn validate(&self) -> Result<()> {
        let mut upper_dirs = HashSet::new();
        let mut work_dirs = HashSet::new();

        for (index, overlay) in self.overlays.iter().enumerate() {
            if !upper_dirs.insert(&overlay.upper_dir) {
                return Err(anyhow!(
                    "duplicate upperDir ({}) found in overlay at index {index}",
                    overlay.upper_dir
                ));
            }
            if !work_dirs.insert(&overlay.work_dir) {
                return Err(anyhow!(
                    "duplicate workDir ({}) found in overlay at index {index}",
                    overlay.work_dir
                ));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_hostname(hostname: Option<&str>) -> OSModifierConfig {
        OSModifierConfig {
            hostname: hostname.map(str::to_string),
            ..Default::default()
        }
    }

    fn hostname_with_label_lengths(lengths: &[usize]) -> String {
        lengths
            .iter()
            .map(|length| "a".repeat(*length))
            .collect::<Vec<_>>()
            .join(".")
    }

    #[test]
    fn hostname_validation_accepts_absent_empty_and_valid_hostnames() {
        for config in [
            config_with_hostname(None),
            config_with_hostname(Some("")),
            config_with_hostname(Some("host.example")),
            config_with_hostname(Some("123.456")),
            config_with_hostname(Some("host.example.")),
            config_with_hostname(Some("192.168.1.1.")),
        ] {
            assert!(config.validate().is_ok(), "config should validate");
        }
    }

    #[test]
    fn hostname_validation_enforces_255_character_name_limit() {
        let maximum = hostname_with_label_lengths(&[63, 63, 63, 63, 3]);
        let too_long = hostname_with_label_lengths(&[63, 63, 63, 63, 4]);

        assert_eq!(maximum.split('.').map(str::len).sum::<usize>(), 255);
        assert!(config_with_hostname(Some(&maximum)).validate().is_ok());
        assert!(config_with_hostname(Some(&too_long)).validate().is_err());
    }

    #[test]
    fn hostname_validation_rejects_invalid_names() {
        assert!(validate_hostname("").is_err());

        let invalid_hostnames = vec![
            ".".to_string(),
            "under_score".to_string(),
            "192.168.1.1".to_string(),
            "2001:db8::1".to_string(),
            "a..b".to_string(),
            format!("{}.example", "a".repeat(64)),
            "-leading".to_string(),
            "trailing-".to_string(),
            "bad!character".to_string(),
            "non-ascii-é".to_string(),
        ];
        for hostname in invalid_hostnames {
            assert!(
                config_with_hostname(Some(&hostname)).validate().is_err(),
                "hostname {hostname:?} should be rejected"
            );
        }
    }

    fn overlay(upper_dir: &str, work_dir: &str) -> Overlay {
        Overlay {
            lower_dir: "/lower".to_string(),
            upper_dir: upper_dir.to_string(),
            work_dir: work_dir.to_string(),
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
    fn boot_validation_accepts_empty_overlays_and_cross_category_reuse() {
        assert!(boot_config(Vec::new()).validate().is_ok());
        assert!(
            boot_config(vec![overlay("/same", "/other"), overlay("/next", "/same")])
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn boot_validation_reports_duplicate_upper_and_work_directories() {
        let upper_error = boot_config(vec![
            overlay("/upper", "/work-1"),
            overlay("/upper", "/work-2"),
        ])
        .validate()
        .unwrap_err();
        assert_eq!(
            upper_error.to_string(),
            "duplicate upperDir (/upper) found in overlay at index 1"
        );

        let work_error = boot_config(vec![
            overlay("/upper-1", "/work"),
            overlay("/upper-2", "/work"),
        ])
        .validate()
        .unwrap_err();
        assert_eq!(
            work_error.to_string(),
            "duplicate workDir (/work) found in overlay at index 1"
        );
    }

    #[test]
    fn boot_validation_checks_upper_directory_before_work_directory() {
        let error = boot_config(vec![overlay("/upper", "/work"), overlay("/upper", "/work")])
            .validate()
            .unwrap_err();

        assert_eq!(
            error.to_string(),
            "duplicate upperDir (/upper) found in overlay at index 1"
        );
    }
}
