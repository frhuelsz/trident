use std::{fs, path::Path};

use anyhow::{bail, Context};
use log::{debug, error, info, warn};

use osmodifier::{OSModifierConfig, OsModifierContext};
use osutils::path;
use trident_api::{
    config::{ManagementOs, Services, SshMode},
    constants::internal_params::{DISABLE_HOSTNAME_CARRY_OVER, DISABLE_MACHINE_ID_CARRY_OVER},
    error::{ReportError, ServicingError, TridentError},
    is_default,
    status::ServicingType,
};

use crate::engine::{EngineContext, Subsystem, RUNS_ON_ALL};

mod users;

/// Path to the machine-id file, as expected by SystemD.
const MACHINE_ID_PATH: &str = "/etc/machine-id";

/// Path to hostname.
const HOSTNAME_PATH: &str = "/etc/hostname";

/// SystemD service for merging sysexts.
const SYSTEMD_SYSEXT: &str = "systemd-sysext";

/// SystemD service for merging confexts.
const SYSTEMD_CONFEXT: &str = "systemd-confext";

/// Returns whether the given OS configuration requires changes to be made to
/// the OS.
fn os_changes_required(ctx: &EngineContext) -> bool {
    let new_os_config = &ctx.spec.os;
    let old_os_config = &ctx.spec_old.os;
    match ctx.servicing_type {
        ServicingType::CleanInstall | ServicingType::AbUpdate => {
            !new_os_config.users.is_empty()
                || new_os_config.hostname.is_some()
                || !new_os_config.modules.is_empty()
                || !new_os_config.services.enable.is_empty()
                || !new_os_config.services.disable.is_empty()
                || !new_os_config
                    .kernel_command_line
                    .extra_command_line
                    .is_empty()
                || !new_os_config.sysexts.is_empty()
                || !new_os_config.confexts.is_empty()
                || should_carry_over_hostname(ctx)
        }
        ServicingType::RuntimeUpdate => {
            // If sysexts or confexts are newly configured (i.e. they were not
            // previously specified in the old Host Configuration), we should enable
            // systemd-sysext or systemd-confext with OS Modifier.
            (!new_os_config.sysexts.is_empty() && old_os_config.sysexts.is_empty())
                || (!new_os_config.confexts.is_empty() && old_os_config.confexts.is_empty())
        }
        ServicingType::ManualRollbackAb
        | ServicingType::ManualRollbackRuntime
        | ServicingType::NoActiveServicing => false,
    }
}

/// Returns whether the given MOS configuration requires the os-modifier binary to be present.
fn mos_config_requires_os_modifier(mos_config: &ManagementOs) -> bool {
    !mos_config.users.is_empty()
}

/// Returns whether the hostname should be updated during A/B Update.
///
/// If the OS configuration does not specify a hostname, so long as DISABLE_HOSTNAME_CARRY_OVER flag
/// is not set to true, we want to carry over the existing machine hostname after updating.
fn should_carry_over_hostname(ctx: &EngineContext) -> bool {
    if ctx.host_os_release.get_distro().is_acl() {
        // Skip carry-over name for ACL
        return false;
    }

    !ctx.spec
        .internal_params
        .get_flag(DISABLE_HOSTNAME_CARRY_OVER)
        && ctx.servicing_type == ServicingType::AbUpdate
}

/// Returns whether the current machine ID should be carried into an A/B
/// update's target root.
fn should_carry_over_machine_id(ctx: &EngineContext) -> bool {
    !ctx.host_os_release.get_distro().is_acl()
        && !ctx
            .spec
            .internal_params
            .get_flag(DISABLE_MACHINE_ID_CARRY_OVER)
        && ctx.servicing_type == ServicingType::AbUpdate
}

/// Copies the source machine ID to the destination using an atomic replacement.
fn copy_machine_id(source: &Path, destination: &Path) -> Result<(), TridentError> {
    copy_machine_id_with_writer(source, destination, |path, contents, permissions| {
        osutils::files::atomic_write_bytes(path, contents, Some(permissions))
    })
}

fn copy_machine_id_with_writer(
    source: &Path,
    destination: &Path,
    writer: impl FnOnce(&Path, &[u8], &fs::Permissions) -> anyhow::Result<()>,
) -> Result<(), TridentError> {
    let copy = || -> anyhow::Result<()> {
        let contents = fs::read(source)
            .with_context(|| format!("Failed to read machine ID from '{}'", source.display()))?;
        let source_metadata = fs::metadata(source)
            .with_context(|| format!("Failed to read source metadata '{}'", source.display()))?;
        if !source_metadata.is_file() {
            bail!(
                "Machine ID source '{}' is not a regular file",
                source.display()
            );
        }

        let destination = path::resolve_symlink_chain(destination)?;
        writer(&destination, &contents, &source_metadata.permissions())?;
        Ok(())
    };

    copy().structured(ServicingError::CopyMachineId)
}

fn provision_os_config(
    subsystem: &mut OsConfigSubsystem,
    ctx: &EngineContext,
    mount_path: &Path,
    machine_id_source: &Path,
    hostname_source: &Path,
) -> Result<(), TridentError> {
    if should_carry_over_machine_id(ctx) {
        let destination = path::join_relative(mount_path, MACHINE_ID_PATH);
        copy_machine_id(machine_id_source, &destination)?;
    }

    if ctx.servicing_type == ServicingType::AbUpdate && should_carry_over_hostname(ctx) {
        subsystem.prev_hostname = Some(
            fs::read_to_string(hostname_source)
                .structured(ServicingError::ReadHostname {
                    path: hostname_source.display().to_string(),
                })?
                .trim()
                .to_string(),
        );
    }

    Ok(())
}

/// Returns whether a Runtime Update is sufficient or if an A/B Update is required.
fn runtime_update_sufficient(ctx: &EngineContext) -> bool {
    let old_os = &ctx.spec_old.os;
    let new_os = &ctx.spec.os;

    // Sysexts and confexts are not checked as they can be updated in a runtime
    // update. Netplan configuration is handled in network subsystem. Additional
    // files are handled in the hooks subsystem.
    old_os.users == new_os.users
        && old_os.hostname == new_os.hostname
        && old_os.modules == new_os.modules
        && old_os.services == new_os.services
        && old_os.kernel_command_line == new_os.kernel_command_line
        && old_os.selinux == new_os.selinux
}

#[derive(Default, Debug)]
pub struct OsConfigSubsystem {
    prev_hostname: Option<String>,
}
impl Subsystem for OsConfigSubsystem {
    fn name(&self) -> &'static str {
        "os-config"
    }

    fn runs_on(&self, _ctx: &EngineContext) -> &[ServicingType] {
        RUNS_ON_ALL
    }

    fn select_servicing_type(&self, ctx: &EngineContext) -> Result<ServicingType, TridentError> {
        if ctx.spec.os != ctx.spec_old.os {
            if runtime_update_sufficient(ctx) {
                return Ok(ServicingType::RuntimeUpdate);
            } else {
                return Ok(ServicingType::AbUpdate);
            }
        }
        Ok(ServicingType::NoActiveServicing)
    }

    fn validate_host_config(&self, _ctx: &EngineContext) -> Result<(), TridentError> {
        // OS modifier is now a library crate, no external binary needed.
        Ok(())
    }

    #[tracing::instrument(name = "osconfig_provision", skip_all)]
    fn provision(&mut self, ctx: &EngineContext, mount_path: &Path) -> Result<(), TridentError> {
        if ctx.is_stream_image {
            debug!("Skipping OS config provisioning during stream-image");
            return Ok(());
        }

        provision_os_config(
            self,
            ctx,
            mount_path,
            Path::new(MACHINE_ID_PATH),
            Path::new(HOSTNAME_PATH),
        )
    }

    #[tracing::instrument(name = "osconfig_configuration", skip_all)]
    fn configure(&mut self, ctx: &EngineContext) -> Result<(), TridentError> {
        if ctx.is_stream_image {
            debug!("Skipping OS configuration during stream-image");
            return Ok(());
        }

        if ctx.is_uki()? && ctx.storage_graph.root_fs_is_verity() {
            error!("Skipping OS configuration changes requested in Host Configuration because UKI root-verity is in use.");
            return Ok(());
        }

        match ctx.servicing_type {
            ServicingType::AbUpdate | ServicingType::CleanInstall if os_changes_required(ctx) => {
                self.configure_for_reboot(ctx)
            }
            ServicingType::RuntimeUpdate if os_changes_required(ctx) => {
                self.configure_runtime_update(ctx)
            }
            _ => {
                debug!(
                    "Skipping step 'Configure' for subsystem '{}' as OS modifier is not required",
                    self.name()
                );
                return Ok(());
            }
        }
    }
}

impl OsConfigSubsystem {
    /// Build OS Modifier configuration and call OS Modifier on servicing types
    /// that require a reboot (A/B update or clean install).
    fn configure_for_reboot(&self, ctx: &EngineContext) -> Result<(), TridentError> {
        let mut os_modifier_config = OSModifierConfig::default();

        if !ctx.spec.os.users.is_empty() {
            debug!("Setting up users");
            os_modifier_config.users =
                users::set_up_users(&ctx.spec.os.users).structured(ServicingError::SetUpUsers)?;
        }

        if ctx.spec.os.hostname.is_some() {
            debug!("Setting up hostname");
            os_modifier_config.hostname = ctx.spec.os.hostname.clone();
        } else if should_carry_over_hostname(ctx) {
            // If no hostname is provided during A/B Update, carry forward the existing machine
            // hostname into the new root
            debug!("Carrying over hostname");
            os_modifier_config.hostname = self.prev_hostname.clone();
        }

        if !ctx.spec.os.modules.is_empty() {
            debug!("Setting up kernel modules");
            os_modifier_config.modules = ctx.spec.os.modules.to_vec();
        }

        if !ctx.spec.os.services.enable.is_empty()
            || !ctx.spec.os.services.disable.is_empty()
            || !ctx.spec.os.sysexts.is_empty()
            || !ctx.spec.os.confexts.is_empty()
        {
            debug!("Setting up services");
            let mut services = ctx.spec.os.services.clone();

            if !ctx.spec.os.sysexts.is_empty() {
                debug!("Enabling {SYSTEMD_SYSEXT} service");
                services.enable.push(SYSTEMD_SYSEXT.to_string());
            }

            if !ctx.spec.os.confexts.is_empty() {
                debug!("Enabling {SYSTEMD_CONFEXT} service");
                services.enable.push(SYSTEMD_CONFEXT.to_string());
            }

            os_modifier_config.services = Some(services);
        }

        if !ctx
            .spec
            .os
            .kernel_command_line
            .extra_command_line
            .is_empty()
        {
            debug!(
                "Setting up kernel command line: [{}]",
                ctx.spec
                    .os
                    .kernel_command_line
                    .extra_command_line
                    .join(", ")
            );
            os_modifier_config.kernel_command_line = Some(ctx.spec.os.kernel_command_line.clone());
        }

        // If we have a UKI image, update SELinux mode here since it cannot be set via kernel
        // command line.
        if ctx.is_uki()? && ctx.spec.os.selinux.mode.is_some() {
            debug!("Updating SELinux config");
            os_modifier_config.selinux = Some(ctx.spec.os.selinux.clone());
        }

        osmodifier::modify_os(&OsModifierContext::default(), &os_modifier_config)
            .structured(ServicingError::RunOsModifier)
    }

    /// Build OS Modifier configuration and call OS Modifier on runtime update.
    fn configure_runtime_update(&self, ctx: &EngineContext) -> Result<(), TridentError> {
        let mut services = Services::default();

        // Enable systemd-sysext and systemd-confext services if necessary.
        // Note: these services are not disabled, even if there are no sysexts or
        // confexts in the OS config, to mitigate side-effects on extension
        // images that are not tracked by Trident.
        if !ctx.spec.os.sysexts.is_empty() {
            debug!("Enabling {SYSTEMD_SYSEXT} service");
            services.enable.push(SYSTEMD_SYSEXT.to_string());
        }
        if !ctx.spec.os.confexts.is_empty() {
            debug!("Enabling {SYSTEMD_CONFEXT} service");
            services.enable.push(SYSTEMD_CONFEXT.to_string());
        }

        if !is_default(&services) {
            let os_modifier_config = OSModifierConfig {
                services: Some(services),
                ..Default::default()
            };
            return osmodifier::modify_os(&OsModifierContext::default(), &os_modifier_config)
                .structured(ServicingError::RunOsModifier);
        }
        Ok(())
    }
}

#[derive(Default, Debug)]
pub struct MosConfigSubsystem;
impl Subsystem for MosConfigSubsystem {
    fn name(&self) -> &'static str {
        "mos-config"
    }

    fn validate_host_config(&self, ctx: &EngineContext) -> Result<(), TridentError> {
        if ctx.servicing_type != ServicingType::CleanInstall {
            debug!(
                "Skipping step 'Validate' for subsystem '{}' during servicing type '{:?}'",
                self.name(),
                ctx.servicing_type
            );
            return Ok(());
        }

        // OS modifier is now a library crate, no external binary needed.
        if mos_config_requires_os_modifier(&ctx.spec.management_os) {
            // Validation still passes — we just don't need to check for a binary.
            debug!("MOS config requires OS modifications (now handled by library)");
        }

        Ok(())
    }

    fn prepare(&mut self, ctx: &EngineContext) -> Result<(), TridentError> {
        if ctx.is_stream_image {
            debug!("Skipping MOS config preparation during stream-image");
            return Ok(());
        }

        if ctx.servicing_type != ServicingType::CleanInstall {
            debug!(
                "Skipping step 'Prepare' for subsystem '{}' during servicing type '{:?}'",
                self.name(),
                ctx.servicing_type
            );
            return Ok(());
        }

        if !ctx.spec.management_os.users.is_empty() {
            info!("Setting up users for management OS");
            let os_modifier_config = OSModifierConfig {
                users: users::set_up_users(&ctx.spec.management_os.users)
                    .structured(ServicingError::SetUpUsers)?,
                ..Default::default()
            };
            osmodifier::modify_os(&OsModifierContext::default(), &os_modifier_config)
                .structured(ServicingError::RunOsModifier)?;

            // If the config enables SSH for any MOS user, then we changed the
            // SSHD config, meaning we need to restart SSHD.
            if ctx
                .spec
                .management_os
                .users
                .iter()
                .any(|u| u.ssh_mode != SshMode::Block)
            {
                // Try to restart sshd. If it fails, log the error but don't
                // break the deployment.
                debug!("Users with SSH access were added to MOS, restarting sshd.");
                if let Err(err) =
                    osutils::systemd::restart_unit("sshd").context("Failed to restart sshd in MOS")
                {
                    error!("{err:?}");
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{
        fs,
        os::unix::fs::{symlink, MetadataExt, PermissionsExt},
        path::{Path, PathBuf},
    };

    use osutils::osrelease::OsRelease;
    use tempfile::tempdir;
    use trident_api::{
        config::{
            Extension, HostConfiguration, KernelCommandLine, ManagementOs, Module, Os, Password,
            Selinux, Services, UefiFallbackMode, User,
        },
        constants::internal_params::{DISABLE_HOSTNAME_CARRY_OVER, DISABLE_MACHINE_ID_CARRY_OVER},
        error::TridentError,
        primitives::hash::Sha384Hash,
        status::ServicingType,
    };
    use url::Url;

    use crate::engine::EngineContext;

    fn acl_os_release() -> OsRelease {
        let mut os_release = OsRelease::EMPTY;
        os_release.id = Some("azurelinux".to_string());
        os_release.variant_id = Some("azurecontainerlinux".to_string());
        os_release
    }

    fn assert_copy_machine_id_error(result: Result<(), TridentError>) {
        let error = result.expect_err("copy should fail");
        assert_eq!(error.subkind(), Some("copy-machine-id"));
    }

    #[test]
    fn test_os_changes_required_reboot() {
        use super::os_changes_required;

        // Manually create an empty EngineContext struct. This is the same as
        // EngineContext::default(), but this way it will break if the struct
        // changes in the future, forcing us to update this test.
        let mk_ctx = || EngineContext {
            servicing_type: ServicingType::CleanInstall,
            spec: HostConfiguration {
                os: Os {
                    netplan: None,
                    selinux: Selinux::default(),
                    users: vec![],
                    additional_files: vec![],
                    hostname: None,
                    modules: vec![],
                    services: Services::default(),
                    kernel_command_line: KernelCommandLine::default(),
                    sysexts: vec![],
                    confexts: vec![],
                    uefi_fallback: UefiFallbackMode::default(),
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let mut ctx = mk_ctx();
        assert!(!os_changes_required(&ctx));

        ctx.spec.os.users.push(User {
            name: "test".to_string(),
            password: Password::Locked,
            ..Default::default()
        });
        assert!(os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.spec.os.hostname = Some("test".to_string());
        assert!(os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.spec.os.modules.push(Module {
            name: "test".to_string(),
            ..Default::default()
        });
        assert!(os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.spec.os.services = Services {
            enable: vec!["enabled-test".to_string()],
            disable: vec!["disabled-test".to_string()],
        };
        assert!(os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.spec.os.kernel_command_line = KernelCommandLine {
            extra_command_line: vec!["test".to_string()],
        };
        assert!(os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.spec.os.sysexts = vec![Extension {
            url: Url::parse("https://example.com/test.raw").unwrap(),
            sha384: Sha384Hash::from("a".repeat(96)),
            path: Some(PathBuf::from("/var/lib/extensions/test.raw")),
        }];
        assert!(os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.spec.os.confexts = vec![Extension {
            url: Url::parse("https://example.com/test.raw").unwrap(),
            sha384: Sha384Hash::from("a".repeat(96)),
            path: Some(PathBuf::from("/var/lib/confexts/test.raw")),
        }];
        assert!(os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.servicing_type = ServicingType::AbUpdate;
        assert!(os_changes_required(&ctx));
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        assert!(!os_changes_required(&ctx));
    }

    #[test]
    fn test_os_changes_required_runtime_update_sysexts() {
        use super::os_changes_required;

        // Manually create an empty EngineContext struct. This is the same as
        // EngineContext::default(), but this way it will break if the struct
        // changes in the future, forcing us to update this test.
        let mk_ctx = || EngineContext {
            servicing_type: ServicingType::RuntimeUpdate,
            spec: HostConfiguration {
                os: Os {
                    netplan: None,
                    selinux: Selinux::default(),
                    users: vec![],
                    additional_files: vec![],
                    hostname: None,
                    modules: vec![],
                    services: Services::default(),
                    kernel_command_line: KernelCommandLine::default(),
                    sysexts: vec![],
                    confexts: vec![],
                    uefi_fallback: UefiFallbackMode::default(),
                },
                ..Default::default()
            },
            spec_old: HostConfiguration {
                os: Os {
                    netplan: None,
                    selinux: Selinux::default(),
                    users: vec![],
                    additional_files: vec![],
                    hostname: None,
                    modules: vec![],
                    services: Services::default(),
                    kernel_command_line: KernelCommandLine::default(),
                    sysexts: vec![],
                    confexts: vec![],
                    uefi_fallback: UefiFallbackMode::default(),
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let mut ctx = mk_ctx();
        assert!(!os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.spec.os.sysexts = vec![Extension {
            url: Url::parse("https://example.com/test.raw").unwrap(),
            sha384: Sha384Hash::from("a".repeat(96)),
            path: Some(PathBuf::from("/var/lib/extensions/test.raw")),
        }];
        ctx.spec_old.os.sysexts = vec![Extension {
            url: Url::parse("https://example.com/test.raw").unwrap(),
            sha384: Sha384Hash::from("a".repeat(96)),
            path: Some(PathBuf::from("/var/lib/extensions/test.raw")),
        }];
        // No change to the sysexts so OS Modifier not required
        assert!(!os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.spec_old.os.sysexts = vec![Extension {
            url: Url::parse("https://example.com/test.raw").unwrap(),
            sha384: Sha384Hash::from("a".repeat(96)),
            path: Some(PathBuf::from("/var/lib/extensions/test.raw")),
        }];
        // Sysext removed in new spec so OS Modifier is not required
        assert!(!os_changes_required(&ctx));

        ctx.spec.os.sysexts = vec![Extension {
            url: Url::parse("https://example.com/test.raw").unwrap(),
            sha384: Sha384Hash::from("a".repeat(96)),
            path: Some(PathBuf::from("/var/lib/extensions/test.raw")),
        }];
        ctx.spec_old.os.sysexts = vec![];
        // Sysexts newly added so OS Modifier is required
        assert!(os_changes_required(&ctx));
    }

    #[test]
    fn test_os_changes_required_runtime_update_confexts() {
        use super::os_changes_required;

        // Manually create an empty EngineContext struct. This is the same as
        // EngineContext::default(), but this way it will break if the struct
        // changes in the future, forcing us to update this test.
        let mk_ctx = || EngineContext {
            servicing_type: ServicingType::RuntimeUpdate,
            spec: HostConfiguration {
                os: Os {
                    netplan: None,
                    selinux: Selinux::default(),
                    users: vec![],
                    additional_files: vec![],
                    hostname: None,
                    modules: vec![],
                    services: Services::default(),
                    kernel_command_line: KernelCommandLine::default(),
                    sysexts: vec![],
                    confexts: vec![],
                    uefi_fallback: UefiFallbackMode::default(),
                },
                ..Default::default()
            },
            spec_old: HostConfiguration {
                os: Os {
                    netplan: None,
                    selinux: Selinux::default(),
                    users: vec![],
                    additional_files: vec![],
                    hostname: None,
                    modules: vec![],
                    services: Services::default(),
                    kernel_command_line: KernelCommandLine::default(),
                    sysexts: vec![],
                    confexts: vec![],
                    uefi_fallback: UefiFallbackMode::default(),
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let mut ctx = mk_ctx();
        assert!(!os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.spec.os.confexts = vec![Extension {
            url: Url::parse("https://example.com/test.raw").unwrap(),
            sha384: Sha384Hash::from("a".repeat(96)),
            path: Some(PathBuf::from("/var/lib/confexts/test.raw")),
        }];
        ctx.spec_old.os.confexts = vec![Extension {
            url: Url::parse("https://example.com/test.raw").unwrap(),
            sha384: Sha384Hash::from("a".repeat(96)),
            path: Some(PathBuf::from("/var/lib/confexts/test.raw")),
        }];
        // No change to the confexts so OS Modifier not required
        assert!(!os_changes_required(&ctx));

        ctx = mk_ctx();
        ctx.spec_old.os.confexts = vec![Extension {
            url: Url::parse("https://example.com/test.raw").unwrap(),
            sha384: Sha384Hash::from("a".repeat(96)),
            path: Some(PathBuf::from("/var/lib/confexts/test.raw")),
        }];
        // Confext removed in new spec so OS Modifier is not required
        assert!(!os_changes_required(&ctx));

        ctx.spec.os.confexts = vec![Extension {
            url: Url::parse("https://example.com/test.raw").unwrap(),
            sha384: Sha384Hash::from("a".repeat(96)),
            path: Some(PathBuf::from("/var/lib/confexts/test.raw")),
        }];
        ctx.spec_old.os.confexts = vec![];
        // Confexts newly added so OS Modifier is required
        assert!(os_changes_required(&ctx));
    }

    #[test]
    fn test_mos_config_requires_os_modifier() {
        use super::mos_config_requires_os_modifier;

        // Manually create an empty ManagementOs struct. This is the same as
        // ManagementOs::default(), but this way it will break if the struct
        // changes in the future, forcing us to update this test.
        let mut mos = ManagementOs {
            users: vec![],
            netplan: None,
        };
        assert!(!mos_config_requires_os_modifier(&mos));

        mos.users.push(User {
            name: "test".to_string(),
            password: Password::Locked,
            ..Default::default()
        });
        assert!(mos_config_requires_os_modifier(&mos));
    }

    #[test]
    fn test_should_carry_over_hostname() {
        use super::should_carry_over_hostname;

        let mut ctx = EngineContext::default();
        assert!(
            !should_carry_over_hostname(&ctx),
            "Empty context should not carry over hostname"
        );

        ctx.servicing_type = ServicingType::AbUpdate;
        assert!(
            should_carry_over_hostname(&ctx),
            "Empty AbUpdate context should carry over hostname"
        );

        let mut acl_os_release = OsRelease::EMPTY;
        acl_os_release.id = Some("azurelinux".to_string());
        acl_os_release.variant_id = Some("azurecontainerlinux".to_string());
        ctx.host_os_release = acl_os_release;
        assert!(
            !should_carry_over_hostname(&ctx),
            "ACL AbUpdate context should not carry over hostname"
        );

        ctx.host_os_release = OsRelease::EMPTY;
        ctx.spec
            .internal_params
            .set_flag(DISABLE_HOSTNAME_CARRY_OVER);
        assert!(
            !should_carry_over_hostname(&ctx),
            "Empty AbUpdate context with internal_flag.DISABLE_HOSTNAME_CARRY_OVER should not carry over hostname"
        );
    }

    #[test]
    fn test_should_carry_over_machine_id_policy() {
        let mut ctx = EngineContext::default();
        assert!(!should_carry_over_machine_id(&ctx));

        ctx.servicing_type = ServicingType::AbUpdate;
        assert!(should_carry_over_machine_id(&ctx));

        ctx.host_os_release = acl_os_release();
        assert!(!should_carry_over_machine_id(&ctx));

        ctx.host_os_release = OsRelease::EMPTY;
        ctx.spec
            .internal_params
            .set_flag(DISABLE_MACHINE_ID_CARRY_OVER);
        assert!(!should_carry_over_machine_id(&ctx));
    }

    #[test]
    fn test_copy_machine_id_replaces_hard_link_alias_safely() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let destination = tmp.path().join("destination");
        fs::write(&source, b"machine-id").unwrap();
        fs::hard_link(&source, &destination).unwrap();

        copy_machine_id(&source, &destination).unwrap();

        assert_eq!(fs::read(&source).unwrap(), b"machine-id");
        assert_eq!(fs::read(&destination).unwrap(), b"machine-id");
        assert_ne!(
            fs::metadata(&source).unwrap().ino(),
            fs::metadata(&destination).unwrap().ino()
        );
    }

    #[test]
    fn test_copy_machine_id_uses_source_permissions() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let destination = tmp.path().join("destination");
        fs::write(&source, b"machine-id").unwrap();
        fs::write(&destination, b"old-id").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o444)).unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o600)).unwrap();

        copy_machine_id(&source, &destination).unwrap();

        assert_eq!(fs::read(&destination).unwrap(), b"machine-id");
        assert_eq!(
            fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
            0o444
        );
    }

    #[test]
    fn test_copy_machine_id_keeps_symlink_chains_and_updates_final_target() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let target = tmp.path().join("target");
        let second_link = tmp.path().join("second-link");
        let first_link = tmp.path().join("first-link");
        fs::write(&source, b"new-id").unwrap();
        fs::write(&target, b"old-id").unwrap();
        symlink("target", &second_link).unwrap();
        symlink(&second_link, &first_link).unwrap();
        let target_before = fs::symlink_metadata(&target).unwrap().ino();

        copy_machine_id(&source, &first_link).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"new-id");
        assert_eq!(fs::read_link(&first_link).unwrap(), second_link);
        assert_eq!(fs::read_link(&second_link).unwrap(), Path::new("target"));
        assert_ne!(fs::metadata(&target).unwrap().ino(), target_before);
    }

    #[test]
    fn test_copy_machine_id_resolves_cross_directory_links_from_each_link_parent() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let links = tmp.path().join("links");
        let middle = tmp.path().join("middle");
        let final_dir = middle.join("targets");
        let decoy_dir = links.join("targets");
        fs::create_dir_all(&final_dir).unwrap();
        fs::create_dir_all(&decoy_dir).unwrap();
        fs::write(&source, b"new-id").unwrap();

        let final_target = final_dir.join("machine-id");
        let decoy = decoy_dir.join("machine-id");
        fs::write(&final_target, b"old-final").unwrap();
        fs::write(&decoy, b"old-decoy").unwrap();

        let absolute_chain = links.join("absolute-chain");
        let middle_link = middle.join("relative-link");
        symlink(&middle_link, &absolute_chain).unwrap();
        symlink("targets/machine-id", &middle_link).unwrap();

        copy_machine_id(&source, &absolute_chain).unwrap();

        assert_eq!(fs::read(&final_target).unwrap(), b"new-id");
        assert_eq!(fs::read(&decoy).unwrap(), b"old-decoy");
        assert_eq!(fs::read_link(&absolute_chain).unwrap(), middle_link);
        assert_eq!(
            fs::read_link(middle_link).unwrap(),
            Path::new("targets/machine-id")
        );

        let dangling_start = links.join("dangling-chain");
        let dangling_middle = middle.join("dangling-link");
        symlink(&dangling_middle, &dangling_start).unwrap();
        symlink("targets/new-machine-id", &dangling_middle).unwrap();

        copy_machine_id(&source, &dangling_start).unwrap();

        assert_eq!(
            fs::read(final_dir.join("new-machine-id")).unwrap(),
            b"new-id"
        );
        assert_eq!(fs::read(&decoy).unwrap(), b"old-decoy");
        assert_eq!(fs::read_link(dangling_start).unwrap(), dangling_middle);
        assert_eq!(
            fs::read_link(dangling_middle).unwrap(),
            Path::new("targets/new-machine-id")
        );
    }

    #[test]
    fn test_copy_machine_id_creates_dangling_chained_symlink_target() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        fs::write(&source, b"new-id").unwrap();
        symlink("second", &first).unwrap();
        symlink("created-id", &second).unwrap();

        copy_machine_id(&source, &first).unwrap();

        assert_eq!(fs::read(tmp.path().join("created-id")).unwrap(), b"new-id");
        assert_eq!(fs::read_link(first).unwrap(), Path::new("second"));
        assert_eq!(fs::read_link(second).unwrap(), Path::new("created-id"));
    }

    #[test]
    fn test_copy_machine_id_creates_dangling_relative_symlink_target() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let link_parent = tmp.path().join("links");
        fs::create_dir(&link_parent).unwrap();
        fs::write(&source, b"new-id").unwrap();
        let dangling = link_parent.join("dangling");
        symlink("../created-id", &dangling).unwrap();

        copy_machine_id(&source, &dangling).unwrap();

        assert_eq!(fs::read(tmp.path().join("created-id")).unwrap(), b"new-id");
        assert_eq!(fs::read_link(dangling).unwrap(), Path::new("../created-id"));
    }

    #[test]
    fn test_copy_machine_id_handles_symlinked_parent_before_dotdot() {
        use osutils::path::join_relative;

        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let nested = tmp.path().join("elsewhere/nested");
        fs::create_dir_all(&nested).unwrap();
        let jump = tmp.path().join("jump");
        symlink(&nested, &jump).unwrap();
        let kernel_target = tmp.path().join("elsewhere/target");
        let lexical_target = tmp.path().join("target");
        fs::write(&source, b"new-id").unwrap();
        fs::write(&kernel_target, b"old-kernel").unwrap();
        fs::write(&lexical_target, b"old-lexical").unwrap();

        copy_machine_id(&source, &join_relative(tmp.path(), "jump/../target")).unwrap();

        assert_eq!(fs::read(kernel_target).unwrap(), b"new-id");
        assert_eq!(fs::read(lexical_target).unwrap(), b"old-lexical");
    }

    #[test]
    fn test_copy_machine_id_supports_exact_source_path_and_reports_failures() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        fs::write(&source, b"machine-id").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o444)).unwrap();

        copy_machine_id(&source, &source).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"machine-id");
        assert_eq!(
            fs::metadata(&source).unwrap().permissions().mode() & 0o777,
            0o444
        );

        assert_copy_machine_id_error(copy_machine_id(
            &tmp.path().join("missing-source"),
            &tmp.path().join("destination"),
        ));
        assert_copy_machine_id_error(copy_machine_id(
            &source,
            &tmp.path().join("missing-parent/destination"),
        ));
    }

    #[test]
    fn test_copy_machine_id_maps_atomic_writer_failure_without_corrupting_destination() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let destination = tmp.path().join("destination");
        fs::write(&source, b"new-id").unwrap();
        fs::write(&destination, b"original-id").unwrap();

        let result = copy_machine_id_with_writer(
            &source,
            &destination,
            |resolved_path, contents, _permissions| {
                assert_eq!(resolved_path, destination);
                assert_eq!(contents, b"new-id");
                Err(std::io::Error::other("injected atomic writer failure").into())
            },
        );

        assert_copy_machine_id_error(result);
        assert_eq!(fs::read(destination).unwrap(), b"original-id");
    }

    #[test]
    fn test_copy_machine_id_rejects_trailing_slash_symlink_without_modifying_target() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let target = tmp.path().join("target");
        let link = tmp.path().join("link");
        fs::write(&source, b"new-id").unwrap();
        fs::write(&target, b"original-id").unwrap();
        symlink("target/", &link).unwrap();

        assert_copy_machine_id_error(copy_machine_id(&source, &link));
        assert_eq!(fs::read(target).unwrap(), b"original-id");
        assert_eq!(fs::read_link(link).unwrap(), Path::new("target/"));
    }

    #[test]
    fn test_copy_machine_id_rejects_symlink_cycles_and_unusable_dangling_chains() {
        let tmp = tempdir().unwrap();
        let source = tmp.path().join("source");
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        let dangling_first = tmp.path().join("dangling-first");
        let dangling_second = tmp.path().join("dangling-second");
        fs::write(&source, b"new-id").unwrap();
        symlink("second", &first).unwrap();
        symlink("first", &second).unwrap();
        symlink("dangling-second", &dangling_first).unwrap();
        symlink("missing-parent/target", &dangling_second).unwrap();

        assert_copy_machine_id_error(copy_machine_id(&source, &first));
        assert_copy_machine_id_error(copy_machine_id(&source, &dangling_first));
        assert_eq!(fs::read_link(&first).unwrap(), Path::new("second"));
        assert_eq!(fs::read_link(&second).unwrap(), Path::new("first"));
        assert_eq!(
            fs::read_link(&dangling_first).unwrap(),
            Path::new("dangling-second")
        );
        assert_eq!(
            fs::read_link(&dangling_second).unwrap(),
            Path::new("missing-parent/target")
        );
    }

    #[test]
    fn test_osconfig_provision_skips_machine_id_copy_for_acl() {
        let ctx = EngineContext {
            servicing_type: ServicingType::AbUpdate,
            host_os_release: acl_os_release(),
            ..Default::default()
        };
        let mut subsystem = OsConfigSubsystem::default();
        let mount_path = Path::new("/a/nonexistent/mount/path");

        assert!(subsystem.provision(&ctx, mount_path).is_ok());
        assert!(!mount_path.exists());
    }

    #[test]
    fn test_non_acl_ab_update_provision_carries_machine_id_and_hostname() {
        let tmp = tempdir().unwrap();
        let mount = tmp.path().join("mount");
        fs::create_dir_all(mount.join("etc")).unwrap();
        let source = tmp.path().join("source-machine-id");
        let hostname = tmp.path().join("hostname");
        fs::write(&source, b"machine-id").unwrap();
        fs::write(&hostname, "preserved-host\n").unwrap();
        let ctx = EngineContext {
            servicing_type: ServicingType::AbUpdate,
            ..Default::default()
        };
        let mut subsystem = OsConfigSubsystem::default();

        provision_os_config(&mut subsystem, &ctx, &mount, &source, &hostname).unwrap();

        assert_eq!(
            fs::read(mount.join("etc/machine-id")).unwrap(),
            b"machine-id"
        );
        assert_eq!(subsystem.prev_hostname.as_deref(), Some("preserved-host"));
    }

    #[test]
    fn test_disabling_machine_id_carry_over_does_not_disable_hostname_carry_over() {
        let tmp = tempdir().unwrap();
        let mount = tmp.path().join("mount");
        fs::create_dir_all(mount.join("etc")).unwrap();
        let source = tmp.path().join("source-machine-id");
        let hostname = tmp.path().join("hostname");
        fs::write(&source, b"machine-id").unwrap();
        fs::write(&hostname, "preserved-host\n").unwrap();
        let mut ctx = EngineContext {
            servicing_type: ServicingType::AbUpdate,
            ..Default::default()
        };
        ctx.spec
            .internal_params
            .set_flag(DISABLE_MACHINE_ID_CARRY_OVER);
        let mut subsystem = OsConfigSubsystem::default();

        provision_os_config(&mut subsystem, &ctx, &mount, &source, &hostname).unwrap();

        assert!(!mount.join("etc/machine-id").exists());
        assert_eq!(subsystem.prev_hostname.as_deref(), Some("preserved-host"));
    }

    /// Verify that OsConfigSubsystem::provision returns Ok immediately when
    /// is_stream_image is true, even when the servicing type would
    /// normally trigger filesystem operations (machine-id copy, hostname
    /// carry-over).
    #[test]
    fn test_osconfig_provision_skipped_during_stream_image() {
        use std::path::Path;

        let ctx = EngineContext {
            is_stream_image: true,
            servicing_type: ServicingType::AbUpdate,
            spec: HostConfiguration {
                os: Os {
                    hostname: Some("should-not-be-copied".to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };

        let mut subsystem = OsConfigSubsystem {
            prev_hostname: None,
        };
        // With is_stream_image=true the guard returns Ok(()) before
        // attempting fs::copy of /etc/machine-id, which would fail in a
        // unit-test environment.
        let result = subsystem.provision(&ctx, Path::new("/nonexistent/mount"));
        assert!(
            result.is_ok(),
            "provision should succeed (skip) during stream-image"
        );
        assert!(
            subsystem.prev_hostname.is_none(),
            "hostname carry-over should not run during stream-image"
        );
    }

    /// Verify that OsConfigSubsystem::configure returns Ok immediately when
    /// is_stream_image is true, even when os_changes_required would be
    /// true.
    #[test]
    fn test_osconfig_configure_skipped_during_stream_image() {
        use super::{OsConfigSubsystem, Subsystem};

        let ctx = EngineContext {
            is_stream_image: true,
            servicing_type: ServicingType::CleanInstall,
            spec: HostConfiguration {
                os: Os {
                    users: vec![User {
                        name: "test-user".to_string(),
                        password: Password::Locked,
                        ..Default::default()
                    }],
                    hostname: Some("test-host".to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };

        let mut subsystem = OsConfigSubsystem {
            prev_hostname: None,
        };
        // With is_stream_image=true the guard returns Ok(()) before
        // calling osmodifier::modify_os, which would fail in a unit-test
        // environment.
        let result = subsystem.configure(&ctx);
        assert!(
            result.is_ok(),
            "configure should succeed (skip) during stream-image"
        );
    }

    /// Verify that MosConfigSubsystem::prepare returns Ok immediately when
    /// is_stream_image is true, even when management_os.users would
    /// normally trigger osmodifier calls and sshd restart.
    #[test]
    fn test_mosconfig_prepare_skipped_during_stream_image() {
        use super::{MosConfigSubsystem, Subsystem};

        let ctx = EngineContext {
            is_stream_image: true,
            servicing_type: ServicingType::CleanInstall,
            spec: HostConfiguration {
                management_os: ManagementOs {
                    users: vec![User {
                        name: "mos-user".to_string(),
                        password: Password::Locked,
                        ..Default::default()
                    }],
                    netplan: None,
                },
                ..Default::default()
            },
            ..Default::default()
        };

        let mut subsystem = MosConfigSubsystem;
        // With is_stream_image=true the guard returns Ok(()) before
        // calling osmodifier::modify_os, which would fail in a unit-test
        // environment.
        let result = subsystem.prepare(&ctx);
        assert!(
            result.is_ok(),
            "prepare should succeed (skip) during stream-image"
        );
    }
}

#[cfg(feature = "functional-test")]
#[cfg_attr(not(test), allow(unused_imports))]
mod functional_test {
    use super::*;

    use pytest_gen::functional_test;
    use trident_api::config::{HostConfiguration, Os};

    #[functional_test(feature = "helpers")]
    fn test_os_config_configure_hostname_clean_install() {
        // Get current system hostname
        let prev_hostname = fs::read_to_string(HOSTNAME_PATH)
            .unwrap()
            .trim()
            .to_string();

        // Create EngineContext
        let ctx = EngineContext {
            servicing_type: ServicingType::CleanInstall,
            spec: HostConfiguration {
                os: Os {
                    hostname: Some("custom-hostname".into()),
                    ..Default::default()
                },
                ..Default::default()
            },
            is_uki: Some(false),
            ..Default::default()
        };
        assert!(os_changes_required(&ctx));

        // Configure OsConfig subsystem (osmodifier is now a library, no binary mount needed)
        let mut os_config_subsystem = OsConfigSubsystem::default();
        let _ = os_config_subsystem.configure(&ctx);

        // Check that hostname has updated
        assert_eq!(
            fs::read_to_string(Path::new("/etc/hostname")).unwrap(),
            "custom-hostname"
        );

        // Clean up and revert to previous hostname
        fs::write(HOSTNAME_PATH, prev_hostname.clone()).unwrap();
        assert_eq!(
            fs::read_to_string(Path::new("/etc/hostname")).unwrap(),
            prev_hostname
        );
    }

    #[functional_test(feature = "helpers")]
    fn test_os_config_configure_hostname_ab_update() {
        // Get current system hostname
        let prev_hostname = fs::read_to_string(HOSTNAME_PATH)
            .unwrap()
            .trim()
            .to_string();

        // Create EngineContext with no hostname specified
        let ctx = EngineContext {
            servicing_type: ServicingType::AbUpdate,
            is_uki: Some(false),
            ..Default::default()
        };
        assert!(os_changes_required(&ctx));

        // Configure OsConfig subsystem and set prev_hostname parameter
        // (osmodifier is now a library, no binary mount needed)
        let mut os_config_subsystem = OsConfigSubsystem {
            prev_hostname: Some("carry-over-hostname".into()),
        };
        let _ = os_config_subsystem.configure(&ctx);

        // Check that hostname has updated
        assert_eq!(
            fs::read_to_string(Path::new("/etc/hostname")).unwrap(),
            "carry-over-hostname"
        );

        // Clean up and revert to previous hostname
        fs::write(HOSTNAME_PATH, prev_hostname.clone()).unwrap();
        assert_eq!(
            fs::read_to_string(Path::new("/etc/hostname")).unwrap(),
            prev_hostname
        );
    }
}
