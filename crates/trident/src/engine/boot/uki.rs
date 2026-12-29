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
const TMP_UKI_ADDON_DIR_NAME: &str = formatcp!("{TMP_UKI_NAME}.extra.d");
pub const UKI_DIRECTORY: &str = formatcp!("{ESP_EFI_DIRECTORY}/Linux");

/// Returns the addon directory next to a UKI.
fn uki_addon_dir(uki_path: &Path) -> PathBuf {
    let mut filename = uki_path.file_name().unwrap_or_default().to_os_string();
    filename.push(".extra.d");
    uki_path.with_file_name(filename)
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

    let source_addon_dir = uki_addon_dir(&ukis[0]);
    let source_addons_exist = source_addon_dir
        .try_exists()
        .context("Failed to inspect UKI addon path")?;
    if source_addons_exist
        && !fs::metadata(&source_addon_dir)
            .context("Failed to inspect UKI addon path")?
            .is_dir()
    {
        anyhow::bail!(
            "UKI addon path '{}' is not a directory",
            source_addon_dir.display()
        );
    }

    let dest_path = join_relative(mount_point, ESP_MOUNT_POINT_PATH)
        .join(UKI_DIRECTORY)
        .join(TMP_UKI_NAME);
    let dest_addon_dir = dest_path.with_file_name(TMP_UKI_ADDON_DIR_NAME);
    if dest_addon_dir
        .try_exists()
        .context("Failed to inspect previously staged UKI addons")?
    {
        if fs::metadata(&dest_addon_dir)
            .context("Failed to inspect previously staged UKI addons")?
            .is_dir()
        {
            fs::remove_dir_all(&dest_addon_dir)
                .context("Failed to remove previously staged UKI addons")?;
        } else {
            fs::remove_file(&dest_addon_dir)
                .context("Failed to remove previously staged UKI addons")?;
        }
    }

    debug!("Staging UKI file at '{}'", dest_path.display());
    fs::copy(&ukis[0], &dest_path).context("Failed to copy UKI to the ESP")?;

    if source_addons_exist {
        fs::create_dir(&dest_addon_dir).context("Failed to create staged UKI addon directory")?;
        for entry in
            fs::read_dir(&source_addon_dir).context("Failed to read UKI addon directory")?
        {
            let entry = entry.context("Failed to read UKI addon entry")?;
            let source_addon = entry.path();
            let filename = entry.file_name();
            if source_addon.is_file() && filename.as_encoded_bytes().ends_with(b".addon.efi") {
                fs::copy(&source_addon, dest_addon_dir.join(filename))
                    .context("Failed to copy UKI addon to the ESP")?;
            }
        }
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

/// Updates the boot order by renaming the UKI file according to Trident's naming scheme.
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

/// Installs the staged UKI and addons, returning the new UKI filename.
pub fn update_uki_boot_files(
    ctx: &EngineContext,
    esp_dir_path: &Path,
) -> Result<String, TridentError> {
    let esp_uki_directory = esp_dir_path.join(UKI_DIRECTORY);
    let staged_addon_dir = esp_uki_directory.join(TMP_UKI_ADDON_DIR_NAME);
    let staged_addons_exist = staged_addon_dir
        .try_exists()
        .structured(ServicingError::UpdateUki)?;
    if staged_addons_exist
        && !fs::metadata(&staged_addon_dir)
            .structured(ServicingError::UpdateUki)?
            .is_dir()
    {
        return Err(TridentError::new(ServicingError::UpdateUki));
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
            if addon_dir
                .try_exists()
                .structured(ServicingError::UpdateUki)?
            {
                fs::remove_dir_all(&addon_dir)
                    .structured(ServicingError::UpdateUki)
                    .message(format!(
                        "Failed to remove directory '{}'",
                        addon_dir.display()
                    ))?;
            }
        } else {
            max_index = max_index.max(index);
        }
    }

    let dest_path = esp_uki_directory.join(format!("vmlinuz-{}-{uki_suffix}", max_index + 1));
    let dest_addon_dir = uki_addon_dir(&dest_path);
    let entry_name = dest_path
        .file_name()
        .structured(InternalError::Internal("Failed to get file stem"))?
        .to_str()
        .structured(InternalError::Internal("Boot entry name isn't valid UTF-8"))?
        .to_string();

    if dest_addon_dir
        .try_exists()
        .structured(ServicingError::UpdateUki)?
    {
        if fs::metadata(&dest_addon_dir)
            .structured(ServicingError::UpdateUki)?
            .is_dir()
        {
            fs::remove_dir_all(&dest_addon_dir)
                .structured(ServicingError::UpdateUki)
                .message("Failed to remove orphan UKI addon directory")?;
        } else {
            fs::remove_file(&dest_addon_dir)
                .structured(ServicingError::UpdateUki)
                .message("Failed to remove orphan UKI addon path")?;
        }
    }

    debug!("Renaming UKI file to '{}'", dest_path.display());
    fs::rename(esp_uki_directory.join(TMP_UKI_NAME), &dest_path)
        .structured(ServicingError::UpdateUki)
        .message("Failed to rename staged UKI")?;

    if staged_addons_exist {
        fs::rename(&staged_addon_dir, &dest_addon_dir)
            .structured(ServicingError::UpdateUki)
            .message("Failed to rename staged UKI addons")?;
    }

    Ok(entry_name)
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

    fn staged_uki_dir(mount_point: &Path) -> PathBuf {
        join_relative(mount_point, ESP_MOUNT_POINT_PATH).join(UKI_DIRECTORY)
    }

    fn install_context() -> EngineContext {
        EngineContext {
            ab_active_volume: Some(AbVolumeSelection::VolumeB),
            install_index: 1,
            ..Default::default()
        }
    }

    fn add_staged_uki(uki_dir: &Path) {
        fs::create_dir_all(uki_dir).unwrap();
        fs::write(uki_dir.join(TMP_UKI_NAME), b"new-uki").unwrap();
    }

    #[test]
    fn test_uki_addon_dir_appends_suffix_to_filename() {
        let uki = Path::new("/some/path/vmlinuz-1-azla1.efi");
        assert_eq!(
            uki_addon_dir(uki),
            PathBuf::from("/some/path/vmlinuz-1-azla1.efi.extra.d")
        );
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

        // Should report the existing error if there are multiple UKI files.
        let extra_uki_file = src_uki_dir.join("another.efi");
        fs::write(&extra_uki_file, b"other").unwrap();
        let error = stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap_err();
        assert!(error
            .to_string()
            .contains("Multiple UKI files found within the image"));
    }

    #[test]
    fn test_stage_uki_ignores_directories_and_symlinked_directories() {
        use std::os::unix::fs::symlink;

        let temp_mount = tempdir().unwrap();
        let src_uki_dir = temp_mount.path().join(UKI_DIRECTORY);
        fs::create_dir_all(src_uki_dir.join("only-directory")).unwrap();
        symlink(
            src_uki_dir.join("only-directory"),
            src_uki_dir.join("directory-link"),
        )
        .unwrap();
        let mount_point = tempdir().unwrap();
        prepare_esp_for_uki(mount_point.path()).unwrap();

        let error = stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap_err();
        assert!(error
            .to_string()
            .contains("No UKI files found within the image"));

        fs::write(src_uki_dir.join("single.efi"), b"single-uki").unwrap();
        stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap();
        assert_eq!(
            fs::read(staged_uki_dir(mount_point.path()).join(TMP_UKI_NAME)).unwrap(),
            b"single-uki"
        );
    }

    #[test]
    fn test_stage_uki_copies_only_addon_efi_files_and_replaces_stale_addons() {
        let temp_mount = tempdir().unwrap();
        let src_uki_dir = temp_mount.path().join(UKI_DIRECTORY);
        fs::create_dir_all(&src_uki_dir).unwrap();
        fs::write(src_uki_dir.join("dummy-uki.efi"), b"uki-content").unwrap();
        let source_addon_dir = src_uki_dir.join("dummy-uki.efi.extra.d");
        fs::create_dir_all(source_addon_dir.join("subdirectory")).unwrap();
        fs::write(source_addon_dir.join("addon1.addon.efi"), b"addon-one").unwrap();
        fs::write(source_addon_dir.join("addon2.addon.efi"), b"addon-two").unwrap();
        fs::write(source_addon_dir.join("not-an-addon.txt"), b"text").unwrap();
        fs::write(source_addon_dir.join("sneaky.efi"), b"efi").unwrap();
        fs::write(source_addon_dir.join("README"), b"readme").unwrap();
        fs::write(
            source_addon_dir.join("subdirectory/nested.addon.efi"),
            b"nested",
        )
        .unwrap();

        let mount_point = tempdir().unwrap();
        prepare_esp_for_uki(mount_point.path()).unwrap();
        let dest_addon_dir = staged_uki_dir(mount_point.path()).join(TMP_UKI_ADDON_DIR_NAME);
        fs::create_dir_all(&dest_addon_dir).unwrap();
        fs::write(dest_addon_dir.join("stale.addon.efi"), b"stale").unwrap();

        stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap();

        assert_eq!(
            fs::read(staged_uki_dir(mount_point.path()).join(TMP_UKI_NAME)).unwrap(),
            b"uki-content"
        );
        let mut names: Vec<_> = fs::read_dir(&dest_addon_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["addon1.addon.efi", "addon2.addon.efi"]);
        assert_eq!(
            fs::read(dest_addon_dir.join("addon1.addon.efi")).unwrap(),
            b"addon-one"
        );
        assert_eq!(
            fs::read(dest_addon_dir.join("addon2.addon.efi")).unwrap(),
            b"addon-two"
        );
    }

    #[test]
    fn test_stage_uki_removes_stale_addons_when_source_has_none() {
        let temp_mount = tempdir().unwrap();
        let src_uki_dir = temp_mount.path().join(UKI_DIRECTORY);
        fs::create_dir_all(&src_uki_dir).unwrap();
        fs::write(src_uki_dir.join("dummy-uki.efi"), b"uki-content").unwrap();

        let mount_point = tempdir().unwrap();
        prepare_esp_for_uki(mount_point.path()).unwrap();
        let dest_addon_dir = staged_uki_dir(mount_point.path()).join(TMP_UKI_ADDON_DIR_NAME);
        fs::create_dir_all(&dest_addon_dir).unwrap();
        fs::write(dest_addon_dir.join("stale.addon.efi"), b"stale").unwrap();

        stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap();

        assert!(!dest_addon_dir.exists());
        assert_eq!(
            fs::read(staged_uki_dir(mount_point.path()).join(TMP_UKI_NAME)).unwrap(),
            b"uki-content"
        );
    }

    #[test]
    fn test_stage_uki_rejects_non_directory_addon_path() {
        use std::os::unix::net::UnixListener;

        let temp_mount = tempdir().unwrap();
        let src_uki_dir = temp_mount.path().join(UKI_DIRECTORY);
        fs::create_dir_all(&src_uki_dir).unwrap();
        fs::write(src_uki_dir.join("dummy-uki.efi"), b"uki-content").unwrap();
        let _socket = UnixListener::bind(src_uki_dir.join("dummy-uki.efi.extra.d")).unwrap();

        let mount_point = tempdir().unwrap();
        prepare_esp_for_uki(mount_point.path()).unwrap();
        let error = stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap_err();
        assert!(format!("{error:#}").contains("UKI addon path"));
    }

    #[test]
    fn test_stage_uki_copies_non_utf8_addon_filename() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let temp_mount = tempdir().unwrap();
        let src_uki_dir = temp_mount.path().join(UKI_DIRECTORY);
        fs::create_dir_all(&src_uki_dir).unwrap();
        fs::write(src_uki_dir.join("dummy-uki.efi"), b"uki-content").unwrap();
        let addon_name = OsString::from_vec(b"invalid-\xff.addon.efi".to_vec());
        let source_addon_dir = src_uki_dir.join("dummy-uki.efi.extra.d");
        fs::create_dir(&source_addon_dir).unwrap();
        fs::write(source_addon_dir.join(&addon_name), b"non-utf8-addon").unwrap();

        let mount_point = tempdir().unwrap();
        prepare_esp_for_uki(mount_point.path()).unwrap();
        stage_uki_on_esp(temp_mount.path(), mount_point.path()).unwrap();

        let dest_addon_dir = staged_uki_dir(mount_point.path()).join(TMP_UKI_ADDON_DIR_NAME);
        assert_eq!(
            fs::read(dest_addon_dir.join(addon_name)).unwrap(),
            b"non-utf8-addon"
        );
    }

    #[test]
    fn test_update_uki_boot_files_without_existing_ukis_starts_at_100() {
        let esp = tempdir().unwrap();
        let uki_dir = esp.path().join(UKI_DIRECTORY);
        add_staged_uki(&uki_dir);

        let filename = update_uki_boot_files(&install_context(), esp.path()).unwrap();

        assert_eq!(filename, "vmlinuz-100-azla1.efi");
        assert_eq!(fs::read(uki_dir.join(&filename)).unwrap(), b"new-uki");
        assert!(!uki_dir.join(TMP_UKI_NAME).exists());
    }

    #[test]
    fn test_update_uki_boot_files_removes_matching_uki_and_addons() {
        let esp = tempdir().unwrap();
        let uki_dir = esp.path().join(UKI_DIRECTORY);
        add_staged_uki(&uki_dir);
        let old_uki = uki_dir.join("vmlinuz-105-azla1.efi");
        fs::write(&old_uki, b"old-uki").unwrap();
        let old_addons = uki_addon_dir(&old_uki);
        fs::create_dir_all(&old_addons).unwrap();
        fs::write(old_addons.join("old.addon.efi"), b"old-addon").unwrap();

        let filename = update_uki_boot_files(&install_context(), esp.path()).unwrap();

        assert_eq!(filename, "vmlinuz-100-azla1.efi");
        assert!(!old_uki.exists());
        assert!(!old_addons.exists());
        assert!(uki_dir.join(&filename).is_file());
    }

    #[test]
    fn test_update_uki_boot_files_removes_orphan_destination_addons_without_staged_addons() {
        let esp = tempdir().unwrap();
        let uki_dir = esp.path().join(UKI_DIRECTORY);
        add_staged_uki(&uki_dir);
        let unrelated_uki = uki_dir.join("vmlinuz-105-azlb2.efi");
        fs::write(&unrelated_uki, b"unrelated-uki").unwrap();
        let unrelated_addons = uki_addon_dir(&unrelated_uki);
        fs::create_dir(&unrelated_addons).unwrap();
        fs::write(unrelated_addons.join("keep.addon.efi"), b"keep").unwrap();
        let orphan_addons = uki_addon_dir(&uki_dir.join("vmlinuz-106-azla1.efi"));
        fs::create_dir(&orphan_addons).unwrap();
        fs::write(orphan_addons.join("stale.addon.efi"), b"stale").unwrap();

        let filename = update_uki_boot_files(&install_context(), esp.path()).unwrap();

        assert_eq!(filename, "vmlinuz-106-azla1.efi");
        assert!(uki_dir.join(&filename).is_file());
        assert!(!orphan_addons.exists());
        assert_eq!(fs::read(unrelated_uki).unwrap(), b"unrelated-uki");
        assert_eq!(
            fs::read(unrelated_addons.join("keep.addon.efi")).unwrap(),
            b"keep"
        );
    }

    #[test]
    fn test_update_uki_boot_files_replaces_orphan_destination_addons() {
        let esp = tempdir().unwrap();
        let uki_dir = esp.path().join(UKI_DIRECTORY);
        add_staged_uki(&uki_dir);
        let staged_addons = uki_dir.join(TMP_UKI_ADDON_DIR_NAME);
        fs::create_dir(&staged_addons).unwrap();
        fs::write(staged_addons.join("new.addon.efi"), b"new").unwrap();
        let unrelated_uki = uki_dir.join("vmlinuz-105-azlb2.efi");
        fs::write(&unrelated_uki, b"unrelated-uki").unwrap();
        let unrelated_addons = uki_addon_dir(&unrelated_uki);
        fs::create_dir(&unrelated_addons).unwrap();
        fs::write(unrelated_addons.join("keep.addon.efi"), b"keep").unwrap();
        let orphan_addons = uki_addon_dir(&uki_dir.join("vmlinuz-106-azla1.efi"));
        fs::create_dir(&orphan_addons).unwrap();
        fs::write(orphan_addons.join("stale.addon.efi"), b"stale").unwrap();

        let filename = update_uki_boot_files(&install_context(), esp.path()).unwrap();
        let installed_addons = uki_addon_dir(&uki_dir.join(&filename));

        assert_eq!(filename, "vmlinuz-106-azla1.efi");
        assert!(!staged_addons.exists());
        assert!(!orphan_addons.join("stale.addon.efi").exists());
        assert_eq!(
            fs::read(installed_addons.join("new.addon.efi")).unwrap(),
            b"new"
        );
        assert_eq!(fs::read(unrelated_uki).unwrap(), b"unrelated-uki");
        assert_eq!(
            fs::read(unrelated_addons.join("keep.addon.efi")).unwrap(),
            b"keep"
        );
    }

    #[test]
    fn test_update_uki_boot_files_uses_maximum_remaining_index() {
        let esp = tempdir().unwrap();
        let uki_dir = esp.path().join(UKI_DIRECTORY);
        add_staged_uki(&uki_dir);
        let replaced = uki_dir.join("vmlinuz-100-azla1.efi");
        let retained = uki_dir.join("vmlinuz-105-azlb2.efi");
        fs::write(&replaced, b"replaced").unwrap();
        fs::write(&retained, b"retained").unwrap();

        let filename = update_uki_boot_files(&install_context(), esp.path()).unwrap();

        assert_eq!(filename, "vmlinuz-106-azla1.efi");
        assert!(!replaced.exists());
        assert_eq!(fs::read(retained).unwrap(), b"retained");
        assert!(uki_dir.join(&filename).is_file());
    }

    #[test]
    fn test_update_uki_boot_files_moves_staged_addons_with_contents() {
        let esp = tempdir().unwrap();
        let uki_dir = esp.path().join(UKI_DIRECTORY);
        add_staged_uki(&uki_dir);
        let staged_addons = uki_dir.join(TMP_UKI_ADDON_DIR_NAME);
        fs::create_dir(&staged_addons).unwrap();
        fs::write(staged_addons.join("kernel.addon.efi"), b"addon-content").unwrap();

        let filename = update_uki_boot_files(&install_context(), esp.path()).unwrap();
        let installed_addons = uki_addon_dir(&uki_dir.join(&filename));

        assert_eq!(filename, "vmlinuz-100-azla1.efi");
        assert_eq!(
            fs::read(installed_addons.join("kernel.addon.efi")).unwrap(),
            b"addon-content"
        );
        assert!(!staged_addons.exists());
        assert!(installed_addons.is_dir());
    }

    #[test]
    fn test_update_uki_boot_files_rejects_non_directory_staged_addons() {
        let esp = tempdir().unwrap();
        let uki_dir = esp.path().join(UKI_DIRECTORY);
        add_staged_uki(&uki_dir);
        fs::write(uki_dir.join(TMP_UKI_ADDON_DIR_NAME), b"not-a-directory").unwrap();

        assert!(update_uki_boot_files(&install_context(), esp.path()).is_err());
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
    fn test_enumerate_trident_managed_ukis_non_numeric_index() {
        let dir = tempdir().unwrap();
        let invalid_uki = dir.path().join("vmlinuz-abc-azla.efi");
        File::create(&invalid_uki).unwrap();

        let entries = enumerate_trident_managed_ukis(dir.path()).unwrap();
        assert!(entries.is_empty());
    }

    #[test]
    fn test_enumerate_trident_managed_ukis_ignores_directory() {
        let dir = tempdir().unwrap();
        fs::create_dir(dir.path().join("vmlinuz-999-azla9.efi")).unwrap();

        let entries = enumerate_trident_managed_ukis(dir.path()).unwrap();

        assert!(entries.is_empty());
    }

    #[test]
    fn test_enumerate_non_trident_managed_ukis_ignores_directory() {
        let dir = tempdir().unwrap();
        fs::create_dir(dir.path().join("vmlinuz-6.6.117.1-1.azl3.efi")).unwrap();

        let entries = enumerate_non_trident_managed_ukis(dir.path()).unwrap();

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
