# COSI validation

- Validation and its JSON-based unit tests are in
  `crates/trident/src/osimage/cosi/validation.rs`; run
  `cargo test --locked -p trident osimage::cosi::validation::tests::`.
- COSI `osRelease` is parsed as `OsRelease` (`crates/osutils/src/osrelease.rs`).
  `get_distro()` identifies ACL only when both the Azure Linux ID and the ACL variant match;
  that is not equivalent to checking `variant_id` alone. Choose the condition required by
  the contract.
- For versioned validation exceptions, test both the version boundary and later versions,
  exact matches and similar non-matches, and any dependent rules that must still apply.
  Update the root field requirements, object prose and revision history in
  `docs/Reference/Composable-OS-Image.md` consistently; distinguish Trident-specific
  behavior from general COSI requirements.
