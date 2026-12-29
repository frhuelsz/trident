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
```

## Build, test and validate

| Purpose | Command |
|---|---|
| Targeted Rust tests (task loop) | `cargo test -p <crate> <module or test name>` |
| Rust lint | `make check` |
| Full source validation (integration test) | `scripts/cloud-agent/validate.sh all` |
| Validation groups | `scripts/cloud-agent/validate.sh format`, `rust`, `go` or `tailor` |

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

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `8f3b28e`;
  compare the actual error and environment before classifying a failure.
- At the same base, `TestUefiFallbackScriptMatchesLegacy` failed because the embedded script
  in `tools/storm/e2e/scenario/uefi_fallback.go` differed from
  `tests/e2e_tests/helpers/uefi_fallback_validation_script.txt`. This was a source/test
  failure, not an environment limitation; recheck it on each baseline.
Do not skip these tests; compare baseline and change results.

### Tailor artifact naming

Tailor is a separate Cargo workspace (`tools/tailor/Cargo.toml`), excluded from the root workspace.
For focused tests from the repository root, for example:

```
cargo test --manifest-path tools/tailor/Cargo.toml -p tailor-core artifact_name
cargo test --manifest-path tools/tailor/Cargo.toml -p tailor-exec baremetal_
cargo test --manifest-path tools/tailor/Cargo.toml -p tailor convert_final_output
cargo test --manifest-path tools/tailor/Cargo.toml -p tailor --test convert
```

For complete Tailor validation, use the `tailor` group above; it isolates the workspace and selects
the toolchain specified by the validation script.

Recipe staging and published names use `artifact_name` and `published_artifact_name` in
`tools/tailor/crates/tailor-core/src/orchestrator.rs`; the Image Customizer format token is
separate. Recipe argument and executor tests live in `tools/tailor/crates/tailor-exec/src/`.
Standalone conversion selects its final path in `convert_final_output` in
`tools/tailor/crates/tailor/src/run.rs`. Its CLI dry-run renders the staging path and returns before
the final rename, so it cannot by itself prove final-output precedence. Use the path-selection unit
tests as well as `tools/tailor/crates/tailor/tests/convert.rs`; cover extensionless and multi-dot
inputs and explicit outputs when changing this logic.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
