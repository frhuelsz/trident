# Dependency commands

`crates/osutils/src/dependencies.rs` defines the shared external-command wrapper. When planning
changes to its callers, check the builder signatures: `arg` and `args` borrow mutably, while
`with_arg` and `with_stdin` consume and return the owned command. Use owned builders together,
or bind a mutable command and use the mutable methods.

`output_and_check()` returns stdout decoded lossily; use `raw_output_and_check()` and explicit
decoding when a caller must reject invalid UTF-8. `crates/osmodifier/src/users.rs` demonstrates
the strict conversion and trimming.

For changes to stdin handling, `timeout 90s cargo test --locked -p osutils dependencies::tests`
exercises replacement, empty input, early child exit and large-payload pipe progress. The timeout
bounds a potential hang; keep it when checking changes to concurrent pipe handling.
