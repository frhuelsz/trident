//! Validates file-based MSHV support and retained-slot compatibility.

use std::path::Path;

use anyhow::{anyhow, ensure, Context, Error};

use osutils::{container, sysfs};
use sysdefs::arch::SystemArchitecture;
use trident_api::{
    constants::ESP_EFI_DIRECTORY,
    error::{InvalidInputError, ReportError, TridentError},
    status::ServicingType,
};

use crate::{
    engine::{
        boot::{self, mshv as boot_mshv},
        EngineContext,
    },
    osimage::bootloader::Bootloader,
};

/// Checks file-based MSHV support and A/B layout compatibility before staging.
///
/// Streamed deployments are skipped. Declared MSHV images require an x86-64
/// build, an ACL UKI, and no PCR-bound encryption. All file-based A/B updates
/// must match the retained slot's MSHV mode, using the host ESP when containerized.
/// Does not modify boot files or validate the running hypervisor.
pub(super) fn validate_configuration(ctx: &EngineContext) -> Result<(), TridentError> {
    if ctx.is_stream_image {
        return Ok(());
    }
    if ctx.bootloader().is_some_and(Bootloader::uses_mshv) {
        // The required bootloader files currently support only x86-64.
        if !SystemArchitecture::current().is_x64()
            || !ctx.image_distro().is_acl()
            || !ctx.is_uki()?
        {
            return Err(TridentError::with_source(
                InvalidInputError::InvalidBootConfiguration,
                anyhow!("Slot-owned MSHV requires an x86-64 ACL UKI image"),
            ));
        }
        if ctx
            .spec
            .storage
            .encryption
            .as_ref()
            .is_some_and(|encryption| !encryption.pcrs.is_empty())
        {
            return Err(TridentError::with_source(
                InvalidInputError::InvalidBootConfiguration,
                anyhow!("Slot-owned MSHV TPM/PCR-bound encryption is not validated"),
            ));
        }
    }
    if ctx.servicing_type == ServicingType::AbUpdate {
        validate_overlay_index(ctx, sysfs::overlay_index_enabled)
            .structured(InvalidInputError::InvalidBootConfiguration)?;
        let esp_path = container::get_host_relative_path(ctx.esp_mount_path.clone())?;
        validate_transition(ctx, &esp_path)
            .structured(InvalidInputError::InvalidBootConfiguration)?;
    }
    Ok(())
}

/// Rejects an enabled OverlayFS index for retained-upper A/B updates on ACL MSHV hosts.
fn validate_overlay_index(
    ctx: &EngineContext,
    read_index: impl FnOnce() -> Result<bool, Error>,
) -> Result<(), Error> {
    if ctx.servicing_type != ServicingType::AbUpdate
        || !ctx.host_os_release.get_distro().is_acl()
        || !ctx.bootloader().is_some_and(Bootloader::uses_mshv)
    {
        return Ok(());
    }

    ensure!(
        !read_index()?,
        "OverlayFS index must be disabled; boot with overlay.index=off"
    );
    Ok(())
}

/// Requires an A/B candidate's MSHV metadata to match the retained boot tree.
///
/// `esp_path` must identify the host ESP. The retained directory comes from
/// the installation index and active A/B volume, not the fallback BOOT tree.
/// Non-A/B operations are skipped; missing volume selection, malformed MSHV
/// components, inspection errors or a mode change fail validation.
fn validate_transition(ctx: &EngineContext, esp_path: &Path) -> Result<(), Error> {
    if ctx.servicing_type != ServicingType::AbUpdate {
        return Ok(());
    }
    let active_volume = ctx
        .ab_active_volume
        .context("A/B active volume is not set")?;
    let active_boot_dir = esp_path
        .join(ESP_EFI_DIRECTORY)
        .join(boot::make_esp_dir_name(ctx.install_index, active_volume));
    ensure!(
        boot_mshv::has_slot_mshv_boot_components(&active_boot_dir)?
            == ctx.bootloader().is_some_and(Bootloader::uses_mshv),
        "Changing slot-owned MSHV mode on an existing installation is not supported"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{cell::Cell, fs, io};

    use tempfile::TempDir;

    use osutils::osrelease::{OsRelease, AZURE_CONTAINER_LINUX_VARIANT_ID, AZURE_LINUX_DISTRO_ID};
    use sysdefs::tpm2::Pcr;
    use trident_api::{config::Encryption, status::AbVolumeSelection};

    use crate::{
        engine::{boot::mshv::MSHV_SLOT_BOOT_FILES, Subsystem},
        osimage::{bootloader::BootloaderType, mock::MockOsImage},
        subsystems::esp::EspSubsystem,
    };

    fn overlay_index_context(
        servicing_type: ServicingType,
        acl_host: bool,
        mshv_bootloader: bool,
    ) -> EngineContext {
        let mut ctx = EngineContext {
            servicing_type,
            host_os_release: if acl_host {
                OsRelease {
                    id: Some(AZURE_LINUX_DISTRO_ID.into()),
                    variant_id: Some(AZURE_CONTAINER_LINUX_VARIANT_ID.into()),
                    ..Default::default()
                }
            } else {
                OsRelease::default()
            },
            ..Default::default()
        };
        ctx.bootloader = Some(Bootloader::new(
            if mshv_bootloader {
                BootloaderType::EfitreeloaderMshvSystemdBoot
            } else {
                BootloaderType::SystemdBoot
            },
            None,
        ));
        ctx
    }

    #[test]
    fn overlay_index_probe_runs_only_for_acl_mshv_ab_updates() {
        for servicing_type in [
            ServicingType::CleanInstall,
            ServicingType::RuntimeUpdate,
            ServicingType::AbUpdate,
        ] {
            for acl_host in [false, true] {
                for mshv_bootloader in [false, true] {
                    let applies =
                        servicing_type == ServicingType::AbUpdate && acl_host && mshv_bootloader;
                    let ctx = overlay_index_context(servicing_type, acl_host, mshv_bootloader);
                    let called = Cell::new(false);
                    let result = validate_overlay_index(&ctx, || {
                        called.set(true);
                        Ok(true)
                    });
                    assert_eq!(
                        called.get(),
                        applies,
                        "unexpected probe invocation for {servicing_type:?}, ACL={acl_host}, MSHV={mshv_bootloader}"
                    );
                    assert_eq!(
                        result.is_err(),
                        applies,
                        "unexpected validation result for {servicing_type:?}, ACL={acl_host}, MSHV={mshv_bootloader}"
                    );
                }
            }
        }
    }

    #[test]
    fn overlay_index_validation_preserves_probe_errors_and_handles_both_values() {
        let ctx = overlay_index_context(ServicingType::AbUpdate, true, true);

        let io_error = io::Error::other("sysfs read failed");
        let error = validate_overlay_index(&ctx, || Err(anyhow!(io_error))).unwrap_err();
        assert!(error.is::<io::Error>());
        assert!(error.to_string().contains("sysfs read failed"));

        let error = validate_overlay_index(&ctx, || Err(anyhow!("invalid parameter"))).unwrap_err();
        assert!(error.to_string().contains("invalid parameter"));

        assert!(validate_overlay_index(&ctx, || Ok(false)).is_ok());

        let error = validate_overlay_index(&ctx, || Ok(true)).unwrap_err();
        assert!(error.to_string().contains("overlay.index=off"));
    }

    #[test]
    fn configuration_wires_overlay_index_before_transition_with_boot_error_classification() {
        let source = include_str!("mshv.rs");
        let ab_branch = source
            .find("if ctx.servicing_type == ServicingType::AbUpdate {")
            .expect("validate_configuration must retain its A/B branch");
        let branch = &source[ab_branch..];
        let overlay_check = branch
            .find("validate_overlay_index(ctx, sysfs::overlay_index_enabled)")
            .expect("A/B branch must invoke the real OverlayFS probe");
        let structured_error = branch[overlay_check..]
            .find(".structured(InvalidInputError::InvalidBootConfiguration)?;")
            .expect("OverlayFS validation failures must be boot configuration errors");
        let host_esp = branch
            .find("container::get_host_relative_path")
            .expect("A/B branch must resolve the host ESP");
        let transition = branch
            .find("validate_transition(ctx, &esp_path)")
            .expect("A/B branch must validate the retained-slot transition");

        assert!(overlay_check < structured_error);
        assert!(structured_error < host_esp);
        assert!(host_esp < transition);
    }

    /// Only file-based deployment of metadata-declared MSHV images receives these restrictions.
    #[test]
    fn rejects_unsupported_mshv_images_without_affecting_other_images() {
        let image = MockOsImage {
            os_release: OsRelease {
                id: Some(AZURE_LINUX_DISTRO_ID.into()),
                variant_id: Some(AZURE_CONTAINER_LINUX_VARIANT_ID.into()),
                ..Default::default()
            },
            is_uki: true,
            ..MockOsImage::new()
        };
        let mut ctx = EngineContext {
            is_stream_image: true,
            is_uki: Some(true),
            servicing_type: ServicingType::CleanInstall,
            ..Default::default()
        }
        .with_image(image);
        assert!(validate_configuration(&ctx).is_ok());
        ctx.bootloader = Some(Bootloader::new(
            BootloaderType::EfitreeloaderMshvSystemdBoot,
            None,
        ));
        assert!(validate_configuration(&ctx).is_ok());
        ctx.is_stream_image = false;
        assert_eq!(
            validate_configuration(&ctx).is_ok(),
            SystemArchitecture::current().is_x64(),
        );
        ctx.spec.storage.encryption = Some(Encryption {
            pcrs: vec![Pcr::Pcr4],
            ..Default::default()
        });
        assert!(validate_configuration(&ctx).is_err());
        ctx.is_stream_image = true;
        assert!(validate_configuration(&ctx).is_ok());
    }

    /// Source metadata must match the retained slot, including non-default slots.
    #[test]
    fn rejects_mshv_layout_changes() {
        for retained_mshv in [false, true] {
            let esp = TempDir::new().unwrap();
            if retained_mshv {
                for name in MSHV_SLOT_BOOT_FILES {
                    let path = esp.path().join("EFI/AZL2B").join(name);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, b"payload").unwrap();
                }
            }
            let mut ctx = EngineContext {
                servicing_type: ServicingType::AbUpdate,
                install_index: 1,
                ab_active_volume: Some(AbVolumeSelection::VolumeB),
                esp_mount_path: esp.path().to_path_buf(),
                is_uki: Some(true),
                ..Default::default()
            }
            .with_image(MockOsImage {
                os_release: OsRelease {
                    id: Some(AZURE_LINUX_DISTRO_ID.into()),
                    variant_id: Some(AZURE_CONTAINER_LINUX_VARIANT_ID.into()),
                    ..Default::default()
                },
                is_uki: true,
                ..MockOsImage::new()
            });
            for requested_mshv in [false, true] {
                let bootloader_type = if requested_mshv {
                    BootloaderType::EfitreeloaderMshvSystemdBoot
                } else {
                    BootloaderType::SystemdBoot
                };
                ctx.bootloader = Some(Bootloader::new(bootloader_type, None));
                assert_eq!(
                    EspSubsystem.validate_host_config(&ctx).is_ok(),
                    retained_mshv == requested_mshv
                        && (!requested_mshv || SystemArchitecture::current().is_x64())
                );
            }
            ctx.is_stream_image = true;
            EspSubsystem.validate_host_config(&ctx).unwrap();
            ctx.is_stream_image = false;
            ctx.bootloader = Some(Bootloader::new(BootloaderType::SystemdBoot, None));
            ctx.servicing_type = ServicingType::RuntimeUpdate;
            EspSubsystem.validate_host_config(&ctx).unwrap();
        }
    }
}
