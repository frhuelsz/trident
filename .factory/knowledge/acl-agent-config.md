# ACL agent configuration

`crates/trident-acl-agent/src/core/config.rs` parses environment variables via
`AgentConfig::from_vars` and constructs the redacted effective-config view logged at startup by
`crates/trident-acl-agent/src/main.rs`. The config module has cluster-free tests for parsing and
the startup summary.

For requirements about error messages, test the actual required display surface: an
`anyhow::Error`'s ordinary `to_string()` may omit details present in its alternate formatted chain
(`format!("{err:#}")`). Assert both when the contract requires both.
