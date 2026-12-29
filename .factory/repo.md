# Repository settings for the software factory

Build, test and validation commands and repository rules for factory agents working on Trident.
Maintained by `factory-analyst`.

## Conventions

- `.github/copilot-instructions.md` contains pull request review guidance. See `CONTRIBUTING.md`
  for contributor guidance.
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
In this checkout, `make test` runs one workspace test command; there is no separate
`trident-client` workspace package in `Cargo.toml`.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. A missing fixture caused two tests to fail;
  compare the actual error and environment before classifying a failure.
- Go validation reported a vet error for a formatting directive in
  `tools/storm/servicing/tests/update.go`; compare baseline and change results.
Do not skip these tests; compare baseline and change results.

`validate.sh` includes Tailor, but `tools/tailor/` is absent in this checkout, so that group
fails. Still attempt and report it, including baseline comparison; recheck whether the workspace
exists in future checkouts.

`scripts/cloud-agent/setup.sh` calls `make install-protoc`, which is not a target in the current
`Makefile`, so setup stops there and does not complete its later steps. On Ubuntu, installing
`protobuf-compiler` and `libprotobuf-dev` provided the compiler and headers for validation;
the Go generators specified in the setup script were also needed. Complete the remaining setup
steps as applicable and report setup failures rather than treating the script as successful.

## Rules

- Follow `.github/pull_request_template.md` for the final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
