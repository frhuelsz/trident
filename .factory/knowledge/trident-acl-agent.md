# Trident ACL agent

The ACL-agent annotation reconcile implementation is primarily under
`crates/trident-acl-agent/src/annotations/`.

## Relevant files

- `protocol.rs` defines update request types, validation, and request-operation variants.
- `orchestrator.rs` owns snapshot extraction, invalid-request reconciliation, status publication,
  completed-operation dedupe, and the inline focused tests for this behavior.
- `state.rs` owns the persistent completed-operation state used by status dedupe.

## Targeted checks

- `cargo test -p trident-acl-agent annotations::orchestrator`
- `cargo test -p trident-acl-agent annotations::protocol`

Run these in the task loop for changes to snapshot extraction or request/status behavior.

## Malformed update annotations

When full `UpdateRequest` deserialization fails, fallback identity recovery must be conservative:

- only unambiguous top-level identity fields may be used;
- duplicate or non-string identity fields are not attributable;
- an incomplete top-level map is not attributable even if required fields appeared before the
  syntax error;
- a complete object followed only by genuinely invalid trailing text may remain attributable,
  but a second complete JSON value or object in the suffix makes it ambiguous;
- nested lookalikes are ignored.

The existing invalid-request reconcile branch and `record_and_publish` route must be reused;
new fallback behavior must not create a separate status publication path.
