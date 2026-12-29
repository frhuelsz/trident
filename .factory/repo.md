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

`validate.sh` runs source-only validation that does not need virtual machine images. Tests that
need images, hardware or the end-to-end environments cannot run in the factory; record the
acceptance criteria that depend on them as `unverified (environment)` with what a human must run.
On a standard hosted runner with a cold build cache, `validate.sh all` takes about 11 minutes;
give it a timeout of at least 25 minutes and the integration run at least twice the baseline.
The `all` group runs format, Rust, Go, then Tailor and stops on the first failure (`set -e`).
If it fails, run each validation group it did not reach separately so all groups are covered.
Within Rust, `make test` runs `cargo test --all --no-fail-fast` for the workspace listed in the
root `Cargo.toml`. Do not infer extra package checks from an unreached workspace test group; in
particular, `trident-client` is not a root workspace member, so a package-scoped check for it
fails before running tests.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` depend on a disk fixture that
  was absent on the observed baseline. `test_validate_host_config_pass` and
  `test_validate_host_config_encryption_invalid_fail` failed because the fixture was unavailable.
  Compare the actual environment and errors on each run; do not skip the tests or claim the
  fixture-dependent assertions passed.
- Under Go 1.24.2, `scripts/cloud-agent/validate.sh go` reached `go test -mod=readonly ./...`
  but vet rejected the `%w` directive in `logrus.Errorf` at
  `tools/storm/servicing/tests/update.go:221`. This was present on the observed baseline; recheck
  at the current base before classifying it as pre-existing.
- `tools/tailor/` and `tools/storm/e2e/scenario/uefi_fallback.go` are absent in the observed
  tree. The validation script reports Tailor as not applicable when its directory is absent.
  Do not prescribe commands for the absent workspace or assume the UEFI fallback test exists;
  verify the paths before relying on old references.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
