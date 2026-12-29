// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Configuration types for OS modifier operations.
//!
//! These types were originally in `osutils::osmodifier` and are the Rust
//! equivalents of the Go `osmodifierapi` types.

use std::collections::HashSet;

use anyhow::{bail, Error};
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
    /// Validate the OS modification configuration.
    pub fn validate(&self) -> Result<(), Error> {
        if let Some(hostname) = self.hostname.as_deref().filter(|name| !name.is_empty()) {
            validate_hostname(hostname)?;
        }

        Ok(())
    }
}

fn validate_hostname(hostname: &str) -> Result<(), Error> {
    if hostname.is_empty() {
        bail!("hostname must not be empty");
    }

    if hostname.parse::<std::net::IpAddr>().is_ok() {
        bail!("hostname must not be an IP address");
    }

    if hostname
        .chars()
        .filter(|character| *character != '.')
        .count()
        > 255
    {
        bail!("hostname must not exceed 255 characters excluding dots");
    }

    let hostname = hostname.strip_suffix('.').unwrap_or(hostname);
    if hostname.is_empty() {
        bail!("hostname must contain at least one label");
    }

    for label in hostname.split('.') {
        let bytes = label.as_bytes();
        if !(1..=63).contains(&bytes.len())
            || !bytes
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
            || bytes.first() == Some(&b'-')
            || bytes.last() == Some(&b'-')
        {
            bail!("hostname contains an invalid label: {label}");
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
    /// Validate boot configuration overlays.
    pub fn validate(&self) -> Result<(), Error> {
        let mut upper_dirs = HashSet::new();
        let mut work_dirs = HashSet::new();

        for (index, overlay) in self.overlays.iter().enumerate() {
            if !upper_dirs.insert(overlay.upper_dir.as_str()) {
                bail!(
                    "duplicate upperDir ({}) found in overlay at index {index}",
                    overlay.upper_dir
                );
            }

            if !work_dirs.insert(overlay.work_dir.as_str()) {
                bail!(
                    "duplicate workDir ({}) found in overlay at index {index}",
                    overlay.work_dir
                );
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlay(upper_dir: &str, work_dir: &str) -> Overlay {
        Overlay {
            lower_dir: "lower".to_string(),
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
    fn hostname_validator_accepts_valid_names_and_boundaries() {
        for hostname in [
            "a",
            "123",
            "host",
            "host.example",
            "host1.2nd.example",
            "host.example.",
            "192.168.1.1.",
        ] {
            assert!(
                validate_hostname(hostname).is_ok(),
                "expected {hostname:?} to be accepted"
            );
            assert!(
                OSModifierConfig {
                    hostname: Some(hostname.to_string()),
                    ..Default::default()
                }
                .validate()
                .is_ok(),
                "expected OS config hostname {hostname:?} to be accepted"
            );
        }

        let exactly_255_characters = format!(
            "{}.{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(63),
            "e".repeat(3)
        );
        assert_eq!(
            exactly_255_characters
                .chars()
                .filter(|character| *character != '.')
                .count(),
            255
        );
        assert!(validate_hostname(&exactly_255_characters).is_ok());
    }

    #[test]
    fn hostname_validator_rejects_invalid_names_and_boundaries() {
        let invalid_hostnames = [
            "host_name",
            "host!name",
            "-host",
            "host..example",
            "192.168.1.1",
            "::1",
            "2001:db8::1",
            "",
            ".",
            &"a".repeat(64),
            &format!("-{}", "a".repeat(62)),
            &format!("{}-", "a".repeat(62)),
            "a\u{e9}",
        ];

        for hostname in invalid_hostnames {
            assert!(
                validate_hostname(hostname).is_err(),
                "expected {hostname:?} to be rejected"
            );
        }

        let over_255_characters = format!(
            "{}.{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(63),
            "e".repeat(4)
        );
        assert_eq!(
            over_255_characters
                .chars()
                .filter(|character| *character != '.')
                .count(),
            256
        );
        assert!(validate_hostname(&over_255_characters).is_err());
        assert!(validate_hostname("192.168.1.1").is_err());
        assert!(validate_hostname("192.168.1.1.").is_ok());
        assert!(OSModifierConfig {
            hostname: Some(String::new()),
            ..Default::default()
        }
        .validate()
        .is_ok());
        assert!(OSModifierConfig {
            hostname: None,
            ..Default::default()
        }
        .validate()
        .is_ok());
    }

    #[test]
    fn boot_validator_accepts_empty_overlays_and_cross_category_reuse() {
        assert!(boot_config(Vec::new()).validate().is_ok());
        assert!(boot_config(vec![
            overlay("shared", "work-one"),
            overlay("upper-two", "shared"),
        ])
        .validate()
        .is_ok());
    }

    #[test]
    fn boot_validator_reports_duplicate_directories_with_exact_index() {
        let error = boot_config(vec![
            overlay("upper-one", "work-one"),
            overlay("upper-one", "work-two"),
        ])
        .validate()
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "duplicate upperDir (upper-one) found in overlay at index 1"
        );

        let error = boot_config(vec![
            overlay("upper-one", "work-one"),
            overlay("upper-two", "work-one"),
        ])
        .validate()
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "duplicate workDir (work-one) found in overlay at index 1"
        );

        let error = boot_config(vec![
            overlay("upper-one", "work-one"),
            overlay("upper-two", "work-two"),
            overlay("upper-one", "work-three"),
        ])
        .validate()
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "duplicate upperDir (upper-one) found in overlay at index 2"
        );

        let error = boot_config(vec![
            overlay("upper-one", "work-one"),
            overlay("upper-two", "work-two"),
            overlay("upper-three", "work-one"),
        ])
        .validate()
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "duplicate workDir (work-one) found in overlay at index 2"
        );
    }

    #[test]
    fn boot_validator_checks_upper_before_work_at_same_index() {
        let error = boot_config(vec![
            overlay("upper-one", "work-one"),
            overlay("upper-one", "work-one"),
        ])
        .validate()
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "duplicate upperDir (upper-one) found in overlay at index 1"
        );
    }
}
