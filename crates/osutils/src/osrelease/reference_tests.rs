use super::*;

use std::{
    env, fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

/// Keeps the synthetic host and outside targets inside the test's working tree.
struct Fixture {
    dir: PathBuf,
    host_root: PathBuf,
    host_target: PathBuf,
}

impl Fixture {
    /// Points host os-release at an absolute target that also exists outside the host root.
    fn new() -> Self {
        let dir = PathBuf::from(format!(
            ".osrelease-reference-{}-{}",
            process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let mut fixture = Self {
            host_root: dir.join("host"),
            host_target: PathBuf::new(),
            dir,
        };
        fs::create_dir_all(fixture.host_root.join("etc")).unwrap();
        let outside_target = env::current_dir()
            .unwrap()
            .join(&fixture.dir)
            .join("outside/os-release");
        fs::create_dir_all(outside_target.parent().unwrap()).unwrap();
        fs::write(&outside_target, "ID=ubuntu\n").unwrap();
        symlink(&outside_target, fixture.host_root.join("etc/os-release")).unwrap();
        fixture.host_target = fixture
            .host_root
            .join(outside_target.strip_prefix(Path::new("/")).unwrap());
        fixture
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn read_root_follows_absolute_link_inside_host() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.host_target.parent().unwrap()).unwrap();
    fs::write(
        &fixture.host_target,
        "ID=azurelinux\nVARIANT_ID=azurecontainerlinux\n",
    )
    .unwrap();

    let release = OsRelease::read_root(&fixture.host_root).unwrap();
    assert!(release.get_distro().is_acl(), "got {release:?}");
}

#[test]
fn read_root_does_not_fall_back_to_outside_absolute_target() {
    let fixture = Fixture::new();
    OsRelease::read_root(&fixture.host_root).unwrap_err();
}

#[test]
fn read_root_does_not_escape_through_relative_link() {
    let fixture = Fixture::new();
    let link = fixture.host_root.join("etc/os-release");
    fs::remove_file(&link).unwrap();
    symlink("../../outside/os-release", &link).unwrap();
    let host_target = fixture.host_root.join("outside/os-release");
    fs::create_dir_all(host_target.parent().unwrap()).unwrap();
    fs::write(
        &host_target,
        "ID=azurelinux\nVARIANT_ID=azurecontainerlinux\n",
    )
    .unwrap();

    if let Ok(release) = OsRelease::read_root(&fixture.host_root) {
        assert!(release.get_distro().is_acl(), "got {release:?}");
    }
}
