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
Within Rust, `make check`, `make validate-api-schema`, and `make test` run in that order; if
one fails, run the unreached commands separately and report every result.

### Preparation and baseline preflight

- `scripts/cloud-agent/setup.sh` pins root Rust to 1.93.1 with `clippy` and `rustfmt`. Use
  `RUSTUP_TOOLCHAIN=1.93.1` for root validation; a newer stable toolchain produced different
  Clippy findings. Install the pinned toolchain with
  `rustup toolchain install 1.93.1 --profile minimal --component clippy,rustfmt` if needed.
- At base `f2b10de`, setup stops at `make install-protoc` because the target does not exist.
  Recheck the Makefile on the current revision. On Ubuntu, installing `protobuf-compiler` and
  `libprotobuf-dev` supplied both `protoc` and its standard includes for validation. Setup
  also specifies the Go protobuf generator versions; ensure both generators are installed and
  their Go binary directory is on `PATH`.
- `make check` runs before `make test` creates `.cargo/config`. If registry configuration
  blocks the baseline, the Makefile's `make OVERRIDE_RUST_FEED=true .cargo/config` creates
  the ignored local override before validation; do not edit the tracked configuration.
- At base `f2b10de`, `tools/tailor/` is absent, so `scripts/cloud-agent/validate.sh tailor`
  fails and full validation cannot complete. Check `test -d tools/tailor` early; if absent,
  record the blocker and ask for help rather than treating other groups as full validation.
  This preflight does not replace the required validation runs.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `8f3b28e`;
  compare the actual error and environment before classifying a failure.
- At the same base, `TestUefiFallbackScriptMatchesLegacy` failed because the embedded script
  in `tools/storm/e2e/scenario/uefi_fallback.go` differed from
  `tests/e2e_tests/helpers/uefi_fallback_validation_script.txt`. This was a source/test
  failure, not an environment limitation; recheck it on each baseline.
Do not skip these tests; compare baseline and change results.

When present, Tailor (`tools/tailor/`) is a separate Cargo workspace; `validate.sh` pins its
toolchain to 1.98.1. Root-workspace Cargo commands and `make check` do not cover it. A coder or
reviewer changing Tailor runs the Tailor lint row above, not only its tests:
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
