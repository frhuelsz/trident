use std::{
    fs::{self, File, Permissions},
    io::{ErrorKind, Read, Write},
    os::{
        fd::AsFd,
        linux::fs::MetadataExt,
        unix::fs::{MetadataExt as UnixMetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

use anyhow::{anyhow, bail, Context, Error};
use nix::unistd::{self, Gid, Uid};
use tempfile::NamedTempFile;

/// Creates a file and all parent directories if they don't exist
pub fn create_file<S>(path: S) -> Result<File, Error>
where
    S: AsRef<Path>,
{
    if let Some(parent) = path.as_ref().parent() {
        create_dirs(parent)?;
    }

    File::create(path.as_ref()).context(format!(
        "Could not create file: {}",
        path.as_ref().display()
    ))
}

/// Creates a file and all parent directories if they don't exist, and sets the file mode
pub fn create_file_mode<S>(path: S, mode: u32) -> Result<File, Error>
where
    S: AsRef<Path>,
{
    let file = create_file(path.as_ref())?;
    fs::set_permissions(path.as_ref(), Permissions::from_mode(mode)).context(format!(
        "Could not set permissions {:#o} for file {}",
        mode,
        path.as_ref().display()
    ))?;
    Ok(file)
}

/// Creates all directories in a path if they don't exist
pub fn create_dirs<S>(path: S) -> Result<(), Error>
where
    S: AsRef<Path>,
{
    fs::create_dir_all(path.as_ref()).context(format!(
        "Could not create path: {}",
        path.as_ref().display()
    ))
}

/// Creates a file with a random name in the specified location
/// It creates all parent directories if they don't exist
pub fn create_random_file<S>(location: S) -> Result<(File, PathBuf), Error>
where
    S: AsRef<Path>,
{
    create_dirs(location.as_ref())?;
    tempfile::NamedTempFile::new_in(location)
        .context("Failed to create temporary file")?
        .keep()
        .context("Failed to persist file")
}

/// Reads the content of a file and trims it
pub fn read_file_trim<S>(file_path: &S) -> Result<String, Error>
where
    S: AsRef<Path>,
{
    let content = fs::read_to_string(file_path.as_ref()).context(format!(
        "Could not read file contents: {:?}",
        file_path.as_ref()
    ))?;
    Ok(content.trim().to_string())
}

/// Prepends to a file
pub fn prepend_file<S>(path: S, must_exist: bool, new_contents: &[u8]) -> Result<(), Error>
where
    S: AsRef<Path>,
{
    let mut mode = 0o600;
    let mut content = new_contents.to_owned();
    if path.as_ref().exists() {
        if !path.as_ref().is_file() {
            bail!("Path exists but is not a file: {}", path.as_ref().display());
        }

        mode = fs::metadata(path.as_ref())
            .context(format!(
                "Could not get metadata for {}",
                path.as_ref().display()
            ))?
            .permissions()
            .mode();

        File::open(path.as_ref())
            .context(format!("Could not open file: {}", path.as_ref().display()))?
            .read_to_end(&mut content)
            .context(format!(
                "Failed to read existing contents of {}",
                path.as_ref().display(),
            ))?;
    } else if must_exist {
        bail!("Path does not exist: {}", path.as_ref().display());
    }

    let mut file = create_file_mode(path.as_ref(), mode).context(format!(
        "Could not create file: {}",
        path.as_ref().display()
    ))?;

    file.write_all(&content).context(format!(
        "Could not write to file: {}",
        path.as_ref().display()
    ))?;

    Ok(())
}

/// Writes to a file
pub fn write_file<S>(path: S, mode: u32, contents: &[u8]) -> Result<(), Error>
where
    S: AsRef<Path>,
{
    let mut file = create_file_mode(path.as_ref(), mode).context(format!(
        "Could not create file: {}",
        path.as_ref().display()
    ))?;

    file.write_all(contents).context(format!(
        "Could not write to file: {}",
        path.as_ref().display()
    ))?;

    Ok(())
}

pub fn get_owner_uid<S>(path: S) -> Result<u32, Error>
where
    S: AsRef<Path>,
{
    Ok(path
        .as_ref()
        .metadata()
        .context(format!(
            "Failed to get metadata for {}",
            path.as_ref().display()
        ))?
        .st_uid())
}

pub fn get_owner_gid<S>(path: S) -> Result<u32, Error>
where
    S: AsRef<Path>,
{
    Ok(path
        .as_ref()
        .metadata()
        .context(format!(
            "Failed to get metadata for {}",
            path.as_ref().display()
        ))?
        .st_gid())
}

pub fn clean_directory<S>(path: S) -> Result<(), Error>
where
    S: AsRef<Path>,
{
    let path = path.as_ref();
    if !path.exists() {
        return Ok(());
    }

    if !path.is_dir() {
        bail!("Path exists but is not a directory: {}", path.display());
    }

    fs::read_dir(path)
        .context(format!(
            "Failed to read contents of directory {}",
            path.display()
        ))?
        .try_for_each(|entry| {
            let path = entry.context("Failed to read entry")?.path();
            if path.is_dir() {
                fs::remove_dir_all(&path)
                    .with_context(|| format!("Failed to remove directory: {}", path.display()))
            } else {
                fs::remove_file(&path)
                    .with_context(|| format!("Failed to remove file: {}", path.display()))
            }
        })
}

/// Read the current process umask from `/proc/self/status` (thread-safe).
fn read_umask() -> Result<u32, Error> {
    let status =
        fs::read_to_string("/proc/self/status").context("Failed to read /proc/self/status")?;
    for line in status.lines() {
        if let Some(val) = line.strip_prefix("Umask:") {
            return u32::from_str_radix(val.trim(), 8)
                .context("Failed to parse umask from /proc/self/status");
        }
    }
    bail!("Umask field not found in /proc/self/status")
}

/// Atomically replace `path` with `content`.
///
/// Writes to a temp file in the same directory, fsyncs, preserves ownership
/// and permissions from the original file (if it exists), then renames. This
/// guarantees that readers never see a partial write.
///
/// **Note:** Extended attributes (including SELinux labels) are *not*
/// preserved because the rename replaces the original inode. Callers that
/// need the original SELinux context should run `restorecon` after this
/// function returns.
pub fn atomic_write_file(path: &Path, content: &str) -> Result<(), Error> {
    atomic_write_bytes(path, content.as_bytes(), None)
}

/// Atomically replace `path` with `content`.
///
/// Writes to a temp file in the same directory and fsyncs it before renaming,
/// guaranteeing that readers never see a partial write. When `permissions` is
/// provided, those permissions are applied and the existing destination
/// ownership is preserved. When omitted, ownership and permissions are
/// preserved from the original file if it exists, or `0666 & !umask` is
/// applied for a new file. Ownership-preservation failures are returned.
///
/// **Note:** Extended attributes (including SELinux labels) are *not*
/// preserved because the rename replaces the original inode. Callers that
/// need the original SELinux context should run `restorecon` after this
/// function returns.
pub fn atomic_write_bytes(
    path: &Path,
    content: &[u8],
    permissions: Option<&Permissions>,
) -> Result<(), Error> {
    let parent = path.parent().context("Cannot determine parent directory")?;

    let mut tmp = NamedTempFile::new_in(parent)
        .with_context(|| format!("Failed to create temp file in '{}'", parent.display()))?;

    tmp.write_all(content)
        .with_context(|| format!("Failed to write temp file for '{}'", path.display()))?;

    tmp.flush()
        .with_context(|| format!("Failed to flush temp file for '{}'", path.display()))?;

    match fs::metadata(path) {
        Ok(metadata) => {
            unistd::fchown(
                tmp.as_file().as_fd(),
                Some(Uid::from_raw(metadata.uid())),
                Some(Gid::from_raw(metadata.gid())),
            )
            .with_context(|| {
                format!(
                    "Failed to preserve ownership on temp file for '{}'",
                    path.display()
                )
            })?;

            let existing_permissions = metadata.permissions();
            let permissions = permissions.unwrap_or(&existing_permissions);
            fs::set_permissions(tmp.path(), permissions.clone()).with_context(|| {
                format!(
                    "Failed to set permissions on temp file for '{}'",
                    path.display()
                )
            })?;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if let Some(permissions) = permissions {
                fs::set_permissions(tmp.path(), permissions.clone()).with_context(|| {
                    format!(
                        "Failed to set permissions on temp file for '{}'",
                        path.display()
                    )
                })?;
            } else {
                // New file: apply 0666 masked by the process umask, matching
                // fs::write / open(O_CREAT, 0666) behavior. Read umask from
                // /proc/self/status to avoid the thread-unsafe umask(2) dance.
                let mode = 0o666 & !read_umask()?;
                fs::set_permissions(tmp.path(), Permissions::from_mode(mode)).with_context(
                    || {
                        format!(
                            "Failed to set default permissions on temp file for '{}'",
                            path.display()
                        )
                    },
                )?;
            }
        }
        Err(e) => {
            return Err(
                Error::new(e).context(format!("Failed to read metadata for '{}'", path.display()))
            );
        }
    }

    // Sync after applying permissions to ensure both contents and mode are
    // durable before the atomic rename.
    tmp.as_file()
        .sync_all()
        .with_context(|| format!("Failed to fsync temp file for '{}'", path.display()))?;

    tmp.persist(path)
        .map_err(|e| anyhow!("Atomic rename failed for '{}': {}", path.display(), e.error))?;

    // Best-effort sync of the parent directory so the rename (directory entry
    // update) is durable across power loss. If this fails the file content is
    // still correct — only the rename durability guarantee is weakened.
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use tempfile::tempdir;

    fn set_different_supplementary_group(path: &Path) -> Option<(u32, u32)> {
        let current = fs::metadata(path).unwrap();
        let groups = unistd::getgroups().unwrap();
        let group_ids = groups
            .iter()
            .map(|group| group.as_raw())
            .collect::<Vec<_>>();
        // Prefer gid 100 when present, as it is an available supplementary
        // group on the factory runner; otherwise use any alternate group.
        let Some(other_gid) = group_ids
            .iter()
            .copied()
            .find(|gid| *gid == 100 && *gid != current.gid())
            .or_else(|| group_ids.iter().copied().find(|gid| *gid != current.gid()))
        else {
            eprintln!(
                "Supplementary-group ownership check unavailable: no alternate group in the process group list"
            );
            return None;
        };
        unistd::chown(
            path,
            Some(Uid::from_raw(current.uid())),
            Some(Gid::from_raw(other_gid)),
        )
        .unwrap_or_else(|error| {
            panic!("Could not set fixture to supplementary gid {other_gid}: {error}")
        });

        let changed = fs::metadata(path).unwrap();
        assert_eq!(changed.uid(), current.uid());
        assert_eq!(changed.gid(), other_gid);
        Some((changed.uid(), changed.gid()))
    }

    #[test]
    fn test_create_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("some/path").join("test.txt");
        create_file(&path).unwrap();
        assert!(path.exists());
        assert!(path.is_file());
    }

    #[test]
    fn test_create_file_mode() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.txt");
        let file = create_file_mode(&path, 0o600).unwrap();
        assert!(path.exists());
        assert!(path.is_file());
        // Bitwise AND to ignore the file type
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn test_create_dirs() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test").join("test2");
        create_dirs(&path).unwrap();
        assert!(path.exists());
    }

    #[test]
    fn test_prepend_file() {
        let dir = tempdir().unwrap();
        let (mut file, path) = create_random_file(&dir).unwrap();

        let heading = "hello world\n";
        let contents = indoc::indoc! {r#"
            line 1
            line 2
            line 3
        "#};
        let expected = format!("{heading}{contents}");

        file.write_all(contents.as_bytes()).unwrap();
        file.flush().unwrap();
        // Close file
        drop(file);

        // Check that the contents are correct
        assert_eq!(fs::read(&path).unwrap(), contents.as_bytes());
        // Prepend the heading
        prepend_file(&path, false, heading.as_bytes()).unwrap();
        // Check that the new contents are correct
        assert_eq!(fs::read(&path).unwrap(), expected.as_bytes());

        // Assert that file is created when requested
        let nonexistent_path = dir.path().join("nonexistent");
        assert!(!nonexistent_path.exists());
        prepend_file(&nonexistent_path, false, heading.as_bytes()).unwrap();
        assert!(nonexistent_path.exists());

        // Assert error when file does not exist and must_exist=true
        let nonexistent_path = dir.path().join("nonexistent2");
        assert!(!nonexistent_path.exists());
        assert!(prepend_file(&nonexistent_path, true, heading.as_bytes()).is_err());
    }

    #[test]
    fn test_read_file_trim() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.txt");
        let contents = indoc::indoc! {r#"

                 line 1    


        "#};
        fs::write(&path, contents).unwrap();
        assert_eq!(read_file_trim(&path).unwrap(), "line 1");
    }

    #[test]
    fn test_get_owner_uid() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.txt");
        // Create a file, the owner should be the same as the current process
        let _ = create_file(&path).unwrap();

        // Yeah, this is silly, but it's the only way to get the current
        // process' UID without using an external crate
        assert_eq!(
            get_owner_uid(path).unwrap(),
            get_owner_uid("/proc/self").unwrap()
        );
    }

    #[test]
    fn test_get_owner_gid() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("test.txt");
        // Create a file, the owner should be the same as the current process
        let _ = create_file(&path).unwrap();

        // Yeah, this is silly, but it's the only way to get the current
        // process' GID without using an external crate
        assert_eq!(
            get_owner_gid(&path).unwrap(),
            get_owner_gid("/proc/self").unwrap()
        );
    }

    #[test]
    fn test_clean_directory() {
        let test_dir = tempdir().unwrap();

        // Create a bunch of files in the tempdir
        let files = (0..10)
            .map(|i| test_dir.path().join(format!("test_file_{i}")))
            .collect::<Vec<PathBuf>>();
        files.iter().for_each(|file| {
            create_file(file).unwrap();
        });

        // Create a bunch of directories in the tempdir
        let dirs = (0..10)
            .map(|i| test_dir.path().join(format!("test_dir_{i}")))
            .collect::<Vec<PathBuf>>();
        dirs.iter().for_each(|dir| {
            create_dirs(dir).unwrap();
            create_file(dir.join("test_file")).unwrap();
        });

        clean_directory(&test_dir).unwrap();

        // Assert that the directory still exists
        assert!(test_dir.path().exists(), "Directory should still exist");

        // Assert that all files and directories are gone
        files.iter().for_each(|file| {
            assert!(!file.exists(), "File should not exist: {}", file.display());
        });

        dirs.iter().for_each(|dir| {
            assert!(
                !dir.exists(),
                "Directory should not exist: {}",
                dir.display()
            );
        });
    }

    #[test]
    fn test_atomic_write_creates_new_file() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("new_file.conf");

        atomic_write_file(&path, "hello\n").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "hello\n");
    }

    #[test]
    fn test_atomic_write_new_file_respects_umask() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("new_default.conf");

        let expected = 0o666 & !read_umask().unwrap();

        atomic_write_file(&path, "hello\n").unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, expected,
            "New file should get 0666 & !umask ({expected:04o}), got {mode:04o}"
        );
    }

    #[test]
    fn test_atomic_write_replaces_existing_file() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("existing.conf");
        fs::write(&path, "old content\n").unwrap();

        atomic_write_file(&path, "new content\n").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "new content\n");
    }

    #[test]
    fn test_atomic_write_replaces_inode_instead_of_updating_hard_links() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("existing.conf");
        let old_inode_link = tmp.path().join("old-inode.conf");
        fs::write(&path, "old content\n").unwrap();
        fs::hard_link(&path, &old_inode_link).unwrap();

        atomic_write_file(&path, "new content\n").unwrap();

        assert_eq!(
            fs::read_to_string(&old_inode_link).unwrap(),
            "old content\n"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "new content\n");
    }

    #[test]
    fn test_atomic_write_preserves_permissions() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("perms.conf");
        fs::write(&path, "original\n").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();

        atomic_write_file(&path, "updated\n").unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "Expected mode 0640, got {mode:04o}");
    }

    #[test]
    fn test_atomic_write_bytes_uses_explicit_permissions() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("machine-id");
        fs::write(&path, b"old contents").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();

        let content = [0x00, 0x7f, 0xff];
        let permissions = Permissions::from_mode(0o444);
        atomic_write_bytes(&path, &content, Some(&permissions)).unwrap();

        assert_eq!(fs::read(&path).unwrap(), content);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o444, "Expected mode 0444, got {mode:04o}");
    }

    #[test]
    fn test_atomic_write_bytes_preserves_supplementary_destination_group() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("machine-id");
        fs::write(&path, b"old contents").unwrap();
        let Some((uid, gid)) = set_different_supplementary_group(&path) else {
            return;
        };

        let permissions = Permissions::from_mode(0o444);
        atomic_write_bytes(&path, b"new contents", Some(&permissions)).unwrap();

        let metadata = fs::metadata(&path).unwrap();
        assert_eq!((metadata.uid(), metadata.gid()), (uid, gid));
        assert_eq!(metadata.permissions().mode() & 0o777, 0o444);
    }

    #[test]
    fn test_atomic_write_file_preserves_supplementary_destination_group() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("existing.conf");
        fs::write(&path, "old contents").unwrap();
        let Some((uid, gid)) = set_different_supplementary_group(&path) else {
            return;
        };

        atomic_write_file(&path, "new contents").unwrap();

        let metadata = fs::metadata(&path).unwrap();
        assert_eq!((metadata.uid(), metadata.gid()), (uid, gid));
    }

    #[test]
    #[ignore = "requires privilege to assign a different uid; run explicitly in a privileged test environment"]
    fn test_atomic_write_variants_preserve_different_destination_uid() {
        let tmp = tempdir().unwrap();
        let explicit_path = tmp.path().join("explicit-permissions");
        let legacy_path = tmp.path().join("legacy");
        fs::write(&explicit_path, b"old contents").unwrap();
        fs::write(&legacy_path, b"old contents").unwrap();

        for path in [&explicit_path, &legacy_path] {
            let current = fs::metadata(path).unwrap();
            let other_uid = if current.uid() == 65534 { 65533 } else { 65534 };
            unistd::chown(
                path,
                Some(Uid::from_raw(other_uid)),
                Some(Gid::from_raw(current.gid())),
            )
            .unwrap();
        }

        let explicit_before = fs::metadata(&explicit_path).unwrap();
        let explicit_owner = (explicit_before.uid(), explicit_before.gid());
        atomic_write_bytes(
            &explicit_path,
            b"new contents",
            Some(&Permissions::from_mode(0o444)),
        )
        .unwrap();
        let explicit_after = fs::metadata(&explicit_path).unwrap();
        assert_eq!((explicit_after.uid(), explicit_after.gid()), explicit_owner);
        assert_eq!(explicit_after.permissions().mode() & 0o777, 0o444);

        let legacy_before = fs::metadata(&legacy_path).unwrap();
        let legacy_owner = (legacy_before.uid(), legacy_before.gid());
        atomic_write_file(&legacy_path, "new contents").unwrap();
        let legacy_after = fs::metadata(&legacy_path).unwrap();
        assert_eq!((legacy_after.uid(), legacy_after.gid()), legacy_owner);
    }

    #[test]
    fn test_atomic_write_empty_content() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("empty.conf");

        atomic_write_file(&path, "").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "");
    }
}
