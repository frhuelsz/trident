use std::{
    collections::HashSet,
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use anyhow::{anyhow, bail, Context};

use crate::container;

fn strip_root(path: &Path) -> &Path {
    match path.strip_prefix("/") {
        Ok(relative) => relative,
        Err(_) => path,
    }
}

/// Returns the path obtained by prepending the path to the root of the host filesystem to the
/// given path.
pub fn host_relative(path: impl AsRef<Path>) -> PathBuf {
    Path::new(container::HOST_ROOT_PATH).join(strip_root(path.as_ref()))
}

/// Returns the path obtained by joining the given base path with the given relative path.
pub fn join_relative(base: impl AsRef<Path>, relative: impl AsRef<Path>) -> PathBuf {
    base.as_ref().join(strip_root(relative.as_ref()))
}

/// Resolves a path's symbolic-link chain while preserving the operating
/// system's resolution order for parent symlinks and `..` components.
///
/// The returned path names the final regular file, or a dangling final target
/// whose parent directory exists. Intermediate path components must exist.
pub fn resolve_symlink_chain(path: impl AsRef<Path>) -> anyhow::Result<PathBuf> {
    let path = path.as_ref();
    let absolute_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    let mut candidate = absolute_path;
    let mut visited = HashSet::new();
    let mut followed = 0;

    loop {
        if candidate.as_os_str().as_bytes().ends_with(b"/") {
            bail!(
                "Path '{}' has trailing directory syntax",
                candidate.display()
            );
        }

        let parent = candidate
            .parent()
            .ok_or_else(|| anyhow!("Path '{}' has no parent", candidate.display()))?;
        let name = candidate
            .file_name()
            .ok_or_else(|| anyhow!("Path '{}' has no final component", candidate.display()))?;
        let parent = fs::canonicalize(parent)
            .with_context(|| format!("Failed to resolve parent of '{}'", candidate.display()))?;
        let resolved = parent.join(name);

        match fs::symlink_metadata(&resolved) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                if !visited.insert(resolved.clone()) || followed == 40 {
                    return Err(anyhow!(
                        "Symbolic-link loop while resolving '{}'",
                        path.display()
                    ));
                }
                followed += 1;

                let target = fs::read_link(&resolved)
                    .with_context(|| format!("Failed to read link '{}'", resolved.display()))?;
                candidate = if target.is_absolute() {
                    target
                } else {
                    parent.join(target)
                };
            }
            Ok(metadata) if metadata.is_file() => return Ok(resolved),
            Ok(_) => {
                return Err(anyhow!(
                    "Final target '{}' is not a regular file",
                    resolved.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Canonicalizing the parent above proves all intermediate
                // components exist and that the dangling target's parent is
                // a directory.
                return Ok(resolved);
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Failed to inspect '{}'", resolved.display()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::os::unix::fs::symlink;

    use tempfile::tempdir;

    #[test]
    fn test_host_relative() {
        assert_eq!(host_relative("/etc"), Path::new("/host/etc"));
        assert_eq!(host_relative("/host/etc"), Path::new("/host/host/etc"));
        assert_eq!(host_relative("etc"), Path::new("/host/etc"));
    }

    #[test]
    fn test_join_relative() {
        assert_eq!(join_relative("/etc", "passwd"), Path::new("/etc/passwd"));
        assert_eq!(join_relative("/etc", "/passwd"), Path::new("/etc/passwd"));
        assert_eq!(
            join_relative("/etc", "/etc/passwd"),
            Path::new("/etc/etc/passwd")
        );
    }

    #[test]
    fn test_resolve_symlink_chain_accepts_regular_and_dangling_targets() {
        let tmp = tempdir().unwrap();
        let file = tmp.path().join("machine-id");
        fs::write(&file, "machine-id").unwrap();
        let relative_link = tmp.path().join("relative-link");
        symlink("machine-id", &relative_link).unwrap();
        let absolute_link = tmp.path().join("absolute-link");
        symlink(&file, &absolute_link).unwrap();
        let dangling_link = tmp.path().join("dangling-link");
        symlink("new-machine-id", &dangling_link).unwrap();

        assert_eq!(resolve_symlink_chain(&file).unwrap(), file);
        assert_eq!(resolve_symlink_chain(relative_link).unwrap(), file);
        assert_eq!(resolve_symlink_chain(absolute_link).unwrap(), file);
        assert_eq!(
            resolve_symlink_chain(dangling_link).unwrap(),
            tmp.path().join("new-machine-id")
        );
    }

    #[test]
    fn test_resolve_symlink_chain_uses_each_links_containing_directory() {
        let tmp = tempdir().unwrap();
        let links = tmp.path().join("links");
        let middle = tmp.path().join("middle");
        let final_dir = middle.join("targets");
        let decoy_dir = links.join("targets");
        fs::create_dir_all(&final_dir).unwrap();
        fs::create_dir_all(&decoy_dir).unwrap();
        let final_target = final_dir.join("machine-id");
        let decoy = decoy_dir.join("machine-id");
        fs::write(&final_target, "final").unwrap();
        fs::write(&decoy, "decoy").unwrap();

        let first = links.join("first");
        let second = middle.join("second");
        symlink(&second, &first).unwrap();
        symlink("targets/machine-id", &second).unwrap();

        assert_eq!(resolve_symlink_chain(&first).unwrap(), final_target);
        assert_eq!(fs::read_to_string(decoy).unwrap(), "decoy");
    }

    #[test]
    fn test_resolve_symlink_chain_rejects_cycles_and_unusable_targets() {
        let tmp = tempdir().unwrap();
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        symlink("second", &first).unwrap();
        symlink("first", &second).unwrap();

        assert!(resolve_symlink_chain(&first).is_err());
        assert!(resolve_symlink_chain(tmp.path().join("missing/target")).is_err());

        let directory = tmp.path().join("directory");
        fs::create_dir(&directory).unwrap();
        assert!(resolve_symlink_chain(directory).is_err());
    }

    #[test]
    fn test_resolve_symlink_chain_rejects_trailing_directory_syntax() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        let link = tmp.path().join("link");
        fs::write(&target, "must remain unchanged").unwrap();
        symlink("target/", &link).unwrap();

        assert!(resolve_symlink_chain(&link).is_err());
        assert!(resolve_symlink_chain(tmp.path().join("target/")).is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "must remain unchanged");
        assert_eq!(fs::read_link(link).unwrap(), Path::new("target/"));
    }

    #[test]
    fn test_resolve_symlink_chain_allows_forty_links() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target");
        fs::write(&target, "machine-id").unwrap();

        for index in (0..40).rev() {
            let link = tmp.path().join(format!("link-{index}"));
            let next = if index == 39 {
                PathBuf::from("target")
            } else {
                PathBuf::from(format!("link-{}", index + 1))
            };
            symlink(next, link).unwrap();
        }

        assert_eq!(
            resolve_symlink_chain(tmp.path().join("link-0")).unwrap(),
            target
        );

        for index in (0..41).rev() {
            let link = tmp.path().join(format!("long-link-{index}"));
            let next = if index == 40 {
                PathBuf::from("target")
            } else {
                PathBuf::from(format!("long-link-{}", index + 1))
            };
            symlink(next, link).unwrap();
        }
        assert!(resolve_symlink_chain(tmp.path().join("long-link-0")).is_err());
    }

    #[test]
    fn test_resolve_symlink_chain_follows_kernel_parent_and_dotdot_order() {
        let tmp = tempdir().unwrap();
        let nested = tmp.path().join("elsewhere/nested");
        fs::create_dir_all(&nested).unwrap();
        let jump = tmp.path().join("jump");
        symlink(&nested, &jump).unwrap();
        let kernel_target = tmp.path().join("elsewhere/target");
        let lexical_target = tmp.path().join("target");
        fs::write(&kernel_target, "kernel").unwrap();
        fs::write(&lexical_target, "lexical").unwrap();

        assert_eq!(
            resolve_symlink_chain(tmp.path().join("jump/../target")).unwrap(),
            kernel_target
        );
        assert_eq!(fs::read_to_string(lexical_target).unwrap(), "lexical");
    }
}
