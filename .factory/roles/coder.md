# Coder guidance

- For ACL-agent configuration changes in `crates/trident-acl-agent/src/core/config.rs`,
  test direct struct defaults separately from environment-derived defaults. Check invalid
  values in the top-level error display and preserve unrelated error handling.
- For opt-in Node handling in `crates/trident-acl-agent/src/annotations/k8s.rs`, test
  disabled GET and watch paths against the returned Node data, not just success. For
  `OsUuid` conversions, assert the variant and exact relaxed text as well as display.
