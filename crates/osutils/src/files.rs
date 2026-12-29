use std::{
    collections::VecDeque,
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

/// Resolves symlinks in `destination` and returns the final path.
///
/// The final path may not exist, but its parent must exist. This allows callers
/// to atomically create the target of a dangling symlink without creating
/// missing directories.
pub fn resolve_destination_path(destination: &Path) -> Result<PathBuf, Error> {
    const MAX_SYMLINKS: usize = 40;

    let mut resolved = if destination.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().context("Failed to determine current directory")?
    };
    let mut pending = destination
        .components()
        .filter_map(|component| match component {
            std::path::Component::RootDir => None,
            _ => Some(PathBuf::from(component.as_os_str())),
        })
        .collect::<VecDeque<_>>();
    let mut followed = 0;

    while let Some(component) = pending.pop_front() {
        match component.as_os_str() {
            value if value == "." => continue,
            value if value == ".." => {
                resolved.pop();
                continue;
            }
            _ => {}
        }

        let candidate = resolved.join(&component);
        match fs::symlink_metadata(&candidate) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                followed += 1;
                if followed > MAX_SYMLINKS {
                    bail!("Destination contains more than {MAX_SYMLINKS} symlinks");
                }
                let target = fs::read_link(&candidate)
                    .with_context(|| format!("Failed to read symlink '{}'", candidate.display()))?;
                if target.is_absolute() {
                    resolved = PathBuf::from("/");
                }
                let target_components = target
                    .components()
                    .filter_map(|target_component| match target_component {
                        std::path::Component::RootDir => None,
                        _ => Some(PathBuf::from(target_component.as_os_str())),
                    })
                    .collect::<Vec<_>>();
                for target_component in target_components.into_iter().rev() {
                    pending.push_front(target_component);
                }
            }
            Ok(metadata) => {
                if !pending.is_empty() && !metadata.is_dir() {
                    bail!(
                        "Destination component is not a directory: '{}'",
                        candidate.display()
                    );
                }
                resolved = candidate;
            }
            Err(error) if error.kind() == ErrorKind::NotFound && pending.is_empty() => {
                let parent = resolved.metadata().with_context(|| {
                    format!(
                        "Failed to get destination parent metadata for '{}'",
                        candidate.display()
                    )
                })?;
                if !parent.is_dir() {
                    bail!(
                        "Destination parent is not a directory: '{}'",
                        resolved.display()
                    );
                }
                return Ok(candidate);
            }
            Err(error) => {
                return Err(Error::new(error).context(format!(
                    "Failed to resolve destination component '{}'",
                    candidate.display()
                )));
            }
        }
    }

    Ok(resolved)
}

fn create_temp_file(path: &Path, content: &[u8]) -> Result<NamedTempFile, Error> {
    let parent = path.parent().context("Cannot determine parent directory")?;
    let mut tmp = NamedTempFile::new_in(parent)
        .with_context(|| format!("Failed to create temp file in '{}'", parent.display()))?;

    tmp.write_all(content)
        .with_context(|| format!("Failed to write temp file for '{}'", path.display()))?;
    tmp.flush()
        .with_context(|| format!("Failed to flush temp file for '{}'", path.display()))?;

    Ok(tmp)
}

fn sync_temp_file(tmp: &NamedTempFile, path: &Path) -> Result<(), Error> {
    tmp.as_file()
        .sync_all()
        .with_context(|| format!("Failed to fsync temp file for '{}'", path.display()))?;
    Ok(())
}

fn persist_temp_file(tmp: NamedTempFile, path: &Path) -> Result<(), Error> {
    tmp.persist(path)
        .map_err(|e| anyhow!("Atomic rename failed for '{}': {}", path.display(), e.error))?;

    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }

    Ok(())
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
    let tmp = create_temp_file(path, content.as_bytes())?;
    sync_temp_file(&tmp, path)?;

    // Preserve ownership and permissions from the original file, or apply
    // 0666 & !umask for new files to match fs::write / open(O_CREAT) behavior.
    match fs::metadata(path) {
        Ok(metadata) => {
            unistd::fchown(
                tmp.as_file().as_fd(),
                Some(Uid::from_raw(metadata.uid())),
                Some(Gid::from_raw(metadata.gid())),
            )
            .with_context(|| {
                format!(
                    "Failed to set ownership on temp file for '{}'",
                    path.display()
                )
            })?;

            fs::set_permissions(tmp.path(), metadata.permissions()).with_context(|| {
                format!(
                    "Failed to set permissions on temp file for '{}'",
                    path.display()
                )
            })?;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // New file: apply 0666 masked by the process umask, matching
            // fs::write / open(O_CREAT, 0666) behavior. Read umask from
            // /proc/self/status to avoid the thread-unsafe umask(2) dance.
            let mode = 0o666 & !read_umask()?;
            fs::set_permissions(tmp.path(), Permissions::from_mode(mode)).with_context(|| {
                format!(
                    "Failed to set default permissions on temp file for '{}'",
                    path.display()
                )
            })?;
        }
        Err(e) => {
            return Err(
                Error::new(e).context(format!("Failed to read metadata for '{}'", path.display()))
            );
        }
    }

    persist_temp_file(tmp, path)
}

/// Atomically replaces `path` with `content` and sets the new file's permissions.
///
/// Unlike [`atomic_write_file`], this does not inspect or preserve destination
/// metadata. The requested permissions are applied to the temporary file
/// before it replaces the destination.
pub fn atomic_write_file_with_permissions(
    path: &Path,
    content: &[u8],
    permissions: Permissions,
) -> Result<(), Error> {
    let tmp = create_temp_file(path, content)?;
    fs::set_permissions(tmp.path(), permissions)
        .with_context(|| format!("Failed to set permissions for '{}'", path.display()))?;
    sync_temp_file(&tmp, path)?;
    persist_temp_file(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::os::unix::fs::symlink;

    use tempfile::tempdir;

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
    fn test_atomic_write_empty_content() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("empty.conf");

        atomic_write_file(&path, "").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn test_atomic_write_with_permissions_writes_bytes() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("binary");
        let content = [0xff, 0x00, 0x80];

        atomic_write_file_with_permissions(&path, &content, Permissions::from_mode(0o444)).unwrap();

        assert_eq!(fs::read(&path).unwrap(), content);
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o444
        );
    }

    #[test]
    fn test_resolve_destination_path_without_symlink() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("destination");
        fs::write(&path, "content").unwrap();

        assert_eq!(resolve_destination_path(&path).unwrap(), path);
    }

    #[test]
    fn test_resolve_destination_path_relative_symlink() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let link = tmp.path().join("link");
        fs::write(&target, "content").unwrap();
        symlink("target", &link).unwrap();

        assert_eq!(resolve_destination_path(&link).unwrap(), target);
    }

    #[test]
    fn test_resolve_destination_path_chained_symlinks() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        fs::write(&target, "content").unwrap();
        symlink("second", &first).unwrap();
        symlink("target", &second).unwrap();

        assert_eq!(resolve_destination_path(&first).unwrap(), target);
    }

    #[test]
    fn test_resolve_destination_path_dangling_final_symlink() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("new-target");
        let link = tmp.path().join("link");
        symlink("new-target", &link).unwrap();

        assert_eq!(resolve_destination_path(&link).unwrap(), target);
    }

    #[test]
    fn test_resolve_destination_path_rejects_missing_parent() {
        let tmp = tempdir().unwrap();
        let path = tmp.path().join("missing").join("destination");

        assert!(resolve_destination_path(&path).is_err());
    }

    #[test]
    fn test_resolve_destination_path_rejects_symlink_cycle() {
        let tmp = tempdir().unwrap();
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        symlink("second", &first).unwrap();
        symlink("first", &second).unwrap();

        assert!(resolve_destination_path(&first).is_err());
    }

    #[test]
    fn test_resolve_destination_path_rejects_more_than_40_symlinks() {
        let tmp = tempdir().unwrap();
        for index in 0..41 {
            symlink(
                format!("link-{}", index + 1),
                tmp.path().join(format!("link-{index}")),
            )
            .unwrap();
        }
        let target = tmp.path().join("link-41");
        fs::write(&target, "content").unwrap();

        assert!(resolve_destination_path(&tmp.path().join("link-0")).is_err());
    }

    #[test]
    fn test_resolve_destination_path_applies_parent_after_symlink() {
        let tmp = tempdir().unwrap();
        let a = tmp.path().join("a");
        let x = tmp.path().join("x");
        fs::create_dir_all(a.join("sub")).unwrap();
        fs::create_dir_all(x.join("y")).unwrap();
        let expected = x.join("b");
        fs::write(&expected, "resolved target").unwrap();
        fs::write(a.join("b"), "lexically normalized target").unwrap();
        symlink("../x/y", a.join("link")).unwrap();

        assert_eq!(
            resolve_destination_path(&a.join("link/../b")).unwrap(),
            expected
        );
    }

    #[test]
    fn test_resolve_destination_path_allows_revisiting_symlink_after_parent() {
        let tmp = tempdir().unwrap();
        let a = tmp.path().join("a");
        let target = a.join("sub").join("destination");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "content").unwrap();
        symlink("sub", a.join("link")).unwrap();

        assert_eq!(
            resolve_destination_path(&a.join("link/../link/destination")).unwrap(),
            target
        );
    }
}
