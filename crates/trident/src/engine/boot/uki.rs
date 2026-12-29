use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Context, Error};
use const_format::formatcp;
use log::{debug, trace};
use procfs::sys::kernel::Version;

use osutils::efivar;
use osutils::path::join_relative;
use trident_api::error::{
    InternalError, ReportError, ServicingError, TridentError, TridentResultExt,
};
use trident_api::{
    constants::{ESP_EFI_DIRECTORY, ESP_MOUNT_POINT_PATH},
    status::AbVolumeSelection,
};

use crate::engine::EngineContext;

/// Temporary name for the UKI file before renaming.
pub const TMP_UKI_NAME: &str = "vmlinuz-0.efi.staged";
/// Temporary name for the UKI addon directory before renaming.
const TMP_UKI_ADDON_DIR_NAME: &str = "vmlinuz-0.efi.staged.extra.d";
pub const UKI_DIRECTORY: &str = formatcp!("{ESP_EFI_DIRECTORY}/Linux");

/// Returns the addon directory adjacent to a UKI.
fn uki_addon_dir(uki_path: &Path) -> PathBuf {
    let mut addon_dir_name = uki_path.file_name().unwrap_or_default().to_os_string();
    addon_dir_name.push(".extra.d");
    uki_path.with_file_name(addon_dir_name)
}

fn remove_path_if_exists(path: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => {
            fs::remove_dir_all(path).context(format!("Failed to remove '{}'", path.display()))
        }
        Ok(_) => fs::remove_file(path).context(format!("Failed to remove '{}'", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context(format!("Failed to inspect '{}'", path.display())),
    }
}

/// Returns the UKI file suffix, given the current active volume and install index.
fn uki_suffix(ctx: &EngineContext) -> String {
    match ctx.ab_active_volume {
        Some(AbVolumeSelection::VolumeA) => format!("azlb{}.efi", ctx.install_index),
        None | Some(AbVolumeSelection::VolumeB) => format!("azla{}.efi", ctx.install_index),
    }
}

/// Return whether there is a staged UKI file on the ESP.
pub fn is_staged(esp_dir_path: &Path) -> bool {
    esp_dir_path.join(UKI_DIRECTORY).join(TMP_UKI_NAME).exists()
}

/// Copies the UKI file from the mounted image to the ESP directory.
pub fn stage_uki_on_esp(temp_mount_dir: &Path, mount_point: &Path) -> Result<(), Error> {
    let uki_source_dir = temp_mount_dir.join(UKI_DIRECTORY);
    let ukis: Vec<_> = uki_source_dir
        .read_dir()
        .context("Could not read UKI directory")?
        .collect::<Result<Vec<_>, _>>()
        .context("Failed while reading UKI directory")?
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();

    ensure!(!ukis.is_empty(), "No UKI files found within the image");
    ensure!(ukis.len() == 1, "Multiple UKI files found within the image");

    let dest_path = join_relative(mount_point, ESP_MOUNT_POINT_PATH)
        .join(UKI_DIRECTORY)
        .join(TMP_UKI_NAME);
    debug!("Staging UKI file at '{}'", dest_path.display());
    fs::copy(&ukis[0], dest_path).context("Failed to copy UKI to the ESP")?;

    let staged_addon_dir = join_relative(mount_point, ESP_MOUNT_POINT_PATH)
        .join(UKI_DIRECTORY)
        .join(TMP_UKI_ADDON_DIR_NAME);
    let source_addon_dir = uki_addon_dir(&ukis[0]);
    if source_addon_dir.exists() {
        ensure!(
            source_addon_dir.is_dir(),
            "UKI addon path '{}' is not a directory",
            source_addon_dir.display()
        );

        remove_path_if_exists(&staged_addon_dir)?;
        fs::create_dir(&staged_addon_dir).context(format!(
            "Failed to create staged UKI addon directory '{}'",
            staged_addon_dir.display()
        ))?;

        for entry in
            fs::read_dir(&source_addon_dir).context("Could not read UKI addon directory")?
        {
            let entry = entry.context("Failed while reading UKI addon directory")?;
            let source_path = entry.path();
            if source_path.is_file() && entry.file_name().to_string_lossy().ends_with(".addon.efi")
            {
                fs::copy(&source_path, staged_addon_dir.join(entry.file_name())).context(
                    format!("Failed to copy UKI addon '{}'", source_path.display()),
                )?;
            }
        }
    } else {
        remove_path_if_exists(&staged_addon_dir)?;
    }

    Ok(())
}

/// Prepares the ESP directory structure required for UKI boot.
pub fn prepare_esp_for_uki(root_mount_point: &Path) -> Result<(), Error> {
    let esp_root_path = join_relative(root_mount_point, ESP_MOUNT_POINT_PATH);
    let esp_uki_directory = esp_root_path.join(UKI_DIRECTORY);

    fs::create_dir_all(&esp_uki_directory)
        .context(format!("Failed to create '{UKI_DIRECTORY}' on the ESP"))?;

    fs::create_dir_all(esp_root_path.join("loader"))
        .context("Failed to create directory loader")?;
    fs::write(esp_root_path.join("loader/entries.srel"), "type1\n")
        .context("Failed to write entries.srel")?;

    Ok(())
}

/// Enumerates existing UKIs managed by Trident (defined by naming convention: vmlinuz-<index>-azl<a|b><number>.efi)
/// in the given directory, returning their indices, suffixes, and paths.
fn enumerate_trident_managed_ukis(
    esp_uki_directory: &Path,
) -> Result<Vec<(usize, String, PathBuf)>, Error> {
    let mut uki_entries = Vec::new();

    for entry in fs::read_dir(esp_uki_directory).context(format!(
        "Failed to read directory '{}'",
        esp_uki_directory.display()
    ))? {
        let entry = entry.context("Failed to read entry")?;
        if !entry.path().is_file() {
            continue;
        }
        let filename = entry.file_name();

        if let Some((index, suffix)) = filename
            .to_str()
            .and_then(|filename| filename.strip_prefix("vmlinuz-"))
            .and_then(|f| f.split_once('-'))
            .filter(|(_, suffix)| {
                suffix.contains("staged") || suffix.contains("azla") || suffix.contains("azlb")
            })
            .and_then(|(index, suffix)| Some((index.parse::<usize>().ok()?, suffix.to_string())))
        {
            uki_entries.push((index, suffix, entry.path()));
        } else {
            trace!(
                "Ignoring existing UKI file '{}' that does not match Trident naming scheme",
                entry.path().display()
            );
        }
    }

    Ok(uki_entries)
}

/// Installs the staged UKI and its addons, returning the new UKI filename.
pub fn update_uki_boot_files(
    ctx: &EngineContext,
    esp_dir_path: &Path,
) -> Result<String, TridentError> {
    let esp_uki_directory = esp_dir_path.join(UKI_DIRECTORY);
    let staged_addon_dir = esp_uki_directory.join(TMP_UKI_ADDON_DIR_NAME);
    if staged_addon_dir.exists() {
        let validation: Result<(), Error> = if staged_addon_dir.is_dir() {
            Ok(())
        } else {
            Err(Error::msg(format!(
                "Staged UKI addon path '{}' is not a directory",
                staged_addon_dir.display()
            )))
        };
        validation
            .structured(ServicingError::UpdateUki)
            .message("Failed to validate staged UKI addon directory")?;
    }

    let existing_ukis = enumerate_trident_managed_ukis(&esp_uki_directory)
        .structured(ServicingError::EnumerateUkis)?;
    let uki_suffix = uki_suffix(ctx);

    let mut max_index = 99;
    for (index, suffix, path) in existing_ukis {
        if suffix == uki_suffix {
            fs::remove_file(&path)
                .structured(ServicingError::UpdateUki)
                .message(format!("Failed to remove file '{}'", path.display()))?;
            let addon_dir = uki_addon_dir(&path);
            remove_path_if_exists(&addon_dir)
                .structured(ServicingError::UpdateUki)
                .message(format!(
                    "Failed to remove UKI addon directory '{}'",
                    addon_dir.display()
                ))?;
        } else {
            max_index = max_index.max(index);
        }
    }

    let dest_path = esp_uki_directory.join(format!("vmlinuz-{}-{uki_suffix}", max_index + 1));
    let entry_name = dest_path
        .file_name() // TODO: should be `file_stem` but systemd-boot doesn't seem to be following the spec.
        .structured(InternalError::Internal("Failed to get file stem"))?
        .to_str()
        .structured(InternalError::Internal("Boot entry name isn't valid UTF-8"))?
        .to_string();
    let dest_addon_dir = uki_addon_dir(&dest_path);
    remove_path_if_exists(&dest_addon_dir)
        .structured(ServicingError::UpdateUki)
        .message(format!(
            "Failed to remove existing UKI addon path '{}'",
            dest_addon_dir.display()
        ))?;

    debug!("Renaming UKI file to '{}'", dest_path.display());
    fs::rename(esp_uki_directory.join(TMP_UKI_NAME), &dest_path)
        .structured(ServicingError::UpdateUki)
        .message("Failed to rename staged UKI")?;

    if staged_addon_dir.exists() {
        debug!(
            "Renaming UKI addon directory to '{}'",
            dest_addon_dir.display()
        );
        fs::rename(&staged_addon_dir, &dest_addon_dir)
            .structured(ServicingError::UpdateUki)
            .message("Failed to rename staged UKI addon directory")?;
    }

    Ok(entry_name)
}

/// Updates the boot order by installing the staged UKI and selecting its EFI boot entry.
pub fn update_uki_boot_order(
    ctx: &EngineContext,
    esp_dir_path: &Path,
    oneshot: bool,
) -> Result<(), TridentError> {
    let entry_name = update_uki_boot_files(ctx, esp_dir_path)?;
    if oneshot {
        debug!("Setting oneshot boot entry to '{entry_name}'");
        efivar::set_oneshot(&entry_name)?;
    } else {
        debug!("Setting default boot entry to '{entry_name}'");
        efivar::set_default(&entry_name)?;
    }
    Ok(())
}

/// Enumerates preexisting UKIs unmanaged by Trident (defined by naming convention: vmlinuz-6.6.117.1-1.azl3.efi)
/// in the given directory, returning their versions and paths.
fn enumerate_non_trident_managed_ukis(
    esp_uki_directory: &Path,
) -> Result<Vec<(Version, PathBuf)>, Error> {
    let mut non_trident_managed_ukis = Vec::new();

    for entry in fs::read_dir(esp_uki_directory).context(format!(
        "Failed to read directory '{}'",
        esp_uki_directory.display()
    ))? {
        let entry = entry.context("Failed to read entry")?;
        if !entry.path().is_file() {
            continue;
        }
        let filename = entry.file_name();

        if let Some(version) = filename
            .to_str()
            .and_then(|filename| filename.strip_prefix("vmlinuz-"))
            .filter(|f| !f.contains("azla") && !f.contains("azlb"))
            .and_then(|filename| filename.strip_suffix(".efi"))
        {
            match version.parse() {
                Ok(v) => non_trident_managed_ukis.push((v, entry.path())),
                _ => {
                    debug!(
                        "Ignoring preexisting UKI file '{}' with unparseable version '{}'",
                        entry.path().display(),
                        version
                    );
                }
            }
        } else {
            debug!(
                "Ignoring preexisting UKI file '{}' that does not match expected preexisting UKI naming scheme",
                entry.path().display()
            );
        }
    }

    Ok(non_trident_managed_ukis)
}

/// Get list of UKI files (both Trident-managed and pre-existing) and find the previous UKI to use
/// for rollback.
pub fn find_previous_uki(esp_dir_path: &Path) -> Result<PathBuf, TridentError> {
    let esp_uki_directory = esp_dir_path.join(UKI_DIRECTORY);
    debug!(
        "Searching for previous UKI in directory '{}'",
        esp_uki_directory.display()
    );
    let trident_managed_ukis = enumerate_trident_managed_ukis(&esp_uki_directory)
        .structured(ServicingError::EnumerateUkis)
        .message("Failed to enumerate Trident-managed UKIs")?;
    let mut trident_managed_uki_entries: Vec<_> = trident_managed_ukis
        .into_iter()
        .filter(|(_, suffix, _)| suffix.ends_with(".efi"))
        .collect();
    trident_managed_uki_entries.sort_by_key(|(index, _, _)| *index);
    debug!(
        "Found Trident-managed UKI entries: [{:?}]",
        trident_managed_uki_entries
    );

    let non_trident_managed_ukis = enumerate_non_trident_managed_ukis(&esp_uki_directory)
        .structured(ServicingError::EnumerateUkis)
        .message("Failed to enumerate preexisting UKIs")?;
    let mut non_trident_managed_uki_entries: Vec<_> =
        non_trident_managed_ukis.into_iter().collect();
    non_trident_managed_uki_entries.sort_by_key(|(version, _)| *version);
    debug!(
        "Found non-Trident managed UKI entries: [{:?}]",
        non_trident_managed_uki_entries
    );

    if trident_managed_uki_entries.len() >= 2 {
        // If Trident has managed more than 2 versions, return the second most recent
        let (_, _, previous_uki_entry_path) =
            &trident_managed_uki_entries[trident_managed_uki_entries.len() - 2];
        Ok(previous_uki_entry_path.clone())
    } else if trident_managed_uki_entries.len() == 1 && !non_trident_managed_uki_entries.is_empty()
    {
        // If Trident has managed 1 version and there is at least 1 preexisting UKI
        // (this is commonly the VM or offline-init case), return the most recent
        // pre-existing UKI.
        let (_, previous_uki_entry_path) =
            &non_trident_managed_uki_entries[non_trident_managed_uki_entries.len() - 1];
        Ok(previous_uki_entry_path.clone())
    } else {
        // Otherwise, there are not enough UKI entries found to perform a rollback
        Err(TridentError::new(ServicingError::ManualRollback {
            message: "Failed to find more than 1 UKI entries",
        }))
    }
}

/// Construct the previous UKI filename and set it as the default boot entry.
pub fn use_previous_uki_as_default(esp_dir_path: &Path) -> Result<(), TridentError> {
    let previous_uki_entry_path = find_previous_uki(esp_dir_path)?;
    let entry_name = previous_uki_entry_path
        .file_name()
        .structured(InternalError::Internal("Failed to get file stem"))?
        .to_str()
        .structured(InternalError::Internal("Boot entry name isn't valid UTF-8"))?;

    debug!("Setting default boot entry to previous UKI '{entry_name}'");
    efivar::set_default(entry_name)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use tempfile::tempdir;

    fn create_staged_uki(esp_root: &Path) -> PathBuf {
        let uki_dir = esp_root.join(UKI_DIRECTORY);
        fs::create_dir_all(&uki_dir).unwrap();
        let staged_uki = uki_dir.join(TMP_UKI_NAME);
        fs::write(&staged_uki, b"staged-uki").unwrap();
        staged_uki
    }

    #[test]
    fn test_uki_suffix() {
        use trident_api::status::AbVolumeSelection;

        let mut ctx = EngineContext {
            ab_active_volume: Some(AbVolumeSelection::VolumeA),
            install_index: 1,
            ..Default::default()
        };
        assert_eq!(uki_suffix(&ctx), "azlb1.efi");

        ctx.ab_active_volume = Some(AbVolumeSelection::VolumeB);
        ctx.install_index = 2;
        assert_eq!(uki_suffix(&ctx), "azla2.efi");

        ctx.ab_active_volume = None;
        ctx.install_index = 3;
        assert_eq!(uki_suffix(&ctx), "azla3.efi");
    }

    #[test]
    fn test_is_staged() {
        let mock_esp = tempdir().unwrap();
        let uki_dir = mock_esp.path().join(UKI_DIRECTORY);
        fs::create_dir_all(&uki_dir).unwrap();
        assert!(!is_staged(mock_esp.path()));

        fs::write(uki_dir.join(TMP_UKI_NAME), b"dummy").unwrap();
        assert!(is_staged(mock_esp.path()));
    }

    #[test]
    fn test_copy_uki_to_esp() {
        // Create source EFI/Linux directory and a dummy UKI file
        let temp_mount = tempdir().unwrap();
        let src_uki_dir = temp_mount.path().join("EFI/Linux");
        fs::create_dir_all(&src_uki_dir).unwrap();
        fs::write(src_uki_dir.join("dummy-uki.efi"), b"uki-content").unwrap();

        let mount_point = tempdir().unwrap();
        prepare_esp_for_uki(mount_point.path()).unwrap();

        // Should succeed when exactly one UKI file is present
        stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap();

        // Check that the file was copied to the correct destination
        let dest_uki_file = join_relative(mount_point.path(), ESP_MOUNT_POINT_PATH)
            .join(UKI_DIRECTORY)
            .join(TMP_UKI_NAME);
        assert_eq!(fs::read(&dest_uki_file).unwrap(), b"uki-content");

        // Should fail if there are multiple UKI files
        let extra_uki_file = src_uki_dir.join("another.efi");
        fs::write(&extra_uki_file, b"other").unwrap();
        let error = stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Multiple UKI files found within the image"
        );
    }

    #[test]
    fn test_stage_uki_with_addons() {
        let temp_mount = tempdir().unwrap();
        let src_uki_dir = temp_mount.path().join("EFI/Linux");
        fs::create_dir_all(&src_uki_dir).unwrap();
        let source_uki = src_uki_dir.join("dummy-uki.efi");
        fs::write(&source_uki, b"uki-content").unwrap();

        let source_addons = uki_addon_dir(&source_uki);
        fs::create_dir_all(source_addons.join("subdirectory")).unwrap();
        fs::write(source_addons.join("addon1.addon.efi"), b"addon-one").unwrap();
        fs::write(source_addons.join("addon2.addon.efi"), b"addon-two").unwrap();
        fs::write(source_addons.join("not-an-addon.txt"), b"text").unwrap();
        fs::write(source_addons.join("sneaky.efi"), b"other-efi").unwrap();
        fs::write(source_addons.join("README"), b"readme").unwrap();
        fs::write(
            source_addons.join("subdirectory/nested.addon.efi"),
            b"nested",
        )
        .unwrap();

        let mount_point = tempdir().unwrap();
        prepare_esp_for_uki(mount_point.path()).unwrap();
        let staged_addons = join_relative(mount_point.path(), ESP_MOUNT_POINT_PATH)
            .join(UKI_DIRECTORY)
            .join("vmlinuz-0.efi.staged.extra.d");
        fs::create_dir_all(&staged_addons).unwrap();
        fs::write(staged_addons.join("stale.addon.efi"), b"stale").unwrap();
        stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap();

        let esp_uki_dir =
            join_relative(mount_point.path(), ESP_MOUNT_POINT_PATH).join(UKI_DIRECTORY);
        assert_eq!(
            fs::read(esp_uki_dir.join("vmlinuz-0.efi.staged")).unwrap(),
            b"uki-content"
        );
        let mut staged_names: Vec<_> = fs::read_dir(&staged_addons)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        staged_names.sort();
        assert_eq!(staged_names, vec!["addon1.addon.efi", "addon2.addon.efi"]);
        assert_eq!(
            fs::read(staged_addons.join("addon1.addon.efi")).unwrap(),
            b"addon-one"
        );
        assert_eq!(
            fs::read(staged_addons.join("addon2.addon.efi")).unwrap(),
            b"addon-two"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_stage_uki_ignores_directories_and_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let temp_mount = tempdir().unwrap();
        let src_uki_dir = temp_mount.path().join("EFI/Linux");
        fs::create_dir_all(src_uki_dir.join("only-directory")).unwrap();
        symlink(
            src_uki_dir.join("only-directory"),
            src_uki_dir.join("directory-link"),
        )
        .unwrap();

        let mount_point = tempdir().unwrap();
        prepare_esp_for_uki(mount_point.path()).unwrap();
        let error = stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap_err();
        assert_eq!(error.to_string(), "No UKI files found within the image");

        fs::write(src_uki_dir.join("dummy-uki.efi"), b"uki-content").unwrap();
        stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap();
        let staged_uki = join_relative(mount_point.path(), ESP_MOUNT_POINT_PATH)
            .join(UKI_DIRECTORY)
            .join("vmlinuz-0.efi.staged");
        assert_eq!(fs::read(staged_uki).unwrap(), b"uki-content");
    }

    #[test]
    fn test_regular_file_at_addon_path_is_counted_as_uki_candidate() {
        let temp_mount = tempdir().unwrap();
        let src_uki_dir = temp_mount.path().join("EFI/Linux");
        fs::create_dir_all(&src_uki_dir).unwrap();
        let source_uki = src_uki_dir.join("dummy-uki.efi");
        fs::write(&source_uki, b"uki-content").unwrap();
        fs::write(uki_addon_dir(&source_uki), b"not-a-directory").unwrap();

        let mount_point = tempdir().unwrap();
        prepare_esp_for_uki(mount_point.path()).unwrap();
        let error = stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Multiple UKI files found within the image"
        );
    }

    #[test]
    fn test_consecutive_staging_attempt_without_addons_removes_stale_directory() {
        let temp_mount = tempdir().unwrap();
        let src_uki_dir = temp_mount.path().join("EFI/Linux");
        fs::create_dir_all(&src_uki_dir).unwrap();
        let source_uki = src_uki_dir.join("dummy-uki.efi");
        fs::write(&source_uki, b"uki-content").unwrap();

        let source_addons = uki_addon_dir(&source_uki);
        fs::create_dir_all(&source_addons).unwrap();
        fs::write(source_addons.join("addon.addon.efi"), b"addon").unwrap();

        let mount_point = tempdir().unwrap();
        prepare_esp_for_uki(mount_point.path()).unwrap();
        stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap();

        let staged_addons = join_relative(mount_point.path(), ESP_MOUNT_POINT_PATH)
            .join(UKI_DIRECTORY)
            .join("vmlinuz-0.efi.staged.extra.d");
        assert!(staged_addons.join("addon.addon.efi").is_file());

        fs::remove_dir_all(source_addons).unwrap();
        stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap();
        assert!(!staged_addons.exists());

        let ctx = EngineContext {
            ab_active_volume: Some(AbVolumeSelection::VolumeB),
            install_index: 1,
            ..Default::default()
        };
        assert_eq!(
            update_uki_boot_files(
                &ctx,
                &join_relative(mount_point.path(), ESP_MOUNT_POINT_PATH)
            )
            .unwrap(),
            "vmlinuz-100-azla1.efi"
        );
        assert!(!uki_addon_dir(
            &join_relative(mount_point.path(), ESP_MOUNT_POINT_PATH)
                .join(UKI_DIRECTORY)
                .join("vmlinuz-100-azla1.efi")
        )
        .exists());
    }

    #[test]
    fn test_prepare_esp_for_uki() {
        let root_mount = tempdir().unwrap();
        prepare_esp_for_uki(root_mount.path()).unwrap();

        let esp_root_path = join_relative(root_mount.path(), ESP_MOUNT_POINT_PATH);
        assert!(esp_root_path.join(UKI_DIRECTORY).exists());
        assert!(esp_root_path.join("loader").exists());
        assert!(esp_root_path.join("loader/entries.srel").exists());
        let content = fs::read_to_string(esp_root_path.join("loader/entries.srel")).unwrap();
        assert_eq!(content, "type1\n");
    }

    #[test]
    fn test_enumerate_trident_managed_ukis_empty_directory() {
        let dir = tempdir().unwrap();
        let entries = enumerate_trident_managed_ukis(dir.path()).unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn test_enumerate_trident_managed_ukis_single_valid_entry() {
        let dir = tempdir().unwrap();
        let uki_path = dir.path().join("vmlinuz-1-azla1.efi");
        File::create(&uki_path).unwrap();

        let entries = enumerate_trident_managed_ukis(dir.path()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0], (1, "azla1.efi".to_string(), uki_path));
    }

    #[test]
    fn test_enumerate_trident_managed_ukis_multiple_valid_entries() {
        let dir = tempdir().unwrap();
        let uki_path1 = dir.path().join("vmlinuz-1-azla1.efi");
        let uki_path2 = dir.path().join("vmlinuz-2-azlb2.efi");
        File::create(&uki_path1).unwrap();
        File::create(&uki_path2).unwrap();

        let mut entries = enumerate_trident_managed_ukis(dir.path()).unwrap();
        entries.sort_by_key(|e| e.0);

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], (1, "azla1.efi".to_string(), uki_path1));
        assert_eq!(entries[1], (2, "azlb2.efi".to_string(), uki_path2));
    }

    #[test]
    fn test_enumerate_trident_managed_ukis_ignores_invalid_entries() {
        let dir = tempdir().unwrap();
        let valid_uki = dir.path().join("vmlinuz-3-azla3.efi");
        let invalid_uki1 = dir.path().join("invalid-file.efi");
        let invalid_uki2 = dir.path().join("vmlinuz-noindex-azla.efi");
        File::create(&valid_uki).unwrap();
        File::create(&invalid_uki1).unwrap();
        File::create(&invalid_uki2).unwrap();

        let entries = enumerate_trident_managed_ukis(dir.path()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0], (3, "azla3.efi".to_string(), valid_uki));
    }

    #[test]
    fn test_uki_enumeration_ignores_directories() {
        let dir = tempdir().unwrap();
        let managed_uki = dir.path().join("vmlinuz-2-azla2.efi");
        File::create(&managed_uki).unwrap();
        fs::create_dir(dir.path().join("vmlinuz-500-azla1.efi.extra.d")).unwrap();
        fs::create_dir(dir.path().join("vmlinuz-900-azla1.efi")).unwrap();

        let managed = enumerate_trident_managed_ukis(dir.path()).unwrap();
        assert_eq!(managed, vec![(2, "azla2.efi".to_string(), managed_uki)]);

        let non_managed_uki = dir.path().join("vmlinuz-6.6.117.1-1.azl3.efi");
        File::create(&non_managed_uki).unwrap();
        fs::create_dir(dir.path().join("vmlinuz-6.6.118.1-1.azl3.efi")).unwrap();
        let non_managed = enumerate_non_trident_managed_ukis(dir.path()).unwrap();
        assert_eq!(non_managed.len(), 1);
        assert_eq!(non_managed[0].1, non_managed_uki);
    }

    #[test]
    fn test_update_uki_boot_files_installs_without_prior_ukis() {
        let esp_root = tempdir().unwrap();
        create_staged_uki(esp_root.path());
        let ctx = EngineContext {
            ab_active_volume: Some(AbVolumeSelection::VolumeB),
            install_index: 1,
            ..Default::default()
        };

        assert_eq!(
            update_uki_boot_files(&ctx, esp_root.path()).unwrap(),
            "vmlinuz-100-azla1.efi"
        );
        assert_eq!(
            fs::read(
                esp_root
                    .path()
                    .join(UKI_DIRECTORY)
                    .join("vmlinuz-100-azla1.efi")
            )
            .unwrap(),
            b"staged-uki"
        );
    }

    #[test]
    fn test_update_uki_boot_files_removes_same_suffix_uki_and_addons() {
        let esp_root = tempdir().unwrap();
        let uki_dir = esp_root.path().join(UKI_DIRECTORY);
        fs::create_dir_all(&uki_dir).unwrap();
        let old_uki = uki_dir.join("vmlinuz-105-azla1.efi");
        fs::write(&old_uki, b"old-uki").unwrap();
        let old_addons = uki_addon_dir(&old_uki);
        fs::create_dir_all(&old_addons).unwrap();
        fs::write(old_addons.join("old.addon.efi"), b"old-addon").unwrap();
        create_staged_uki(esp_root.path());
        let ctx = EngineContext {
            ab_active_volume: Some(AbVolumeSelection::VolumeB),
            install_index: 1,
            ..Default::default()
        };

        assert_eq!(
            update_uki_boot_files(&ctx, esp_root.path()).unwrap(),
            "vmlinuz-100-azla1.efi"
        );
        assert!(!old_uki.exists());
        assert!(!old_addons.exists());
        assert!(uki_dir.join("vmlinuz-100-azla1.efi").is_file());
    }

    #[test]
    fn test_update_uki_boot_files_uses_largest_other_suffix_index() {
        let esp_root = tempdir().unwrap();
        let uki_dir = esp_root.path().join(UKI_DIRECTORY);
        fs::create_dir_all(&uki_dir).unwrap();
        let replaced_uki = uki_dir.join("vmlinuz-100-azla1.efi");
        fs::write(&replaced_uki, b"replaced").unwrap();
        let other_uki = uki_dir.join("vmlinuz-105-azlb2.efi");
        fs::write(&other_uki, b"other").unwrap();
        create_staged_uki(esp_root.path());
        let ctx = EngineContext {
            ab_active_volume: Some(AbVolumeSelection::VolumeB),
            install_index: 1,
            ..Default::default()
        };

        assert_eq!(
            update_uki_boot_files(&ctx, esp_root.path()).unwrap(),
            "vmlinuz-106-azla1.efi"
        );
        assert!(!replaced_uki.exists());
        assert!(other_uki.is_file());
        assert!(uki_dir.join("vmlinuz-106-azla1.efi").is_file());
    }

    #[test]
    fn test_update_uki_boot_files_moves_staged_addons() {
        let esp_root = tempdir().unwrap();
        let staged_uki = create_staged_uki(esp_root.path());
        let staged_addons = uki_addon_dir(&staged_uki);
        fs::create_dir_all(&staged_addons).unwrap();
        fs::write(staged_addons.join("addon.addon.efi"), b"addon-data").unwrap();
        let ctx = EngineContext {
            ab_active_volume: Some(AbVolumeSelection::VolumeB),
            install_index: 1,
            ..Default::default()
        };

        assert_eq!(
            update_uki_boot_files(&ctx, esp_root.path()).unwrap(),
            "vmlinuz-100-azla1.efi"
        );
        let installed_addons = uki_addon_dir(
            &esp_root
                .path()
                .join(UKI_DIRECTORY)
                .join("vmlinuz-100-azla1.efi"),
        );
        assert_eq!(
            fs::read(installed_addons.join("addon.addon.efi")).unwrap(),
            b"addon-data"
        );
        assert!(!staged_addons.exists());
    }

    #[test]
    fn test_update_uki_boot_files_removes_orphan_addons_without_staged_addons() {
        let esp_root = tempdir().unwrap();
        let uki_dir = esp_root.path().join(UKI_DIRECTORY);
        fs::create_dir_all(&uki_dir).unwrap();
        let orphan_addons = uki_dir.join("vmlinuz-100-azla1.efi.extra.d");
        fs::create_dir_all(&orphan_addons).unwrap();
        fs::write(orphan_addons.join("stale.addon.efi"), b"stale").unwrap();
        create_staged_uki(esp_root.path());
        let ctx = EngineContext {
            ab_active_volume: Some(AbVolumeSelection::VolumeB),
            install_index: 1,
            ..Default::default()
        };

        assert_eq!(
            update_uki_boot_files(&ctx, esp_root.path()).unwrap(),
            "vmlinuz-100-azla1.efi"
        );
        assert!(uki_dir.join("vmlinuz-100-azla1.efi").is_file());
        assert!(!orphan_addons.exists());
    }

    #[test]
    fn test_update_uki_boot_files_replaces_orphan_addons_with_staged_addons() {
        let esp_root = tempdir().unwrap();
        let uki_dir = esp_root.path().join(UKI_DIRECTORY);
        fs::create_dir_all(&uki_dir).unwrap();
        let orphan_addons = uki_dir.join("vmlinuz-100-azla1.efi.extra.d");
        fs::create_dir_all(&orphan_addons).unwrap();
        fs::write(orphan_addons.join("stale.addon.efi"), b"stale").unwrap();

        let staged_uki = create_staged_uki(esp_root.path());
        let staged_addons = uki_addon_dir(&staged_uki);
        fs::create_dir_all(&staged_addons).unwrap();
        fs::write(staged_addons.join("fresh.addon.efi"), b"fresh").unwrap();
        let ctx = EngineContext {
            ab_active_volume: Some(AbVolumeSelection::VolumeB),
            install_index: 1,
            ..Default::default()
        };

        assert_eq!(
            update_uki_boot_files(&ctx, esp_root.path()).unwrap(),
            "vmlinuz-100-azla1.efi"
        );
        assert_eq!(
            fs::read(orphan_addons.join("fresh.addon.efi")).unwrap(),
            b"fresh"
        );
        assert!(!orphan_addons.join("stale.addon.efi").exists());
        assert!(!staged_addons.exists());
    }

    #[test]
    fn test_update_uki_boot_files_rejects_non_directory_staged_addons() {
        let esp_root = tempdir().unwrap();
        let staged_uki = create_staged_uki(esp_root.path());
        fs::write(uki_addon_dir(&staged_uki), b"not-a-directory").unwrap();
        let ctx = EngineContext {
            ab_active_volume: Some(AbVolumeSelection::VolumeB),
            install_index: 1,
            ..Default::default()
        };

        assert!(update_uki_boot_files(&ctx, esp_root.path()).is_err());
        assert!(staged_uki.is_file());
    }

    #[test]
    fn test_enumerate_trident_managed_ukis_non_numeric_index() {
        let dir = tempdir().unwrap();
        let invalid_uki = dir.path().join("vmlinuz-abc-azla.efi");
        File::create(&invalid_uki).unwrap();

        let entries = enumerate_trident_managed_ukis(dir.path()).unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn test_find_previous_uki() {
        let dir = tempdir().unwrap();
        let efi_dir = dir.path().join("EFI/Linux");
        fs::create_dir_all(&efi_dir).unwrap();

        // No UKI files in directory, should error
        assert!(find_previous_uki(dir.path()).is_err());

        let uki_path1 = efi_dir.join("vmlinuz-100-azla1.efi");
        File::create(&uki_path1).unwrap();
        // 1 UKI file in directory, should error
        assert!(find_previous_uki(dir.path()).is_err());

        let uki_path2 = efi_dir.join("vmlinuz-101-azlb2.efi");
        File::create(&uki_path2).unwrap();
        // 2 UKI file in directory, should return uki_path1
        assert_eq!(find_previous_uki(dir.path()).unwrap(), uki_path1);

        let uki_path3 = efi_dir.join("vmlinuz-102-azla2.efi");
        File::create(&uki_path3).unwrap();
        // 3 UKI file in directory, should return uki_path2
        assert_eq!(find_previous_uki(dir.path()).unwrap(), uki_path2);
    }

    #[test]
    fn test_find_previous_uki_offline_init() {
        let dir = tempdir().unwrap();
        let efi_dir = dir.path().join("EFI/Linux");
        fs::create_dir_all(&efi_dir).unwrap();

        // No UKI files in directory, should error
        assert!(find_previous_uki(dir.path()).is_err());

        let preexisting_uki_path = efi_dir.join("vmlinuz-6.6.117.1-1.azl3.efi");
        File::create(&preexisting_uki_path).unwrap();
        // only 1 pre-existing UKI file in directory, should error
        assert!(find_previous_uki(dir.path()).is_err());

        let uki_path1 = efi_dir.join("vmlinuz-100-azla1.efi");
        File::create(&uki_path1).unwrap();
        // 1 trident-managed UKI file and 1 pre-existing file in directory,
        // should return preexisting_uki_path
        assert_eq!(find_previous_uki(dir.path()).unwrap(), preexisting_uki_path);

        let uki_path2 = efi_dir.join("vmlinuz-101-azlb2.efi");
        File::create(&uki_path2).unwrap();
        // 2 UKI file in directory, should return uki_path1
        assert_eq!(find_previous_uki(dir.path()).unwrap(), uki_path1);
    }
}
