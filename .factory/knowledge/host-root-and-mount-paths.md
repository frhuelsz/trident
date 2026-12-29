# Host-root and mount-path resolution

- `HostStorage::path_to_filesystem()` returns the most-specific filesystem
  containing a path, so a lookup for `/usr` can return an ancestor mount such
  as `/`. If a caller requires an exact mount, also compare
  `mount_point_path()` with the requested path. `EngineContext::get_usr_block_device_id()`
  uses this check; that helper is also used by active-volume validation.
- `OsRelease::read_root()` resolves absolute and relative os-release symlinks
  within the supplied root, rather than following absolute targets in the
  current namespace. Use it when reading host `/etc/os-release` from a
  container. Rooted-link behavior and its traversal limit are covered by
  `crates/osutils/src/osrelease.rs` tests; host-root selection is tested in
  `crates/trident/src/engine/context/mod.rs`.
