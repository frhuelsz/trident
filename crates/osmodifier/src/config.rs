// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Configuration types for OS modifier operations.
//!
//! These types were originally in `osutils::osmodifier` and are the Rust
//! equivalents of the Go `osmodifierapi` types.

use std::{collections::HashSet, net::IpAddr};

use anyhow::{bail, Result};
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
    /// Validate the OS modification configuration before applying it.
    pub fn validate(&self) -> Result<()> {
        if let Some(hostname) = &self.hostname {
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
    if hostname.chars().filter(|&c| c != '.').count() > 255 {
        bail!("hostname exceeds 255 non-dot characters");
    }

    let labels = hostname.strip_suffix('.').unwrap_or(hostname);
    for label in labels.split('.') {
        if label.is_empty() {
            bail!("hostname contains an empty label");
        }
        if label.len() > 63 {
            bail!("hostname label exceeds 63 characters");
        }
        if label.starts_with('-') || label.ends_with('-') {
            bail!("hostname label must not start or end with a hyphen");
        }
        if !label
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            bail!("hostname contains an invalid character");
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
    /// Validate overlay directory uniqueness before applying boot changes.
    pub fn validate(&self) -> Result<()> {
        let mut upper_dirs = HashSet::new();
        let mut work_dirs = HashSet::new();
        for (i, overlay) in self.overlays.iter().enumerate() {
            if !upper_dirs.insert(&overlay.upper_dir) {
                bail!(
                    "duplicate upperDir ({}) found in overlay at index {i}",
                    overlay.upper_dir
                );
            }
            if !work_dirs.insert(&overlay.work_dir) {
                bail!(
                    "duplicate workDir ({}) found in overlay at index {i}",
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

    fn boot_config(overlays: &[(&str, &str)]) -> BootConfig {
        BootConfig {
            selinux: None,
            overlays: overlays
                .iter()
                .map(|(upper, work)| Overlay {
                    lower_dir: "/lower".into(),
                    upper_dir: (*upper).into(),
                    work_dir: (*work).into(),
                    partition: IdentifiedPartition::default(),
                })
                .collect(),
            verity: None,
            root_device: None,
        }
    }

    #[test]
    fn hostname_validation_accepts_allowed_values_and_boundaries() {
        assert!(OSModifierConfig::default().validate().is_ok());
        assert!(OSModifierConfig {
            hostname: Some(String::new()),
            ..Default::default()
        }
        .validate()
        .is_ok());
        assert!(validate_hostname("").is_err());

        let max_total = format!(
            "{}.{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(63),
            "e".repeat(3)
        );
        for hostname in [
            "localhost",
            "Host-1.example",
            "123",
            "123.456.789",
            "host.example.",
            &max_total,
            &format!("{max_total}."),
        ] {
            assert!(validate_hostname(hostname).is_ok(), "{hostname}");
            let config = OSModifierConfig {
                hostname: Some(hostname.to_string()),
                ..Default::default()
            };
            assert!(config.validate().is_ok(), "{hostname}");
        }
    }

    #[test]
    fn hostname_validation_rejects_invalid_values_and_boundaries() {
        let overlong_label = "a".repeat(64);
        let overlong_total = format!(
            "{}.{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(63),
            "e".repeat(4)
        );
        for hostname in [
            "192.168.1.1",
            "::1",
            "2001:db8::1",
            ".",
            ".host",
            "host..example",
            "host..",
            "-host",
            "host-",
            "example.-host",
            "example.host-",
            "host_name",
            "host name",
            "höst",
            &overlong_label,
            &overlong_total,
        ] {
            assert!(validate_hostname(hostname).is_err(), "{hostname}");
            let config = OSModifierConfig {
                hostname: Some(hostname.to_string()),
                ..Default::default()
            };
            assert!(config.validate().is_err(), "{hostname}");
        }
    }

    #[test]
    fn boot_validation_accepts_distinct_and_cross_category_paths() {
        assert!(boot_config(&[]).validate().is_ok());
        assert!(boot_config(&[("/a", "/a")]).validate().is_ok());
        assert!(boot_config(&[("/a", "/b"), ("/b", "/a")])
            .validate()
            .is_ok());
        assert!(boot_config(&[("/a", "/b"), ("/a/", "/B")])
            .validate()
            .is_ok());
    }

    #[test]
    fn boot_validation_reports_duplicate_path_and_index() {
        let duplicate_upper = boot_config(&[("/one", "/w1"), ("/two", "/w2"), ("/one", "/w3")]);
        assert_eq!(
            duplicate_upper.validate().unwrap_err().to_string(),
            "duplicate upperDir (/one) found in overlay at index 2"
        );
        let duplicate_work = boot_config(&[("/a", "/one"), ("/b", "/two"), ("/c", "/one")]);
        assert_eq!(
            duplicate_work.validate().unwrap_err().to_string(),
            "duplicate workDir (/one) found in overlay at index 2"
        );
        let duplicate_both = boot_config(&[("/a", "/b"), ("/a", "/b")]);
        assert_eq!(
            duplicate_both.validate().unwrap_err().to_string(),
            "duplicate upperDir (/a) found in overlay at index 1"
        );
        let earlier_work = boot_config(&[("/a", "/b"), ("/c", "/b"), ("/a", "/d")]);
        assert_eq!(
            earlier_work.validate().unwrap_err().to_string(),
            "duplicate workDir (/b) found in overlay at index 1"
        );
    }
}
