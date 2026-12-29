# Storage subsystem testing

For image-dependent storage behavior, `EngineContext::with_image` in
`crates/trident/src/engine/context/test_utils.rs` accepts a `MockOsImage` with an `OsRelease`.
Tests in `crates/trident/src/subsystems/storage/mod.rs` set the host and image distros to
different values to verify that decisions use the image, and cover a context without an image.

The same module's configure tests use a context with an unresolved swap device and no
encryption or RAID configuration. In `crates/trident/src/subsystems/storage/fstab.rs`, swap
lookup fails before the fstab write, so the resulting error can distinguish an attempted
generation from a skipped one without writing the host fstab. Preserve those preconditions and
check the current control flow before reusing the pattern. Run focused tests with
`cargo test -p trident subsystems::storage::tests::configure_`.
