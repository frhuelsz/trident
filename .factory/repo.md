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
The Rust group runs `make check`, `make validate-api-schema`, then `make test`, stopping on the
first failure; run unreached commands separately and report their results. `make test` runs
`cargo test --all --no-fail-fast`; this revision has no `trident-client` workspace package.

The script still requires `tools/tailor` for its `tailor` group, but that directory is absent
at `dd74310`. Check the current tree: if it remains absent, report the group and full validation
as incomplete and escalate the configuration mismatch. Running other groups separately is not
a substitute for passing `all`; do not silently skip or redefine the check.

For source validation, ensure `protoc` is installed (Ubuntu's `protobuf-compiler` worked).
The Go group also needs the generators pinned in `scripts/cloud-agent/setup.sh` on `PATH`:

```sh
go install google.golang.org/protobuf/cmd/protoc-gen-go@v1.36.11
go install google.golang.org/grpc/cmd/protoc-gen-go-grpc@v1.6.2
```

With the default Go install location, add `$(go env GOPATH)/bin` to `PATH`; if `GOBIN` is set,
use that directory instead. Check the setup script for updated pins. At `dd74310` its
`make install-protoc` step has no corresponding Makefile target, so the complete setup script
cannot be assumed to succeed. If Cargo cannot access the configured registry, the Makefile's
`make .cargo/config` creates a local override when that file is absent; inspect an existing
override before changing it.

Baseline observations to recheck, not assumed current failures:
- Storage tests in `crates/trident/src/subsystems/storage/mod.rs` use a fixture disk path
  that may not exist on a runner. Missing it caused two tests to fail at base `8f3b28e`;
  compare the actual error and environment before classifying a failure.
- At `dd74310`, `make check` reported Clippy diagnostics in `crates/osutils`, and Go validation
  reached a vet diagnostic in `tools/storm/servicing/tests/update.go` after generation. Compare
  against the current baseline and toolchain before classifying either result.
Do not skip these checks; compare baseline and change results.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
