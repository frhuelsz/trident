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
If it fails, run each unreached check separately so all checks are covered. In particular, the Rust
group runs `make check`, `make validate-api-schema`, then `make test`; a failure in `make check`
means `validate.sh rust` will stop before schema and tests, so run `make validate-api-schema` and
`make test` directly. `make test` also stops at its first failing command; if workspace tests fail,
run the unreached client check separately:
`cargo test --locked -p trident-client --all-features --no-fail-fast`.
The validation script treats absent `tools/tailor` and absent Go generator inputs as not applicable.
Only use direct Tailor workspace commands below when `tools/tailor` is present.

Run Cargo commands sequentially when they share this workspace and target directory. Concurrent
Cargo checks and tests contend for the artifact lock and can inflate validation time without
providing useful parallelism; parallelize non-Cargo checks instead.

Baseline observations to recheck, not assumed current failures:
- The current source-validation baseline has workspace Clippy failures for
  `clippy::unnecessary_unwrap` at `crates/trident/src/engine/storage/partitioning.rs:195` and a Go
  vet failure for `%w` passed to `logrus.Errorf` at `tools/storm/servicing/tests/update.go:221`.
  The failures appeared on both the base and integrated change; recheck before attributing them to
  future changes.
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `8f3b28e`;
  compare the actual error and environment before classifying a failure.
- At the same base, `TestUefiFallbackScriptMatchesLegacy` failed because the embedded script
  in `tools/storm/e2e/scenario/uefi_fallback.go` differed from
  `tests/e2e_tests/helpers/uefi_fallback_validation_script.txt`. This was a source/test
  failure, not an environment limitation; recheck it on each baseline.
Do not skip these tests; compare baseline and change results.

When `tools/tailor/` is present, it is validated as a separate Cargo workspace by
`validate.sh tailor` with its pinned toolchain; root-workspace Cargo commands and `make check` do
not cover it. Its direct task-loop commands are listed above. Check the script and workspace
contents before relying on any Tailor-specific tests or environment details.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
