# COSI metadata

- The model and deserialization tests are in `crates/trident/src/osimage/cosi/metadata.rs`;
  version-gated validation and JSON fixture tests are in
  `crates/trident/src/osimage/cosi/validation.rs`. The `parse_and_validate` test helper
  exercises both deserialization and validation.
- `cargo test --locked -p trident test_cosi_1_1_validation` exercises v1.1 bootloader
  cases. `cargo test --locked -p trident test_mshv_bootloader_type_deserialization` checks
  the MSHV serde variant and unknown fallback.
- Successful validation alone does not establish that warnings were emitted. The
  `test_mshv_warning_capture_parent` test in `validation.rs` runs an exact child test
  with `--nocapture`, checks child success and asserts both warning messages. The isolated
  process avoids contention for the process-global logger. Run it with
  `cargo test --locked -p trident test_mshv_warning_capture_parent`.
- For bootloader contract changes, compare the implementation with
  `docs/Reference/Composable-OS-Image.md` and
  `docs/Reference/Composable-OS-Image/cosi-metadata-v1.2.schema.json` early. The
  implementation recognizes `efitreeloader-mshv-systemd-boot`, but the reference and
  v1.2 schema currently list only `systemd-boot` and `grub`. Flag any contract mismatch
  and coordinate specification/schema changes within the approved scope; do not assume
  an internal enum change has no documentation impact.
