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

`validate.sh` runs source-only validation that does not need virtual machine images. Probe the
environment for image, hardware and end-to-end test capabilities; if required tests cannot run,
record the gap and any affected acceptance criteria as `unverified (environment)`.
On a standard hosted runner with a cold build cache, `validate.sh all` takes about 11 minutes;
give it a timeout of at least 25 minutes and the integration run at least twice the baseline.
The `all` group runs format, Rust, Go, then Tailor and stops on the first failure (`set -e`).
If it fails, run each validation group it did not reach separately so all groups are covered.
Within Rust, `make test` also stops at the first failing command. If the workspace tests fail,
run the unreached client check separately:
`cargo test --locked -p trident-client --all-features --no-fail-fast`.

Baseline observations to recheck, not assumed current failures:
- Black 24.1.0 reported `.github/skills/factory-tests/select.py` as unformatted, stopping
  `all` and `format` before Go formatting. If Black stops the format group, run the unreached
  Go formatting check below as well, but retain the format failure.
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail on a hosted runner;
  compare the actual error and environment before classifying a failure.
- On an earlier base, `TestUefiFallbackScriptMatchesLegacy` failed because the embedded script
  in `tools/storm/e2e/scenario/uefi_fallback.go` differed from
  `tests/e2e_tests/helpers/uefi_fallback_validation_script.txt`. This was a source/test
  failure, not an environment limitation; recheck it on each baseline.
Do not skip these tests; compare baseline and change results.

```bash
mapfile -d '' go_files < <(find tools -type f -name '*.go' -print0)
unformatted="$(gofmt -l -s "${go_files[@]}")"
if [[ -n "$unformatted" ]]; then printf 'Go files require formatting:\n%s\n' "$unformatted"; exit 1; fi
```

### Test catalog caveat

Run `python3 .github/skills/factory-tests/select.py check` before relying on catalog details.
Selection can succeed even when the check reports stale paths. In particular, the `storm-e2e-base`
and `storm-e2e-usr-verity` scripts refer to `tests/images/tailor/tailor.yaml`, which is not
tracked here. Check suite commands and their inputs against the current tree, not just the
capability probe. For E2E image preparation and scenario commands, consult
`docs/Development/Testing/E2E-Tests.md` and the relevant pipeline. Keep selected must suites
required; report stale commands and unavailable execution separately until verified evidence
is available.

Tailor (`tools/tailor/`) is a separate Cargo workspace with its own pinned toolchain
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
