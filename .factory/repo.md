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
The Rust group runs `make check`, `make validate-api-schema`, then `make test`, stopping at the
first failing command. On this revision `make test` runs `cargo test --all --no-fail-fast`;
there is no separate `trident-client` workspace crate.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `8f3b28e`;
  compare the actual error and environment before classifying a failure.
- On base `bbc085a`, Go 1.25.14 failed vet at `tools/storm/servicing/tests/update.go` because
  `logrus.Errorf` used `%w`. Compare with the baseline; do not disable vet to make it pass.

### Setup and validation preflight

- On base `bbc085a`, `scripts/cloud-agent/setup.sh --profile default` stopped at
  `make install-protoc`, which has no target in `Makefile`. The later setup steps did not run.
  In a prepared Ubuntu environment, `sudo apt-get install -y --no-install-recommends
  protobuf-compiler libprotobuf-dev` supplied `protoc` and its well-known includes. Install the
  Go generators at the versions specified in `scripts/cloud-agent/setup.sh` and ensure their
  binaries are on `PATH`. This was a partial manual substitute, not a completed setup.
- If the configured Cargo source is inaccessible, `make -B OVERRIDE_RUST_FEED=true .cargo/config`
  generates the ignored local config using crates.io, as in the setup script. Check access and
  toolchain prerequisites rather than treating a registry error as a test failure.
- `scripts/cloud-agent/validate.sh` requires `tools/tailor` for the Tailor group, but that
  directory is absent at base `bbc085a` (`git ls-tree HEAD tools/tailor`). Attempt the group
  separately if `all` stops earlier; report the missing sources as a blocker, not a pass or an
  excuse to skip the check. Recheck the checkout before applying Tailor-specific commands.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
