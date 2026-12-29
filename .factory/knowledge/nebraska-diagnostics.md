# Nebraska diagnostic tests

The ACL agent's public diagnostic and mockito tests are in
`crates/trident-acl-agent/src/lib.rs`. The Nebraska client and wire types are in
`crates/trident-acl-agent/src/core/nebraska/`; `Client::app`, `send`, and `app_response`
provide request construction, transport/parsing, and response app validation.

Run `cargo test -p trident-acl-agent check_nebraska_reachable --locked` for the public
diagnostic tests, or `cargo test -p trident-acl-agent --locked` for the crate. When changing
the diagnostic, compare public rustdoc, `docs/Explanation/Trident-ACL-Agent.md`, and the CLI
value help in `crates/trident-acl-agent/src/cli.rs` with the actual request and success/error
classifications, including missing and mismatched apps, HTTP and XML. Verify rendered help after
building: `cargo build -p trident-acl-agent --locked`, then
`target/debug/trident-acl-agent --help`.
