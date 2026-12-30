use std::{fs, path::Path, sync::Mutex, thread::ThreadId};

use log::{Log, Metadata, Record};
use osutils::{
    filesystems::TabFileSystemType,
    tabfile::{TabFile, TabFileEntry},
};
use tempfile::{NamedTempFile, TempDir};

struct CaptureLogger;

static WARNINGS: Mutex<Vec<(ThreadId, String)>> = Mutex::new(Vec::new());

impl Log for CaptureLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &Record<'_>) {
        if record.level() == log::Level::Warn {
            WARNINGS
                .lock()
                .unwrap()
                .push((std::thread::current().id(), record.args().to_string()));
        }
    }

    fn flush(&self) {}
}

fn path_file(mount: &str) -> TabFileEntry {
    TabFileEntry::new_path("/dev/sda1", mount, TabFileSystemType::Auto)
}

fn merge_tab() -> TabFile {
    TabFile {
        entries: vec![path_file("/data")],
    }
}

#[test]
fn public_signatures_and_issue_example() {
    let tab = TabFile {
        entries: vec![
            TabFileEntry::new_path("/dev/new", "/data", TabFileSystemType::Auto),
            TabFileEntry::new_path("/dev/new2", "/other", TabFileSystemType::Auto),
            TabFileEntry::new_tmpfs("/tmpfs"),
            TabFileEntry::new_swap("/dev/sda"),
        ],
    };
    let existing = "# Header comment\n/dev/old /data auto defaults 0 2\n/dev/keep /keep auto defaults 0 2\n/dev/some /tmpfs tmpfs defaults 0 0\n";
    let merged = tab.merge_with_existing(existing);

    assert_eq!(
        merged,
        concat!(
            "# Header comment\n",
            "# /dev/old /data auto defaults 0 2 # Entry replaced by Trident\n",
            "/dev/keep /keep auto defaults 0 2\n",
            "# /dev/some /tmpfs tmpfs defaults 0 0 # Entry replaced by Trident\n",
            "\n",
            "# Entries below were created by Trident:\n",
            "/dev/new /data auto defaults 0 2\n",
            "/dev/new2 /other auto defaults 0 2\n",
            "tmpfs /tmpfs tmpfs defaults 0 2\n",
            "/dev/sda none swap defaults 0 0\n",
        )
    );

    let temp = NamedTempFile::new().unwrap();
    fs::write(temp.path(), existing).unwrap();
    tab.merge_and_write(temp.path()).unwrap();
    assert_eq!(fs::read_to_string(temp.path()).unwrap(), merged);
}

#[test]
fn preserves_comments_blanks_malformed_and_nonconflicting_lines() {
    let _ = log::set_logger(&CaptureLogger);
    log::set_max_level(log::LevelFilter::Warn);
    WARNINGS.lock().unwrap().clear();
    let calling_thread = std::thread::current().id();

    let existing =
        "# column-zero\n  # indented /data ext4 defaults 0 2\n\n   \nmalformed\n/dev/sdb1 /home ext4 defaults 0 2\n";
    let output = merge_tab().merge_with_existing(existing);

    assert_eq!(
        output,
        concat!(
            "# column-zero\n",
            "  # indented /data ext4 defaults 0 2\n",
            "\n",
            "   \n",
            "malformed\n",
            "/dev/sdb1 /home ext4 defaults 0 2\n",
            "\n",
            "# Entries below were created by Trident:\n",
            "/dev/sda1 /data auto defaults 0 2\n",
        )
    );
    let warnings = WARNINGS.lock().unwrap();
    let thread_warnings: Vec<_> = warnings
        .iter()
        .filter(|(thread, _)| *thread == calling_thread)
        .collect();
    assert_eq!(thread_warnings.len(), 1);
    assert!(thread_warnings[0].1.contains("malformed"));
}

#[test]
fn comments_every_matching_duplicate_and_indented_line() {
    let existing =
        "/dev/sda1 /data ext4 defaults 0 2\n  /dev/sdb1  /data  xfs defaults 0 2\n/dev/sdc1 /other ext4 defaults 0 2\n";
    assert_eq!(
        merge_tab().merge_with_existing(existing),
        concat!(
            "# /dev/sda1 /data ext4 defaults 0 2 # Entry replaced by Trident\n",
            "#   /dev/sdb1  /data  xfs defaults 0 2 # Entry replaced by Trident\n",
            "/dev/sdc1 /other ext4 defaults 0 2\n",
            "\n",
            "# Entries below were created by Trident:\n",
            "/dev/sda1 /data auto defaults 0 2\n",
        )
    );
}

#[test]
fn compares_paths_lexically_and_excludes_none() {
    let tab = TabFile {
        entries: vec![path_file("/data"), TabFileEntry::new_swap("/dev/swap")],
    };
    let existing =
        "/dev/a /data/ ext4 defaults 0 2\n/dev/b /data2 ext4 defaults 0 2\n/dev/c none swap defaults 0 0\n";
    assert_eq!(
        tab.merge_with_existing(existing),
        "# /dev/a /data/ ext4 defaults 0 2 # Entry replaced by Trident\n\
         /dev/b /data2 ext4 defaults 0 2\n\
         /dev/c none swap defaults 0 0\n\
         \n\
         # Entries below were created by Trident:\n\
         /dev/sda1 /data auto defaults 0 2\n\
         /dev/swap none swap defaults 0 0\n"
    );
}

#[test]
fn disabled_path_entries_still_conflict_and_render_disabled() {
    let tab = TabFile {
        entries: vec![path_file("/data").with_disabled_reason(Some("created but disabled"))],
    };
    assert_eq!(
        tab.merge_with_existing("/dev/old /data ext4 defaults 0 2\n"),
        "# /dev/old /data ext4 defaults 0 2 # Entry replaced by Trident\n\
         \n\
         # Entries below were created by Trident:\n\
         # created but disabled\n\
         # /dev/sda1 /data auto defaults 0 2\n"
    );
}

#[test]
fn empty_and_empty_entries_merge_exactly() {
    let tab = merge_tab();
    assert_eq!(
        tab.merge_with_existing(""),
        "# Entries below were created by Trident:\n/dev/sda1 /data auto defaults 0 2\n"
    );

    let empty = TabFile::default();
    assert_eq!(
        empty.merge_with_existing("existing\n"),
        "existing\n\n# Entries below were created by Trident:\n"
    );
}

#[test]
fn handles_final_newlines_crlf_and_blank_only_input() {
    let tab = merge_tab();
    assert_eq!(
        tab.merge_with_existing("one /other ext4 defaults 0 2\n"),
        "one /other ext4 defaults 0 2\n\n# Entries below were created by Trident:\n/dev/sda1 /data auto defaults 0 2\n"
    );
    assert_eq!(
        tab.merge_with_existing("one /other ext4 defaults 0 2"),
        "one /other ext4 defaults 0 2\n\n# Entries below were created by Trident:\n/dev/sda1 /data auto defaults 0 2\n"
    );
    assert_eq!(
        tab.merge_with_existing("# comment\r\n\r\n"),
        "# comment\n\n\n# Entries below were created by Trident:\n/dev/sda1 /data auto defaults 0 2\n"
    );
    assert_eq!(
        tab.merge_with_existing("\n   \n"),
        "\n   \n\n# Entries below were created by Trident:\n/dev/sda1 /data auto defaults 0 2\n"
    );
}

#[test]
fn merge_and_write_writes_exact_bytes_to_existing_file() {
    let tab = merge_tab();
    let temp = NamedTempFile::new().unwrap();
    fs::write(temp.path(), "/dev/old /data ext4 defaults 0 2\n").unwrap();
    tab.merge_and_write(temp.path()).unwrap();
    let result = fs::read(temp.path()).unwrap();
    assert_eq!(
        result,
        b"# /dev/old /data ext4 defaults 0 2 # Entry replaced by Trident\n\n# Entries below were created by Trident:\n/dev/sda1 /data auto defaults 0 2\n"
    );
}

#[test]
fn merge_and_write_reports_missing_directory_and_invalid_utf8_read_errors() {
    let tab = merge_tab();
    let temp = TempDir::new().unwrap();
    let missing = temp.path().join("missing-fstab");
    let error = tab.merge_and_write(&missing).unwrap_err();
    assert!(error
        .to_string()
        .contains("Failed to read existing fstab file"));
    assert!(!missing.exists());

    let error = tab.merge_and_write(temp.path()).unwrap_err();
    assert!(error
        .to_string()
        .contains("Failed to read existing fstab file"));

    let invalid = temp.path().join("invalid-fstab");
    fs::write(&invalid, [0xff, 0xfe, 0xfd]).unwrap();
    let error = tab.merge_and_write(&invalid).unwrap_err();
    assert!(error
        .to_string()
        .contains("Failed to read existing fstab file"));
}

#[cfg(target_os = "linux")]
#[test]
fn merge_and_write_reports_proc_write_context() {
    let procfs = Path::new("/proc/version");
    fs::read_to_string(procfs).expect("environment precondition: /proc/version must be readable");
    let tab = merge_tab();
    let error = tab.merge_and_write(procfs).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("Failed to write merged {}", procfs.display())
    );
}

#[test]
fn write_still_overwrites_and_render_is_unchanged() {
    let tab = merge_tab();
    let temp = NamedTempFile::new().unwrap();
    fs::write(temp.path(), "unmanaged content\n").unwrap();

    tab.write(temp.path()).unwrap();
    assert_eq!(fs::read_to_string(temp.path()).unwrap(), tab.render());
    assert_eq!(tab.render(), "/dev/sda1 /data auto defaults 0 2\n");
}
