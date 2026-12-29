# Repository settings for the software factory

Build, test and validation commands and repository rules for factory agents working on Trident.
Maintained by `factory-analyst`.

## Conventions

- Read `CONTRIBUTING.md` and the relevant guides in `docs/Development/Contributing/`, including
  `Formatting.md` and `Pull-Requests.md`. `.github/copilot-instructions.md` contains PR review
  instructions, not a crate map or general architecture guide; use existing modules and callers
  to determine placement.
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
`make test` runs `cargo test --all --no-fail-fast`; report failures and compare them with the
baseline.

On Ubuntu, `scripts/cloud-agent/setup.sh --profile default` currently stops at
`make install-protoc`: the Makefile has no such target. Baseline Rust validation passed after
installing `protobuf-compiler` and `libprotobuf-dev` using
`sudo apt-get install -y protobuf-compiler libprotobuf-dev` and manually completing the remaining
setup steps and pins in the script.
The development package supplies the protobuf includes needed by Rust builds. Recheck the script
and Makefile first; do not assume setup completed after this error.

The setup and `make test` generate `.cargo/config` from `.cargo/config.toml`. If both exist,
Cargo warns and uses `.cargo/config`; inspect the active configuration when diagnosing a build
and do not blindly delete it, since the Makefile recreates it.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `8f3b28e`;
  compare the actual error and environment before classifying a failure.
- At base `6d1d558`, Go tests failed vet at `tools/storm/servicing/tests/update.go` because
  `logrus.Errorf` used `%w`. Recheck the diagnostic on each baseline and compare it with
  integration; do not suppress vet.
- At the same base, `validate.sh tailor` failed because `tools/tailor/` was absent. The `all`
  group still invokes Tailor, so attempt that group separately when an earlier group stops the
  run and report its actual result. Recheck the tree and script on each baseline.

## Rules

- Follow `docs/Development/Contributing/Pull-Requests.md` for pull requests.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
