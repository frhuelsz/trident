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
| Targeted Tailor tests, if present (task loop) | `cd tools/tailor && cargo +1.98.1 test --locked -p <crate> [--test <target>] [<name>]` |
| Tailor lint, if present (task loop) | `cd tools/tailor && cargo +1.98.1 fmt --all --check && cargo +1.98.1 clippy --workspace --all-targets --locked -- -D warnings` |

`validate.sh` runs source-only validation without virtual machine images, though individual tests
may still depend on runner fixtures. Tests that need images, hardware or end-to-end environments
cannot run in the factory; record the
acceptance criteria that depend on them as `unverified (environment)` with what a human must run.
On a standard hosted runner with a cold build cache, `validate.sh all` takes about 11 minutes;
give it a timeout of at least 25 minutes and the integration run at least twice the baseline.
The `all` group runs format, Rust, Go, then Tailor and stops on the first failure (`set -e`).
If it fails, run each validation group it did not reach separately so all groups are covered.
The current `make test` runs one workspace test command with `--no-fail-fast`; consult the
Makefile on the revision under test for any additional commands that need separate coverage.
The base at `63d671d` has no `trident-client` workspace member; do not assume a separate client
check is applicable without checking `Cargo.toml` and the Makefile.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `63d671d`;
  compare the actual error and environment before classifying a failure.
- At base `63d671d`, Go validation failed in `tools/storm/servicing/tests/update.go` because
  `logrus.Errorf` used an error-wrapping format directive. Compare the actual failure with
  the baseline rather than assuming it persists.
Do not skip these tests; compare baseline and change results.

Tailor is absent at base `63d671d`; `validate.sh tailor` reports it as not applicable when
`tools/tailor/` is missing. Where present, Tailor is a separate Cargo workspace with its own
pinned toolchain (`tools/tailor/rust-toolchain.toml`); root-workspace Cargo commands and
`make check` do not cover it. A coder or reviewer changing Tailor runs the Tailor lint row above,
not only its tests:
`validate.sh tailor` fails on any fmt or clippy finding. Its CLI integration tests live in
`tools/tailor/crates/tailor/tests/` and its dry-runs need no container daemon. The workspace
reports four ignored live-network tests; a pass does not mean they ran. When probing mutations in
a copy of the workspace, also give the copy its own `CARGO_TARGET_DIR`: a shared target kept
mutated artifacts after the copy was removed.

For `osmodifier` entry-point validation, `crates/osmodifier/src/lib.rs` has focused tests using
temporary-root sentinels. Include an operation that would actually run before a misplaced guard:
an empty users list did not expose a guard moved after user processing. A failing read target can
likewise distinguish boot validation from an earlier GRUB read. Combine such behavioral checks with
source-order inspection; the sentinels do not instrument every possible filesystem access.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
