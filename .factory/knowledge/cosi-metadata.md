# COSI metadata

The runtime serde types and inline deserialization tests live in
`crates/trident/src/osimage/cosi/metadata.rs`; validation is separate in
`crates/trident/src/osimage/cosi/validation.rs`. `CosiMetadata` literals also occur in
`derived_hc.rs` and `mod.rs` in that directory. Run focused tests with
`cargo test -p trident osimage::cosi::metadata::tests --no-fail-fast`.

The bundled extensions example in `docs/Reference/Composable-OS-Image.md` is a fragment;
`tests/cosi/metadata_samples/v1.3/valid/bundled-extensions.json` is a complete sample.
Check the provenance and exact values of any example required by a task rather than assuming
another example with the same IDs is identical. When testing retention of the image and
uncompressed hashes, use distinct valid values so swapped fields cannot pass unnoticed.
