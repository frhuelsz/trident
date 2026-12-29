# Repository settings for the software factory

Build, test and validation commands and repository rules for factory agents working on Trident.
Maintained by `factory-analyst`.

## Conventions

- Follow `CONTRIBUTING.md` and the contributing guide it links. The previously referenced
  `.github/copilot-instructions.md` is absent at revision `c0c6ab4`; check whether it exists
  before relying on it in another checkout.
- `AGENTS.md` files, where present in a directory, add local rules for that directory.

## Session limit

```
session_limit_minutes: 59   # Copilot cloud agent session; other runtimes may override
stop_new_work_at: 0.7       # start no new rework loop or task after this fraction
final_verification_until: 0.85  # re-verifying committed, reviewed work may still start until here
```

## Build, test and validate

| Purpose | Command |
|---|---|
| Targeted Rust tests (task loop) | `cargo test -p <crate> <module or test name>` |
| Rust lint (task loop) | `cargo clippy --locked -p <crate> -- -D warnings && cargo clippy --locked -p <crate> --all-features --tests -- -D warnings`. Run both: some lints, such as `items_after_test_module`, fire only with `--tests`. |
| Rust lint (whole workspace) | `make check` |
| Full source validation (integration test) | `scripts/cloud-agent/validate.sh all` |
| Validation groups | `scripts/cloud-agent/validate.sh format`, `rust`, `go` or `tailor` |

`validate.sh` runs source-only validation that does not need virtual machine images. Tests that
need images, hardware or the end-to-end environments cannot run in the factory; record the
acceptance criteria that depend on them as `unverified (environment)` with what a human must run.
On a standard hosted runner with a cold build cache, `validate.sh all` takes about 11 minutes;
give it a timeout of at least 25 minutes and the integration run at least twice the baseline.
The `all` group runs format, Rust, Go, then Tailor and stops on the first failure (`set -e`).
If it fails, run each validation group it did not reach separately so all groups are covered.
Within Rust, the script runs `make check`, `make validate-api-schema`, then `make test`.
If `make check` stops at a lint, run the remaining Clippy variants listed in `Makefile`
and the unreached schema and test commands separately. `make test` runs
`cargo test --all --no-fail-fast`; this checkout has no separate `trident-client` workspace
package. Compare failures with the baseline, and do not treat an unreached check as a pass.

Baseline observations to recheck, not assumed current failures:
- At base `c0c6ab4`, all four workspace Clippy variants failed on `unnecessary_unwrap` in
  `crates/trident/src/engine/storage/partitioning.rs`. Go validation failed vet on an error
  formatting directive in `tools/storm/servicing/tests/update.go`. Both are source failures,
  not environment limitations.
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk that may
  not exist on a runner. Its absence caused two test failures at that base; compare the actual
  error and environment before classifying a failure.
Do not skip these tests; compare baseline and change results.

`tools/tailor/` is absent at `c0c6ab4`; `validate.sh tailor` reports not applicable in that
case, rather than a Tailor test pass. If the workspace exists in a later checkout, the script
runs its format, lint and tests separately from the root workspace.

## Rules

- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate checked-in
  files with `make build-api-docs` and check the schema with `make validate-api-schema`.
