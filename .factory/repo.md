# Repository settings for the software factory

Build, test and validation commands and repository rules for factory agents working on Trident.
Maintained by `factory-analyst`.

## Conventions

- `.github/copilot-instructions.md` is the authoritative guide to this repository's conventions:
  Rust nits (imports, visibility, error handling, logging, tests, serde types, Cargo hygiene),
  the crate map, "where does this code go", layering rules, code reuse, review etiquette and pull
  request descriptions. Read the sections relevant to your role before acting.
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
| Targeted Tailor tests (task loop) | `cd tools/tailor && cargo +1.98.1 test --locked -p <crate> [--test <target>] [<name>]` |
| Tailor lint (task loop) | `cd tools/tailor && cargo +1.98.1 fmt --all --check && cargo +1.98.1 clippy --workspace --all-targets --locked -- -D warnings` |

`validate.sh` runs source-only validation that does not need virtual machine images. Tests that
need images, hardware or the end-to-end environments cannot run in the factory; record the
acceptance criteria that depend on them as `unverified (environment)` with what a human must run.
On a standard hosted runner with a cold build cache, `validate.sh all` takes about 11 minutes;
give it a timeout of at least 25 minutes and the integration run at least twice the baseline.
The `all` group runs format, Rust, Go, then Tailor and stops on the first failure (`set -e`).
If it fails, run each validation group it did not reach separately so all groups are covered.
The Rust group ends with `make test`, which runs `cargo test --all --no-fail-fast`; there is
no separate client command in the current `Makefile`. The local gRPC client is in
`crates/trident/src/grpc_client/`, not a separate `trident-client` workspace package.
The `grpc_client` test filter selected zero tests; do not infer client behavior coverage
from a successful filtered run.

For isolated API tests use `cargo test --locked -p trident_api -p sysdefs --all-features`
(catalog suite `rust-unit-api`). A default-feature `trident_api` test run failed to compile
on a baseline due to missing derive macros and `serde_json` in test sources; compare with the
baseline rather than treating an all-features pass as a default-feature pass.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use `/dev/sda` as a
  fixture disk path. Its absence caused `test_validate_host_config_pass` and
  `test_validate_host_config_encryption_invalid_fail` to fail on a baseline; compare the
  actual error and environment before classifying a failure.
- Go validation previously failed vet in `tools/storm/servicing/tests/update.go` because
  `logrus.Errorf` used `%w`. This is a source failure, not an environment gap; recheck it.
- On an earlier base, `TestUefiFallbackScriptMatchesLegacy` failed because the embedded script
  in `tools/storm/e2e/scenario/uefi_fallback.go` differed from
  `tests/e2e_tests/helpers/uefi_fallback_validation_script.txt`. This was a source/test
  failure, not an environment limitation; recheck it on each baseline.
Do not skip these tests; compare baseline and change results.

When `tools/tailor/` is present, Tailor is a separate Cargo workspace with its own pinned toolchain
(`tools/tailor/rust-toolchain.toml`); root-workspace Cargo commands and `make check` do not cover
it. A coder or reviewer changing Tailor runs the Tailor lint row above, not only its tests:
`validate.sh tailor` fails on any fmt or clippy finding. Its CLI integration tests live in
`tools/tailor/crates/tailor/tests/` and its dry-runs need no container daemon. The workspace
reports four ignored live-network tests; a pass does not mean they ran. When probing mutations in
a copy of the workspace, also give the copy its own `CARGO_TARGET_DIR`: a shared target kept
mutated artifacts after the copy was removed.
When it is absent, `scripts/cloud-agent/validate.sh tailor` reports not applicable; do not
run commands that assume the directory exists.

The test-impact catalog may refer to paths and suites from a different repository revision.
Run `python3 .github/skills/factory-tests/select.py check`, inspect any drift, and verify
selected commands and their prerequisites against this checkout. A capability probe alone
does not establish that the referenced source or image recipes exist. Record missing coverage;
do not report a shorter build command as the complete `make-build` suite.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
