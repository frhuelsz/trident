# Repository settings for the software factory

Build, test and validation commands and repository rules for factory agents working on Trident.
Maintained by `factory-analyst`.

## Conventions

- `.github/copilot-instructions.md` contains PR review guidance. Follow `CONTRIBUTING.md` and
  the patterns in the relevant source files for repository conventions.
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
need images, hardware or end-to-end environments may be unavailable; record the
acceptance criteria that depend on them as `unverified (environment)` with what a human must run.
On a standard hosted runner with a cold build cache, `validate.sh all` takes about 11 minutes;
give it a timeout of at least 25 minutes and the integration run at least twice the baseline.
The `all` group runs format, Rust, Go, then Tailor and stops on the first failure (`set -e`).
If it fails, run each validation group it did not reach separately so all groups are covered.
Within Rust, `make test` also stops at the first failing command. If the workspace tests fail,
inspect `Makefile` for any unreached checks. In this tree `make test` runs only
`cargo test --all --no-fail-fast`; there is no separate `trident-client` workspace crate.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail on a hosted runner;
  compare the actual error and environment before classifying a failure.
- Go vet has reported an unsupported wrapping directive in
  `tools/storm/servicing/tests/update.go`; compare baseline and change output rather than
  assuming the failure persists or skipping the Go group.
- `TestUefiFallbackScriptMatchesLegacy` was reported failing on another revision but is absent
  here. If present on a later revision, classify its baseline result from actual output.
Do not skip these tests; compare baseline and change results.

`tools/tailor/` is absent in this tree; `validate.sh tailor` reports it not applicable.
Do not treat that message as a Tailor test pass. If a later revision adds Tailor, inspect that
revision's toolchain and run its separate workspace formatting, lint and test checks.

The test-impact catalog describes a different source layout: `python3
.github/skills/factory-tests/select.py check` reports numerous unmatched paths, including Tailor
and client paths. Treat selections as a starting point, not proof of complete coverage; inspect
the current tree and selected suite commands. The base and usr-verity Storm suite scripts refer to
absent Tailor paths. For image preparation see `tests/images/builder/README.md` and
`tests/images/testimages.py`; for execution see
`.pipelines/templates/stages/testing_e2e/test_execution_template.yml`. Do not mark the VM suites
passed without running the corresponding scenarios on a prepared host or in the pipeline.

## Rules

- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
