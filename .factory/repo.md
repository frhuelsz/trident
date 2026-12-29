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
| Targeted Tailor tests (if `tools/tailor/` exists) | `cd tools/tailor && cargo +1.98.1 test --locked -p <crate> [--test <target>] [<name>]` |
| Tailor lint (if `tools/tailor/` exists) | `cd tools/tailor && cargo +1.98.1 fmt --all --check && cargo +1.98.1 clippy --workspace --all-targets --locked -- -D warnings` |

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
  that may not exist on a runner. Missing it caused two tests to fail on a hosted runner;
  compare the actual error and environment before classifying a failure.
- On an earlier base, `TestUefiFallbackScriptMatchesLegacy` failed because the embedded script
  in `tools/storm/e2e/scenario/uefi_fallback.go` differed from
  `tests/e2e_tests/helpers/uefi_fallback_validation_script.txt`. This was a source/test
  failure, not an environment limitation; recheck it on each baseline.
Do not skip these tests; compare baseline and change results.

Tailor, when present at `tools/tailor/`, is a separate Cargo workspace with its own pinned
toolchain; root-workspace Cargo commands and `make check` do not cover it. Before using the Tailor
test or lint commands above, check that the workspace exists. `validate.sh tailor` reports
"not applicable" when it does not. Coders and reviewers changing Tailor must run the Tailor lint
row above as well as its tests; `validate.sh tailor` checks formatting and clippy. When present,
its CLI integration tests are under `tools/tailor/crates/tailor/tests/`; its dry-runs need no
container daemon, and live-network tests may be ignored. When probing mutations in a copy, give it
a separate `CARGO_TARGET_DIR`.

The test-impact catalog currently has unresolved path references in this checkout:
`python3 .github/skills/factory-tests/select.py check` fails when catalog entries name source paths
that are absent. In particular, `tools/tailor/` and `tests/images/tailor/` are absent here, though
multiple catalog recipes invoke Tailor or refer to those paths. A successful `select` result does
not validate those recipes. Before running a selected recipe, verify its source paths, manifest
and tools exist; report unavailable recipes as a catalog/checkout gap, not as a test pass or a
missing host capability. Recheck the catalog after its sources are restored or its entries are
updated.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
