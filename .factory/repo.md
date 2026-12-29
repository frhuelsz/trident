# Repository settings for the software factory

Build, test and validation commands and repository rules for factory agents working on Trident.
Maintained by `factory-analyst`.

## Conventions

- `.github/copilot-instructions.md` contains pull request review guidance.
- `.github/pull_request_template.md` gives the pull request structure.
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
| Targeted `trident_api` tests | `cargo test -p trident_api --all-features <module or test name>` |
| Rust lint | `make check` |
| Full source validation (integration test) | `scripts/cloud-agent/validate.sh all` |
| Validation groups | `scripts/cloud-agent/validate.sh format`, `rust`, `go` or `tailor` |
| Targeted Tailor tests, when workspace exists | `cd tools/tailor && cargo +1.98.1 test --locked -p <crate> [--test <target>] [<name>]` |
| Tailor lint, when workspace exists | `cd tools/tailor && cargo +1.98.1 fmt --all --check && cargo +1.98.1 clippy --workspace --all-targets --locked -- -D warnings` |

`validate.sh` runs source-only validation that does not need virtual machine images. Tests that
need images, hardware or the end-to-end environments cannot run in the factory; record the
acceptance criteria that depend on them as `unverified (environment)` with what a human must run.
On a standard hosted runner with a cold build cache, `validate.sh all` has taken about 11 minutes;
give it a timeout of at least 25 minutes and the integration run at least twice the baseline.
The `all` group runs format, Rust, Go, then Tailor and stops on the first failure (`set -e`).
If it fails, attempt each unreached validation group separately and report its result.
At base `04ce4b5`, `make test` ran only `cargo test --all --no-fail-fast`. On revisions where
`make test` also runs a client check after the workspace tests, run that check separately if
the workspace tests fail: `cargo test --locked -p trident-client --all-features --no-fail-fast`.

Baseline observations to recheck, not assumed current failures:
- At base `04ce4b5`, `scripts/cloud-agent/setup.sh` called the undefined `make install-protoc`
  target. Provision and verify the required protobuf compiler and Go plugins before validation;
  report setup failures rather than treating setup as successful.
- At the same base, `validate.sh all` stopped in Go at the missing
  `tools/pkg/tridentgrpc/grpc.go`; `validate.sh tailor` failed because `tools/tailor/` was
  absent. Check the current tree and report these as failures or unavailable checks, not passes.
  When Go generation stops the run, run the unreached tests separately with
  `cd tools && go test -mod=readonly ./...`. If ignored Harpoon protobuf outputs are missing,
  first run `cd tools && go generate ./pkg/harpoon` (requires `protoc` and its Go plugins).
  After generation, the Go test still failed at base `04ce4b5`: vet rejected `%w` in
  `tools/storm/servicing/tests/update.go`.
- A standalone `cargo test -p trident_api` failed to compile tests at that base because optional
  test dependencies were not enabled. The all-features command above passed; report the exact
  feature set tested, and do not treat it as evidence that default-feature tests pass.
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `8f3b28e`;
  compare the actual error and environment before classifying a failure.
- At base `8f3b28e`, `TestUefiFallbackScriptMatchesLegacy` failed because the embedded script
  in `tools/storm/e2e/scenario/uefi_fallback.go` differed from
  `tests/e2e_tests/helpers/uefi_fallback_validation_script.txt`. This was a source/test
  failure, not an environment limitation. The test was absent at base `04ce4b5`; recheck it
  on each baseline where it exists.
Do not skip tests that exist on the revision; compare baseline and change results.

When present, Tailor (`tools/tailor/`) is a separate Cargo workspace with its own pinned toolchain
(`tools/tailor/rust-toolchain.toml`); root-workspace Cargo commands and `make check` do not cover
it. A coder or reviewer changing Tailor runs the Tailor lint row above, not only its tests:
`validate.sh tailor` fails on any fmt or clippy finding. Its CLI integration tests live in
`tools/tailor/crates/tailor/tests/` and its dry-runs need no container daemon. The workspace
reports four ignored live-network tests; a pass does not mean they ran. When probing mutations in
a copy of the workspace, also give the copy its own `CARGO_TARGET_DIR`: a shared target kept
mutated artifacts after the copy was removed.

## Rules

- Follow `.github/pull_request_template.md` for the final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
