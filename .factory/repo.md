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
At this revision `make test` runs `cargo test --all --no-fail-fast`; there is no separate
`trident-client` workspace package. Check `Makefile` and `Cargo.toml` again if the workspace changes.

If timing individual commands in `validate.sh`, keep timing output on stderr: its format group
captures `gofmt` stdout and treats any output as a list of unformatted files.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `8f3b28e`;
  compare the actual error and environment before classifying a failure.
- At base `dadccca`, `scripts/cloud-agent/validate.sh go` failed Go vet on the `%w` format
  directive in `tools/storm/servicing/tests/update.go`'s `logrus.Errorf` call. Recheck the
  baseline and compare the actual error; do not treat a changed failure as pre-existing.
Do not skip these tests; compare baseline and change results.

`tools/tailor/` is absent at base `dadccca`; `validate.sh tailor` reports not applicable in that
case, not a test pass. If it is present in a later revision, it is a separate workspace: use
`validate.sh tailor` for its format, lint and test checks.

For UKI addon changes, inline tests are in `crates/trident/src/engine/boot/uki.rs`; the ESP
call site is in `crates/trident/src/subsystems/esp.rs`. The focused command
`cargo test --locked -p trident enforce_firstboot_addon_policy` exercises the policy tests.
When testing template behavior across activation, connect the image ESP fixture to
`activate_verity_addon_for_target_volume` rather than creating an unrelated template fixture.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
