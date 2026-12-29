# Boot test notes

UKI staging, installation, enumeration and their filesystem tests live in
`crates/trident/src/engine/boot/uki.rs`. Run the focused tests with
`cargo test --locked -p trident engine::boot::uki::tests -- --test-threads=1`.
For filename and candidate changes, check the exact requested file-selection
rules, including directories, symlinks and non-UTF-8 names; passing tests can
otherwise encode a narrower contract. Filesystem tests do not exercise actual
EFI variable writes or booting. Use the selected VM suites for that coverage.
