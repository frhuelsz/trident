use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Error};
use log::warn;
use serde_json::Value;

use sysdefs::filesystems::NodevFilesystemType;
use trident_api::constants::ROOT_MOUNT_POINT_PATH;

use crate::{dependencies::Dependency, filesystems::TabFileSystemType};

/// A representation of a fstab file.
#[derive(Debug, Default)]
pub struct TabFile {
    pub entries: Vec<TabFileEntry>,
}

/// A representation of a single entry in a tab file.
#[derive(Debug, PartialEq, Eq)]
pub struct TabFileEntry {
    pub device: TabDevice,
    pub mount_point: TabMountPoint,
    pub fs_type: TabFileSystemType,
    pub options: Vec<String>,

    /// Whether this entry is disabled (commented out).
    /// If `None`, the entry is enabled.
    /// If `Some`, the entry is disabled and the reason is provided.
    pub disabled_reason: Option<String>,
}

/// A representation of a device in a tab file.
#[derive(Debug, PartialEq, Eq)]
pub enum TabDevice {
    None,
    Overlay,
    Tmpfs,
    BlockDevice(PathBuf),
}

/// A representation of a mount point in a tab file.
#[derive(Debug, PartialEq, Eq)]
pub enum TabMountPoint {
    None,
    Path(PathBuf),
}

impl TabFile {
    /// Write this tab file to disk at location `tab_file_path`.
    pub fn write(&self, tab_file_path: impl AsRef<Path>) -> Result<(), Error> {
        std::fs::write(tab_file_path.as_ref(), self.render().as_bytes())
            .with_context(|| format!("Failed to write new {}", tab_file_path.as_ref().display()))
    }

    /// Merge this tab file's entries with the contents of an existing tab file.
    pub fn merge_with_existing(&self, existing: &str) -> String {
        let new_mount_points: HashSet<&Path> = self
            .entries
            .iter()
            .filter_map(|entry| match &entry.mount_point {
                TabMountPoint::Path(path) => Some(path.as_path()),
                TabMountPoint::None => None,
            })
            .collect();

        let mut output = String::new();
        for line in existing.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                output.push_str(line);
                output.push('\n');
                continue;
            }

            let mut fields = trimmed.split_whitespace();
            fields.next();
            let Some(mount_point) = fields.next() else {
                warn!("Ignoring malformed tab file line without a mount point: {line:?}");
                output.push_str(line);
                output.push('\n');
                continue;
            };

            if new_mount_points.contains(Path::new(mount_point)) {
                output.push_str("# ");
                output.push_str(line);
                output.push_str(" # Entry replaced by Trident\n");
            } else {
                output.push_str(line);
                output.push('\n');
            }
        }

        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str("# Entries below were created by Trident:\n");
        output.push_str(&self.render());
        output
    }

    /// Merge this tab file's entries with an existing file and write the result in place.
    pub fn merge_and_write(&self, tab_file_path: impl AsRef<Path>) -> Result<(), Error> {
        let tab_file_path = tab_file_path.as_ref();
        let existing =
            std::fs::read_to_string(tab_file_path).context("Failed to read existing fstab file")?;
        let merged = self.merge_with_existing(&existing);
        std::fs::write(tab_file_path, merged.as_bytes())
            .with_context(|| format!("Failed to write merged {}", tab_file_path.display()))
    }

    /// Render this tab file as a string.
    pub fn render(&self) -> String {
        self.entries.iter().map(|entry| entry.render()).collect()
    }
}

impl TabFileEntry {
    /// Create a new regular entry for a block device mounted at a path.
    pub fn new_path(
        device: impl Into<PathBuf>,
        mount_point: impl Into<PathBuf>,
        fs_type: TabFileSystemType,
    ) -> Self {
        Self {
            device: TabDevice::BlockDevice(device.into()),
            mount_point: TabMountPoint::Path(mount_point.into()),
            fs_type,
            options: Vec::new(),
            disabled_reason: None,
        }
    }

    /// Create a new entry for a block device mounted as swap.
    pub fn new_swap(device: impl Into<PathBuf>) -> Self {
        Self {
            device: TabDevice::BlockDevice(device.into()),
            mount_point: TabMountPoint::None,
            fs_type: TabFileSystemType::Swap,
            options: Vec::new(),
            disabled_reason: None,
        }
    }

    /// Create a new entry for a tmpfs mount.
    pub fn new_tmpfs(mount_point: impl Into<PathBuf>) -> Self {
        Self {
            device: TabDevice::Tmpfs,
            mount_point: TabMountPoint::Path(mount_point.into()),
            fs_type: NodevFilesystemType::Tmpfs.into(),
            options: Vec::new(),
            disabled_reason: None,
        }
    }

    /// Create a new entry for an overlay mount.
    pub fn new_overlay(mount_point: impl Into<PathBuf>) -> Self {
        Self {
            device: TabDevice::Overlay,
            mount_point: TabMountPoint::Path(mount_point.into()),
            fs_type: NodevFilesystemType::Overlay.into(),
            options: Vec::new(),
            disabled_reason: None,
        }
    }

    /// Add options to this entry.
    pub fn with_options(mut self, options: Vec<String>) -> Self {
        self.options = options;
        self
    }

    /// Disable the entry with a reason.
    pub fn with_disabled_reason(mut self, reason: Option<impl Into<String>>) -> Self {
        self.disabled_reason = reason.map(Into::into);
        self
    }

    /// Render this entry as a string suitable for writing to a tab file.
    pub fn render(&self) -> String {
        // fsck pass is 1 for root, 2 for everything else, 0 for none
        let fsck_pass = match self.mount_point {
            TabMountPoint::None => 0,
            TabMountPoint::Path(ref path) if path == Path::new(ROOT_MOUNT_POINT_PATH) => 1,
            _ => 2,
        };

        // If the options are empty, use "defaults" as the default
        let options = if self.options.is_empty() {
            "defaults".into()
        } else {
            self.options.join(",")
        };

        let line = format!(
            "{} {} {} {} 0 {}\n",
            self.device.render(),
            self.mount_point.render(),
            self.fs_type.name(),
            options,
            fsck_pass,
        );

        match &self.disabled_reason {
            // If the entry is disabled, comment it out and add the reason.
            // Replace all newlines with newlines followed by a `#` to keep the
            // comment formatting.
            Some(reason) => {
                let escaped = reason.replace("\n", "\n# ");
                format!("# {escaped}\n# {line}")
            }

            // If the entry is enabled, just use an empty string.
            None => line,
        }
    }
}

impl TabDevice {
    /// Render this device as a string.
    pub fn render(&self) -> String {
        match self {
            TabDevice::None => "none".to_string(),
            TabDevice::Overlay => "overlay".to_string(),
            TabDevice::Tmpfs => "tmpfs".to_string(),
            TabDevice::BlockDevice(path) => path.to_string_lossy().to_string(),
        }
    }
}

impl TabMountPoint {
    /// Render this mount point as a string.
    pub fn render(&self) -> String {
        match self {
            TabMountPoint::None => "none".to_string(),
            TabMountPoint::Path(path) => path.to_string_lossy().to_string(),
        }
    }
}

/// Based on the given tab file, get the device path for the partition with mount point `path`.
pub fn get_device_path(tab_file_path: &Path, path: &Path) -> Result<PathBuf, Error> {
    let findmnt_output_json = Dependency::Findmnt
        .cmd()
        .arg("--tab-file")
        .arg(tab_file_path)
        .arg("--json")
        .arg("--output")
        .arg("source,target,fstype,vfs-options,fs-options,freq,passno")
        .arg("--mountpoint")
        .arg(path)
        .output_and_check()
        .context(format!("Failed to find {path:?} in {tab_file_path:?}"))?;
    let map = parse_findmnt_output(findmnt_output_json.as_str())?;
    if map.len() != 1 {
        bail!(
            "Unexpected number of entries in the tab file matching the mount point '{}'",
            path.display()
        );
    }

    let device_path = map.get(path).context(format!(
        "Failed to find entry in the tab file matching the mount point '{}'",
        path.display()
    ))?;

    Ok(device_path.clone())
}

/// Parse the output of the `findmnt` utility into a map of mount points to device paths.
fn parse_findmnt_output(findmnt_output: &str) -> Result<HashMap<PathBuf, PathBuf>, Error> {
    let payload: Value = serde_json::from_str(findmnt_output)
        .context("Failed to deserialize output of tab file reader")?;

    let filesystems = payload["filesystems"].as_array().context(format!(
        "Unexpected formatting of the findmnt utility, missing 'filesystems' in {payload:?}"
    ))?;

    // returns the first error or the list of results
    filesystems.iter().map(parse_findmnt_entry).collect()
}

/// Parse a single entry from the `findmnt` utility output.
fn parse_findmnt_entry(entry: &Value) -> Result<(PathBuf, PathBuf), Error> {
    let device_path = entry["source"].as_str().context(format!(
        "Unexpected formatting of the findmnt utility, missing 'source' in {entry:?}"
    ))?;

    let mount_path = entry["target"].as_str().context(format!(
        "Unexpected formatting of the findmnt utility, missing 'target' in {entry:?}"
    ))?;

    Ok((PathBuf::from(mount_path), PathBuf::from(device_path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{
        collections::HashMap,
        io::Write,
        path::{Path, PathBuf},
        sync::{Mutex, OnceLock},
    };

    use log::{Level, Log, Metadata, Record};
    use tempfile::NamedTempFile;

    use trident_api::constants::ESP_MOUNT_POINT_PATH;

    static CAPTURED_WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static WARNING_CAPTURE_LOGGER: WarningCaptureLogger = WarningCaptureLogger;

    struct WarningCaptureLogger;

    impl Log for WarningCaptureLogger {
        fn enabled(&self, metadata: &Metadata) -> bool {
            metadata.level() == Level::Warn
        }

        fn log(&self, record: &Record) {
            if self.enabled(record.metadata()) {
                CAPTURED_WARNINGS
                    .lock()
                    .unwrap()
                    .push(record.args().to_string());
            }
        }

        fn flush(&self) {}
    }

    fn enable_warning_capture() {
        static LOGGER_INIT: OnceLock<()> = OnceLock::new();
        LOGGER_INIT.get_or_init(|| {
            log::set_logger(&WARNING_CAPTURE_LOGGER).expect("test logger should be unset");
            log::set_max_level(log::LevelFilter::Warn);
        });
    }

    #[test]
    fn test_merge_with_existing_example() {
        let tab_file = TabFile {
            entries: vec![
                TabFileEntry::new_path("/dev/new", "/data", TabFileSystemType::Auto),
                TabFileEntry::new_path("/dev/new2", "/other", TabFileSystemType::Auto),
                TabFileEntry::new_tmpfs("/tmpfs"),
                TabFileEntry::new_swap("/dev/sda"),
            ],
        };
        let existing = "# Header comment\n\
            /dev/old /data auto defaults 0 2\n\
            /dev/keep /keep auto defaults 0 2\n\
            /dev/some /tmpfs tmpfs defaults 0 0\n";
        let expected = "# Header comment\n\
            # /dev/old /data auto defaults 0 2 # Entry replaced by Trident\n\
            /dev/keep /keep auto defaults 0 2\n\
            # /dev/some /tmpfs tmpfs defaults 0 0 # Entry replaced by Trident\n\
            \n\
            # Entries below were created by Trident:\n\
            /dev/new /data auto defaults 0 2\n\
            /dev/new2 /other auto defaults 0 2\n\
            tmpfs /tmpfs tmpfs defaults 0 2\n\
            /dev/sda none swap defaults 0 0\n";

        assert_eq!(tab_file.merge_with_existing(existing), expected);
    }

    #[test]
    fn test_merge_with_existing_preserves_comments_blank_and_malformed_lines() {
        enable_warning_capture();
        CAPTURED_WARNINGS.lock().unwrap().clear();

        let tab_file = TabFile {
            entries: vec![TabFileEntry::new_path(
                "/dev/new",
                "/data",
                TabFileSystemType::Auto,
            )],
        };
        let existing = concat!(
            "  # Header comment  \n",
            "\n",
            "\t \n",
            "malformed\n",
            "  /dev/old   /data   auto defaults 0 2  \n",
            "/dev/keep /keep auto defaults 0 2",
        );
        let expected = concat!(
            "  # Header comment  \n",
            "\n",
            "\t \n",
            "malformed\n",
            "#   /dev/old   /data   auto defaults 0 2   # Entry replaced by Trident\n",
            "/dev/keep /keep auto defaults 0 2\n",
            "\n",
            "# Entries below were created by Trident:\n",
            "/dev/new /data auto defaults 0 2\n",
        );

        assert_eq!(tab_file.merge_with_existing(existing), expected);
        assert!(CAPTURED_WARNINGS.lock().unwrap().iter().any(|message| {
            message == "Ignoring malformed tab file line without a mount point: \"malformed\""
        }));
    }

    #[test]
    fn test_merge_with_existing_empty() {
        let tab_file = TabFile {
            entries: vec![TabFileEntry::new_path(
                "/dev/new",
                "/data",
                TabFileSystemType::Auto,
            )],
        };

        assert_eq!(
            tab_file.merge_with_existing(""),
            "# Entries below were created by Trident:\n/dev/new /data auto defaults 0 2\n"
        );
    }

    #[test]
    fn test_merge_with_existing_does_not_conflict_with_swap_mount_point() {
        let tab_file = TabFile {
            entries: vec![TabFileEntry::new_swap("/dev/new-swap")],
        };
        let existing = "/dev/old none swap defaults 0 0";

        assert_eq!(
            tab_file.merge_with_existing(existing),
            "/dev/old none swap defaults 0 0\n\n\
             # Entries below were created by Trident:\n\
             /dev/new-swap none swap defaults 0 0\n"
        );
    }

    #[test]
    fn test_merge_and_write_round_trip() {
        let tab_file = TabFile {
            entries: vec![TabFileEntry::new_path(
                "/dev/new",
                "/data",
                TabFileSystemType::Auto,
            )],
        };
        let existing = "# Keep this comment\n/dev/keep /keep auto defaults 0 2\n";
        let mut tmpfile = NamedTempFile::new().unwrap();
        tmpfile.write_all(existing.as_bytes()).unwrap();

        tab_file.merge_and_write(tmpfile.path()).unwrap();

        assert_eq!(
            std::fs::read_to_string(tmpfile.path()).unwrap(),
            tab_file.merge_with_existing(existing)
        );
    }

    #[test]
    fn test_merge_and_write_missing_file() {
        let tab_file = TabFile::default();
        let tmpfile = NamedTempFile::new().unwrap();
        let missing_path = tmpfile.path().to_path_buf();
        drop(tmpfile);

        let error = tab_file.merge_and_write(&missing_path).unwrap_err();

        assert!(error
            .to_string()
            .contains("Failed to read existing fstab file"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_merge_and_write_write_error() {
        let existing = match std::fs::read_to_string("/proc/version") {
            Ok(existing) => existing,
            Err(error) => {
                eprintln!("Skipping /proc/version write-error test: {error}");
                return;
            }
        };
        assert!(!existing.is_empty());

        let error = TabFile::default()
            .merge_and_write("/proc/version")
            .unwrap_err();

        assert!(error
            .to_string()
            .contains("Failed to write merged /proc/version"));
    }

    #[test]
    fn test_get_device_path() {
        let tab_file_contents = indoc::indoc! {r#"
                /dev/sda1 /boot/efi vfat defaults 0 0
                /dev/sda2 / ext4 errors=remount-ro 0 0
                /dev/sdb1 /random ext4 defaults 0 2
            "#}
        .to_owned();

        // Save that temporary file
        let mut tmpfile = NamedTempFile::new().unwrap();
        tmpfile.write_all(tab_file_contents.as_bytes()).unwrap();
        tmpfile.flush().unwrap();

        assert_eq!(
            get_device_path(tmpfile.path(), Path::new(ESP_MOUNT_POINT_PATH)).unwrap(),
            PathBuf::from("/dev/sda1")
        );

        assert_eq!(
            get_device_path(tmpfile.path(), Path::new(ROOT_MOUNT_POINT_PATH)).unwrap(),
            PathBuf::from("/dev/sda2")
        );

        assert_eq!(
            get_device_path(tmpfile.path(), Path::new("/random")).unwrap(),
            PathBuf::from("/dev/sdb1")
        );

        // non-existing mount point
        assert_eq!(
            get_device_path(tmpfile.path(), Path::new("/foobar"))
                .err()
                .unwrap()
                .to_string(),
            format!("Failed to find \"/foobar\" in {:?}", tmpfile.path())
        );

        // non-existing input file
        assert_eq!(
            get_device_path(Path::new("/does-not-exist"), Path::new("/foobar"))
                .err()
                .unwrap()
                .to_string(),
            "Failed to find \"/foobar\" in \"/does-not-exist\""
        );

        let mut tmpfile = NamedTempFile::new().unwrap();
        tmpfile.write_all("malformed".as_bytes()).unwrap();
        tmpfile.flush().unwrap();

        // malformed input file
        assert_eq!(
            get_device_path(tmpfile.path(), Path::new("/foobar"))
                .err()
                .unwrap()
                .to_string(),
            format!("Failed to find \"/foobar\" in {:?}", tmpfile.path())
        );

        let mut tmpfile = NamedTempFile::new().unwrap();
        tmpfile
            .write_all((tab_file_contents + "\n/dev/sdb1q /random ext4 defaults 0 2").as_bytes())
            .unwrap();
        tmpfile.flush().unwrap();

        // pick the latter
        assert_eq!(
            get_device_path(tmpfile.path(), Path::new("/random")).unwrap(),
            PathBuf::from("/dev/sdb1q")
        );
    }

    #[test]
    fn test_parse_findmnt_entry() {
        let input_json = r#"{"source":"foo","target":"bar"}"#;
        let input = serde_json::from_str::<serde_json::Value>(input_json).unwrap();

        assert_eq!(
            super::parse_findmnt_entry(&input).unwrap(),
            (PathBuf::from("bar"), PathBuf::from("foo"))
        );

        // missing target
        let input_json = r#"{"source":"foo"}"#;
        let input = serde_json::from_str::<serde_json::Value>(input_json).unwrap();
        assert!(super::parse_findmnt_entry(&input).is_err());

        // missing source
        let input_json = r#"{"target":"foo"}"#;
        let input = serde_json::from_str::<serde_json::Value>(input_json).unwrap();
        assert!(super::parse_findmnt_entry(&input).is_err());

        // missing target and source
        let input_json = r#"{"foo":"foo"}"#;
        let input = serde_json::from_str::<serde_json::Value>(input_json).unwrap();
        assert!(super::parse_findmnt_entry(&input).is_err());
    }

    #[test]
    fn test_parse_findmnt_output() {
        let input = r#"{"filesystems": [{"source":"foo","target":"bar"}]}"#;
        let output: HashMap<PathBuf, PathBuf> = [(PathBuf::from("bar"), PathBuf::from("foo"))]
            .iter()
            .cloned()
            .collect();
        assert_eq!(super::parse_findmnt_output(input).unwrap(), output);

        // missing target
        let input = r#"{"filesystems": [{"source":"foo"}]}"#;
        assert!(super::parse_findmnt_output(input).is_err());

        // missing source
        let input = r#"{"filesystems": [{"target":"foo"}]}"#;
        assert!(super::parse_findmnt_output(input).is_err());

        // missing target and source
        let input = r#"{"filesystems": [{"foo":"foo"}]}"#;
        assert!(super::parse_findmnt_output(input).is_err());

        let input = r#"{"filesystems": []}"#;
        assert!(super::parse_findmnt_output(input).unwrap().is_empty());

        let input = r#"{"filesystems": [{"source":"foo","target":"bar"},{"source":"foo2","target":"bar2"}]}"#;
        assert_eq!(super::parse_findmnt_output(input).unwrap().len(), 2);

        // no filesystems
        let input = r#"{"foo": []}"#;
        assert!(super::parse_findmnt_output(input).is_err());

        // filesystems is not an array
        let input = r#"{"filesystems": {"foo": "bar"}}"#;
        assert!(super::parse_findmnt_output(input).is_err());

        // one entry is malformed
        let input = r#"{"filesystems": [{"source":"foo","target":"bar"},{"sourcssse":"foo2","target":"bar"},{"source":"foo2","target":"bar"}]}"#;
        assert!(super::parse_findmnt_output(input).is_err());
    }
}
