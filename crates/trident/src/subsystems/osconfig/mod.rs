use std::{fs, path::Path};

use anyhow::Context;
use log::{debug, error, info, warn};

use osutils::{osmodifier::OSModifierConfig, path};
use trident_api::{
    config::{ManagementOs, SshMode},
    constants::internal_params::DISABLE_HOSTNAME_CARRY_OVER,
    error::{ExecutionEnvironmentMisconfigurationError, ReportError, ServicingError, TridentError},
    status::ServicingType,
};

use crate::{
    engine::{EngineContext, Subsystem, REQUIRES_REBOOT, RUNS_ON_ALL},
    OS_MODIFIER_BINARY_PATH, OS_MODIFIER_NEWROOT_PATH,
};

mod users;

/// Path to the machine-id file, as expected by SystemD.
const MACHINE_ID_PATH: &str = "/etc/machine-id";

/// Path to hostname.
const HOSTNAME_PATH: &str = "/etc/hostname";

/// SystemD service for merging sysexts.
const SYSTEMD_SYSEXT: &str = "systemd-sysext";

/// SystemD service for merging confexts.
const SYSTEMD_CONFEXT: &str = "systemd-confext";

/// Returns whether the given OS configuration requires changes to be made to the OS.
fn os_changes_required(ctx: &EngineContext) -> bool {
    let os_config = &ctx.spec.os;
    match ctx.servicing_type {
        ServicingType::CleanInstall | ServicingType::AbUpdate => {
            !os_config.users.is_empty()
                || os_config.hostname.is_some()
                || !os_config.modules.is_empty()
                || !os_config.services.enable.is_empty()
                || !os_config.services.disable.is_empty()
                || !os_config.kernel_command_line.extra_command_line.is_empty()
                || should_carry_over_hostname(ctx)
                || !os_config.sysexts.is_empty()
                || !os_config.confexts.is_empty()
        }
        ServicingType::RuntimeUpdate => {
            (!os_config.sysexts.is_empty() && ctx.spec_old.os.sysexts.is_empty())
                || (!os_config.confexts.is_empty() && ctx.spec_old.os.confexts.is_empty())
        }
        _ => false,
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
    !ctx.spec
        .internal_params
        .get_flag(DISABLE_HOSTNAME_CARRY_OVER)
        && ctx.servicing_type == ServicingType::AbUpdate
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

    fn runs_on(&self, ctx: &EngineContext) -> &[ServicingType] {
        if runtime_update_sufficient(ctx) {
            return RUNS_ON_ALL;
        }
        REQUIRES_REBOOT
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

    fn validate_host_config(&self, ctx: &EngineContext) -> Result<(), TridentError> {
        // If the os-modifier binary is required but not present, return an error.
        if os_changes_required(ctx) && !Path::new(OS_MODIFIER_BINARY_PATH).exists() {
            return Err(TridentError::new(
                ExecutionEnvironmentMisconfigurationError::FindOSModifierBinary {
                    binary_path: OS_MODIFIER_BINARY_PATH.to_string(),
                    config: self.name().to_string(),
                },
            ));
        }

        Ok(())
    }

    #[tracing::instrument(name = "osconfig_provision", skip_all)]
    fn provision(&mut self, ctx: &EngineContext, mount_path: &Path) -> Result<(), TridentError> {
        if ctx.servicing_type == ServicingType::AbUpdate {
            // Copy the current machine-id to the target root mount point to
            // preserve machine identity across servicing.
            let dest_machine_id_path = path::join_relative(mount_path, MACHINE_ID_PATH);
            fs::copy(MACHINE_ID_PATH, dest_machine_id_path)
                .structured(ServicingError::CopyMachineId)?;

            // Save the current hostname to carry forward into the updated volume.
            if should_carry_over_hostname(ctx) {
                self.prev_hostname = Some(
                    fs::read_to_string(HOSTNAME_PATH)
                        .structured(ServicingError::ReadHostname {
                            path: HOSTNAME_PATH.into(),
                        })?
                        .trim()
                        .to_string(),
                );
            }
        }

        Ok(())
    }

    #[tracing::instrument(name = "osconfig_configuration", skip_all)]
    fn configure(&mut self, ctx: &EngineContext) -> Result<(), TridentError> {
        configure_os_modifier_with(ctx, self.prev_hostname.as_deref(), |config, path| {
            config
                .call_os_modifier(path)
                .structured(ServicingError::RunOsModifier)
        })
    }
}

/// Configures OS changes and invokes OS Modifier through the supplied runner.
///
/// Keeping the runner private allows unit tests to observe the same decision,
/// configuration, and executable path used by production without executing the binary.
fn configure_os_modifier_with(
    ctx: &EngineContext,
    prev_hostname: Option<&str>,
    run_os_modifier: impl FnOnce(&OSModifierConfig, &Path) -> Result<(), TridentError>,
) -> Result<(), TridentError> {
    if !os_changes_required(ctx) {
        debug!(
            "Skipping step 'Configure' for subsystem 'os-config' during servicing type '{:?}'",
            ctx.servicing_type
        );
        return Ok(());
    }

    if ctx.is_uki()? && ctx.storage_graph.root_fs_is_verity() {
        error!("Skipping OS configuration changes requested in Host Configuration because UKI root-verity is in use.");
        return Ok(());
    }

    let mut os_modifier_config = OSModifierConfig::default();
    if ctx.servicing_type == ServicingType::RuntimeUpdate {
        let mut services = trident_api::config::Services::default();
        if !ctx.spec.os.sysexts.is_empty() {
            services.enable.push(SYSTEMD_SYSEXT.to_string());
        }
        if !ctx.spec.os.confexts.is_empty() {
            services.enable.push(SYSTEMD_CONFEXT.to_string());
        }
        os_modifier_config.services = Some(services);
    } else {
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
            os_modifier_config.hostname = prev_hostname.map(str::to_string);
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
    }

    let os_modifier_path = if ctx.servicing_type == ServicingType::RuntimeUpdate {
        Path::new(OS_MODIFIER_BINARY_PATH)
    } else {
        Path::new(OS_MODIFIER_NEWROOT_PATH)
    };
    run_os_modifier(&os_modifier_config, os_modifier_path)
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

        // If the os-modifier binary is required but not present, return an error.
        if mos_config_requires_os_modifier(&ctx.spec.management_os)
            && !Path::new(OS_MODIFIER_BINARY_PATH).exists()
        {
            return Err(TridentError::new(
                ExecutionEnvironmentMisconfigurationError::FindOSModifierBinary {
                    binary_path: OS_MODIFIER_BINARY_PATH.to_string(),
                    config: self.name().to_string(),
                },
            ));
        }

        Ok(())
    }

    fn prepare(&mut self, ctx: &EngineContext) -> Result<(), TridentError> {
        if ctx.servicing_type != ServicingType::CleanInstall {
            debug!(
                "Skipping step 'Prepare' for subsystem '{}' during servicing type '{:?}'",
                self.name(),
                ctx.servicing_type
            );
            return Ok(());
        }

        // Get the path to the os-modifier binary. We've already validated that
        // it exists when required in 'validate_host_config'.
        let os_modifier_path = Path::new(OS_MODIFIER_BINARY_PATH);

        if !ctx.spec.management_os.users.is_empty() {
            info!("Setting up users for management OS");
            let os_modifier_config = OSModifierConfig {
                users: users::set_up_users(&ctx.spec.management_os.users)
                    .structured(ServicingError::SetUpUsers)?,
                ..Default::default()
            };
            os_modifier_config
                .call_os_modifier(os_modifier_path)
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
    use std::path::PathBuf;

    use osutils::osmodifier::OSModifierConfig;
    use trident_api::{
        config::{
            HostConfiguration, KernelCommandLine, ManagementOs, Module, Password, Services, User,
        },
        status::ServicingType,
    };

    use crate::{engine::EngineContext, OS_MODIFIER_BINARY_PATH, OS_MODIFIER_NEWROOT_PATH};

    use super::{configure_os_modifier_with, os_changes_required};

    fn extension() -> trident_api::config::Extension {
        serde_yaml::from_str(
            "url: https://example.com/extension.raw\nsha384: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n",
        )
        .unwrap()
    }

    fn context(servicing_type: ServicingType) -> EngineContext {
        EngineContext {
            servicing_type,
            is_uki: Some(false),
            ..Default::default()
        }
    }

    #[derive(Debug)]
    struct Invocation {
        path: PathBuf,
        users: bool,
        hostname: Option<String>,
        modules: bool,
        services: Option<Services>,
        kernel_command_line: bool,
        selinux: bool,
    }

    fn run_recorded(ctx: &EngineContext, prev_hostname: Option<&str>) -> Vec<Invocation> {
        let mut invocations = Vec::new();
        configure_os_modifier_with(ctx, prev_hostname, |config: &OSModifierConfig, path| {
            invocations.push(Invocation {
                path: path.to_path_buf(),
                users: !config.users.is_empty(),
                hostname: config.hostname.clone(),
                modules: !config.modules.is_empty(),
                services: config.services.clone(),
                kernel_command_line: config.kernel_command_line.is_some(),
                selinux: config.selinux.is_some(),
            });
            Ok(())
        })
        .unwrap();
        invocations
    }

    fn assert_services(ctx: &EngineContext, expected_enable: &[&str], expected_disable: &[&str]) {
        let invocations = run_recorded(ctx, None);
        assert_eq!(invocations.len(), 1);
        let invocation = &invocations[0];
        let expected_path = if ctx.servicing_type == ServicingType::RuntimeUpdate {
            OS_MODIFIER_BINARY_PATH
        } else {
            OS_MODIFIER_NEWROOT_PATH
        };
        assert_eq!(invocation.path, PathBuf::from(expected_path));
        assert_eq!(
            invocation.services,
            Some(Services {
                enable: expected_enable.iter().map(|s| (*s).to_string()).collect(),
                disable: expected_disable.iter().map(|s| (*s).to_string()).collect(),
            })
        );
    }

    #[test]
    fn test_os_changes_required_by_servicing_type() {
        let mut ctx = context(ServicingType::CleanInstall);
        assert!(!os_changes_required(&ctx));
        ctx.spec.os.users.push(User {
            name: "test".to_string(),
            password: Password::Locked,
            ..Default::default()
        });
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::CleanInstall);
        ctx.spec.os.hostname = Some("test".to_string());
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::CleanInstall);
        ctx.spec.os.modules.push(Module {
            name: "test".to_string(),
            ..Default::default()
        });
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::CleanInstall);
        ctx.spec.os.services.enable.push("enabled-test".to_string());
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::CleanInstall);
        ctx.spec
            .os
            .services
            .disable
            .push("disabled-test".to_string());
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::CleanInstall);
        ctx.spec.os.kernel_command_line = KernelCommandLine {
            extra_command_line: vec!["test".to_string()],
        };
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::CleanInstall);
        ctx.spec.os.sysexts.push(extension());
        assert!(os_changes_required(&ctx));
        let mut ctx = context(ServicingType::CleanInstall);
        ctx.spec.os.confexts.push(extension());
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::AbUpdate);
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        assert!(!os_changes_required(&ctx));

        // Check every legacy A/B trigger without the default hostname carry-over masking it.
        let mut ctx = context(ServicingType::AbUpdate);
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        ctx.spec.os.users.push(User {
            name: "test".to_string(),
            password: Password::Locked,
            ..Default::default()
        });
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::AbUpdate);
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        ctx.spec.os.hostname = Some("test".to_string());
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::AbUpdate);
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        ctx.spec.os.modules.push(Module {
            name: "test".to_string(),
            ..Default::default()
        });
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::AbUpdate);
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        ctx.spec.os.services.enable.push("enabled-test".to_string());
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::AbUpdate);
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        ctx.spec
            .os
            .services
            .disable
            .push("disabled-test".to_string());
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::AbUpdate);
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        ctx.spec.os.kernel_command_line = KernelCommandLine {
            extra_command_line: vec!["test".to_string()],
        };
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::AbUpdate);
        assert!(os_changes_required(&ctx));
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        assert!(!os_changes_required(&ctx));

        let mut ctx = context(ServicingType::AbUpdate);
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        ctx.spec.os.sysexts.push(extension());
        assert!(os_changes_required(&ctx));
        let mut ctx = context(ServicingType::AbUpdate);
        ctx.spec.internal_params = serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        ctx.spec.os.confexts.push(extension());
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::RuntimeUpdate);
        ctx.spec.os.sysexts.push(extension());
        assert!(os_changes_required(&ctx));
        let mut ctx = context(ServicingType::RuntimeUpdate);
        ctx.spec.os.confexts.push(extension());
        assert!(os_changes_required(&ctx));

        let mut ctx = context(ServicingType::RuntimeUpdate);
        ctx.spec.os.sysexts.push(extension());
        ctx.spec_old.os.sysexts.push(extension());
        assert!(!os_changes_required(&ctx));
        let mut ctx = context(ServicingType::RuntimeUpdate);
        ctx.spec_old.os.sysexts.push(extension());
        assert!(!os_changes_required(&ctx));

        let mut ctx = context(ServicingType::RuntimeUpdate);
        ctx.spec.os.confexts.push(extension());
        ctx.spec_old.os.confexts.push(extension());
        assert!(!os_changes_required(&ctx));
        let mut ctx = context(ServicingType::RuntimeUpdate);
        ctx.spec_old.os.confexts.push(extension());
        assert!(!os_changes_required(&ctx));

        let mut ctx = context(ServicingType::RuntimeUpdate);
        ctx.spec.os.hostname = Some("ignored".to_string());
        ctx.spec.os.modules.push(Module::default());
        ctx.spec.os.services.enable.push("ignored".to_string());
        ctx.spec
            .os
            .kernel_command_line
            .extra_command_line
            .push("ignored".to_string());
        assert!(!os_changes_required(&ctx));

        let mut ctx = context(ServicingType::NoActiveServicing);
        ctx.spec.os.sysexts.push(extension());
        ctx.spec.os.confexts.push(extension());
        assert!(!os_changes_required(&ctx));
        assert!(run_recorded(&ctx, None).is_empty());
    }

    #[test]
    fn test_extension_services_are_configured_per_servicing_type() {
        for servicing_type in [ServicingType::CleanInstall, ServicingType::AbUpdate] {
            let mut sysext_ctx = context(servicing_type);
            sysext_ctx.spec.os.sysexts.push(extension());
            if servicing_type == ServicingType::AbUpdate {
                sysext_ctx.spec.internal_params =
                    serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
            }
            assert_services(&sysext_ctx, &["systemd-sysext"], &[]);

            let mut confext_ctx = context(servicing_type);
            confext_ctx.spec.os.confexts.push(extension());
            if servicing_type == ServicingType::AbUpdate {
                confext_ctx.spec.internal_params =
                    serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
            }
            assert_services(&confext_ctx, &["systemd-confext"], &[]);
        }

        let mut both_ctx = context(ServicingType::AbUpdate);
        both_ctx.spec.internal_params =
            serde_yaml::from_str("disableHostnameCarryOver: true").unwrap();
        both_ctx.spec.os.sysexts.push(extension());
        both_ctx.spec.os.confexts.push(extension());
        assert_services(&both_ctx, &["systemd-sysext", "systemd-confext"], &[]);
    }

    #[test]
    fn test_runtime_update_invocations_only_enable_configured_extensions() {
        let mut sysext_ctx = context(ServicingType::RuntimeUpdate);
        sysext_ctx.spec.os.sysexts.push(extension());
        sysext_ctx.spec.os.hostname = Some("ignored".to_string());
        sysext_ctx
            .spec
            .os
            .services
            .disable
            .push("ignored".to_string());
        let calls = run_recorded(&sysext_ctx, None);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].path, PathBuf::from("/usr/bin/osmodifier"));
        assert_eq!(
            calls[0].services.as_ref().unwrap().enable,
            ["systemd-sysext"]
        );
        assert!(calls[0].services.as_ref().unwrap().disable.is_empty());
        assert!(calls[0].hostname.is_none());
        assert!(!calls[0].users && !calls[0].modules);
        assert!(!calls[0].kernel_command_line && !calls[0].selinux);

        let mut confext_ctx = context(ServicingType::RuntimeUpdate);
        confext_ctx.spec.os.confexts.push(extension());
        assert_services(&confext_ctx, &["systemd-confext"], &[]);

        let mut both_ctx = context(ServicingType::RuntimeUpdate);
        both_ctx.spec.os.sysexts.push(extension());
        both_ctx.spec.os.confexts.push(extension());
        assert_services(&both_ctx, &["systemd-sysext", "systemd-confext"], &[]);

        // One new kind admits the runtime operation; enables cover both new non-empty lists.
        let mut cross_kind_ctx = context(ServicingType::RuntimeUpdate);
        cross_kind_ctx.spec.os.sysexts.push(extension());
        cross_kind_ctx.spec.os.confexts.push(extension());
        cross_kind_ctx.spec_old.os.confexts.push(extension());
        assert!(os_changes_required(&cross_kind_ctx));
        assert_services(&cross_kind_ctx, &["systemd-sysext", "systemd-confext"], &[]);
    }

    #[test]
    fn test_runtime_update_skips_os_modifier_for_unchanged_removed_or_empty_extensions() {
        let cases = [
            (vec![extension()], vec![extension()], vec![], vec![]),
            (vec![extension()], vec![], vec![], vec![]),
            (vec![], vec![], vec![extension()], vec![extension()]),
            (vec![], vec![], vec![extension()], vec![]),
            (vec![extension()], vec![], vec![extension()], vec![]),
            (vec![], vec![], vec![], vec![]),
        ];
        for (old_sysexts, new_sysexts, old_confexts, new_confexts) in cases {
            let mut ctx = context(ServicingType::RuntimeUpdate);
            ctx.spec_old.os.sysexts = old_sysexts;
            ctx.spec.os.sysexts = new_sysexts;
            ctx.spec_old.os.confexts = old_confexts;
            ctx.spec.os.confexts = new_confexts;
            assert!(!os_changes_required(&ctx));
            assert!(run_recorded(&ctx, None).is_empty());
        }
    }

    #[test]
    fn test_legacy_install_and_ab_update_configuration_is_preserved() {
        let mut clean_ctx = context(ServicingType::CleanInstall);
        clean_ctx.spec.os.hostname = Some("clean-host".to_string());
        clean_ctx.spec.os.modules.push(Module {
            name: "test-module".to_string(),
            ..Default::default()
        });
        clean_ctx.spec.os.services = Services {
            enable: vec!["enabled-test".to_string()],
            disable: vec!["disabled-test".to_string()],
        };
        clean_ctx.spec.os.kernel_command_line = KernelCommandLine {
            extra_command_line: vec!["test-kernel-arg".to_string()],
        };
        let clean_calls = run_recorded(&clean_ctx, None);
        assert_eq!(clean_calls.len(), 1);
        assert_eq!(clean_calls[0].path, PathBuf::from("/tmp/osmodifier"));
        assert!(!clean_calls[0].users);
        assert_eq!(clean_calls[0].hostname.as_deref(), Some("clean-host"));
        assert!(clean_calls[0].modules);
        assert_eq!(
            clean_calls[0].services,
            Some(Services {
                enable: vec!["enabled-test".to_string()],
                disable: vec!["disabled-test".to_string()],
            })
        );
        assert!(clean_calls[0].kernel_command_line);

        let mut ab_ctx = context(ServicingType::AbUpdate);
        ab_ctx.spec.os.modules.push(Module {
            name: "test-module".to_string(),
            ..Default::default()
        });
        ab_ctx
            .spec
            .os
            .services
            .enable
            .push("enabled-test".to_string());
        ab_ctx.spec.os.kernel_command_line = KernelCommandLine {
            extra_command_line: vec!["test-kernel-arg".to_string()],
        };
        let ab_calls = run_recorded(&ab_ctx, Some("carried-host"));
        assert_eq!(ab_calls.len(), 1);
        assert_eq!(ab_calls[0].path, PathBuf::from("/tmp/osmodifier"));
        assert!(!ab_calls[0].users);
        assert_eq!(ab_calls[0].hostname.as_deref(), Some("carried-host"));
        assert!(ab_calls[0].modules);
        assert_eq!(
            ab_calls[0].services.as_ref().unwrap().enable,
            ["enabled-test"]
        );
        assert!(ab_calls[0].kernel_command_line);
    }

    #[test]
    fn test_uki_root_verity_skips_all_os_modifier_invocations() {
        let config: HostConfiguration = serde_yaml::from_str(include_str!(
            "../../../../../tests/e2e_tests/trident_configurations/root-verity/trident-config.yaml"
        ))
        .unwrap();
        let storage_graph = config.storage.build_graph().unwrap();
        assert!(storage_graph.root_fs_is_verity());

        for servicing_type in [
            ServicingType::CleanInstall,
            ServicingType::AbUpdate,
            ServicingType::RuntimeUpdate,
        ] {
            let mut ctx = context(servicing_type);
            ctx.spec.os.sysexts.push(extension());
            ctx.spec.storage = config.storage.clone();
            ctx.storage_graph = storage_graph.clone();
            ctx.is_uki = Some(true);
            assert!(os_changes_required(&ctx));
            assert!(run_recorded(&ctx, None).is_empty());
        }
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
}

#[cfg(feature = "functional-test")]
#[cfg_attr(not(test), allow(unused_imports))]
mod functional_test {
    use super::*;

    use sys_mount::{MountBuilder, MountFlags, Unmount, UnmountFlags};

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

        fs::write(OS_MODIFIER_NEWROOT_PATH, b"").unwrap();
        let _mount = MountBuilder::default()
            .flags(MountFlags::BIND)
            .mount(OS_MODIFIER_BINARY_PATH, OS_MODIFIER_NEWROOT_PATH)
            .unwrap()
            .into_unmount_drop(UnmountFlags::empty());

        // Configure OsConfig subsystem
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

        fs::write(OS_MODIFIER_NEWROOT_PATH, b"").unwrap();
        let _mount = MountBuilder::default()
            .flags(MountFlags::BIND)
            .mount(OS_MODIFIER_BINARY_PATH, OS_MODIFIER_NEWROOT_PATH)
            .unwrap()
            .into_unmount_drop(UnmountFlags::empty());

        // Configure OsConfig subsystem and set prev_hostname parameter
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
