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
| Rust lint | `make check` |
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
Within Rust, `make test` also stops at the first failing command. If the workspace tests fail,
run the unreached client check separately:
`cargo test --locked -p trident-client --all-features --no-fail-fast`.

`scripts/cloud-agent/setup.sh` calls `make install-protoc`, but that target is absent in this
checkout. On Ubuntu, the Rust baseline passed after installing `protobuf-compiler` and
`libprotobuf-dev`; the latter supplies standard protobuf definitions needed by the build. Go
validation also needs the generators pinned in the setup script. The failed setup script stops
before its remaining toolchain and cache setup, so prepare those separately and record what was
actually installed.

Baseline observations to recheck, not assumed current failures:
- At base `3a48ad8`, Go 1.25.14 reported that `logrus.Errorf` does not support `%w` in
  `tools/storm/servicing/tests/update.go`; it failed identically on the change. Compare the
  actual diagnostic and toolchain against the new baseline.
- At the same base, `tools/tailor/` was absent, so `validate.sh tailor` could not run. Check
  for the workspace before planning Tailor commands. If it is absent, record the group as
  unavailable and seek the workspace or guidance for the full-validation gate; do not treat it
  as passed or silently skip it.
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `8f3b28e`;
  compare the actual error and environment before classifying a failure.
- At the same base, `TestUefiFallbackScriptMatchesLegacy` failed because the embedded script
  in `tools/storm/e2e/scenario/uefi_fallback.go` differed from
  `tests/e2e_tests/helpers/uefi_fallback_validation_script.txt`. This was a source/test
  failure, not an environment limitation; recheck it on each baseline.
Do not skip these tests; compare baseline and change results.

`crates/trident-acl-agent/src/cli.rs` uses CRLF line endings; `git diff --check` reported the
added CRLF lines as trailing whitespace in this checkout. Inspect the bytes and compare with the
base before attributing such a report to line endings; do not ignore actual trailing whitespace.

When present, Tailor (`tools/tailor/`) is a separate Cargo workspace with its own pinned toolchain
(`tools/tailor/rust-toolchain.toml`); root-workspace Cargo commands and `make check` do not cover
it. A coder or reviewer changing Tailor runs the Tailor lint row above, not only its tests:
`validate.sh tailor` fails on any fmt or clippy finding. Its CLI integration tests live in
`tools/tailor/crates/tailor/tests/` and its dry-runs need no container daemon. The workspace
reports four ignored live-network tests; a pass does not mean they ran. When probing mutations in
a copy of the workspace, also give the copy its own `CARGO_TARGET_DIR`: a shared target kept
mutated artifacts after the copy was removed.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
