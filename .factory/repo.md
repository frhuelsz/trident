# Repository settings for the software factory

Build, test and validation commands and repository rules for factory agents working on Trident.
Maintained by `factory-analyst`.

## Conventions

- `.github/copilot-instructions.md` provides pull request review guidance.
- `CONTRIBUTING.md` points to the contribution guide; use `.github/pull_request_template.md` for
  pull request descriptions.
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

`scripts/cloud-agent/setup.sh --profile default` calls `make install-protoc`, but the Makefile
at base `12232c3` has no such target, so setup stops there. For manual preparation, see
`.pipelines/templates/stages/common_tasks/update-protoc.yml` for the CI compiler version and
installation procedure, and `scripts/cloud-agent/setup.sh` for the remaining pinned tools and
setup steps. Confirm the script and Makefile on the current revision before relying on this note.

`validate.sh` runs source-only validation that does not need virtual machine images. Tests that
need images, hardware or the end-to-end environments cannot run in the factory; record the
acceptance criteria that depend on them as `unverified (environment)` with what a human must run.
On a standard hosted runner with a cold build cache, `validate.sh all` takes about 11 minutes;
give it a timeout of at least 25 minutes and the integration run at least twice the baseline.
The `all` group runs format, Rust, Go, then Tailor and stops on the first failure (`set -e`).
If it fails, run each validation group it did not reach separately so all groups are covered.
At base `12232c3`, `make test` consists of `cargo test --all --no-fail-fast`; there is no
subsequent client command, and `trident-client` is not a workspace package. Check the current
Makefile for any later commands that need separate execution.

At that base, `validate.sh tailor` could not run because `tools/tailor/` was absent. This is a
missing required validation group, not a passing or skipped check: seek restoration or
clarification of validation before declaring the change ready. Recheck the current tree and
script; do not silently omit the group.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `8f3b28e`;
  compare the actual error and environment before classifying a failure.
- At base `12232c3`, `scripts/cloud-agent/validate.sh go` failed Go test vet on the `%w`
  directive in `tools/storm/servicing/tests/update.go`; it reproduced with Go 1.24.2 and
  1.25.14. Recheck the actual diagnostic on the current baseline.
- At base `8f3b28e`, `TestUefiFallbackScriptMatchesLegacy` failed because the embedded script
  in `tools/storm/e2e/scenario/uefi_fallback.go` differed from
  `tests/e2e_tests/helpers/uefi_fallback_validation_script.txt`. This was a source/test
  failure, not an environment limitation; recheck it on each baseline.
Do not skip these tests; compare baseline and change results.

## Rules

- Follow `.github/pull_request_template.md` for the final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
