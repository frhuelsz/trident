# UKI staging

- `crates/trident/src/engine/boot/uki.rs` stages the UKI and its associated extra directory;
  `crates/osutils/src/uki.rs` contains the directory and addon suffixes and path helpers.
- The staging loop uses `Path::is_file`, which follows symlinks to regular files. Preserve that
  behavior unless a change explicitly requires otherwise; `DirEntry::file_type().is_file()` is
  not equivalent. `test_copy_uki_to_esp_with_addon` exercises the staging boundary.
- When changing supported extra files, inspect both copy and ignore logs as well as comments, and
  test the relevant symlink behavior alongside file contents and ignored entries.
