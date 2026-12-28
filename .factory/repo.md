# Repository settings for the software factory

Build, test and validation commands and repository rules for factory agents working on Trident.
Maintained by `factory-analyst`.

## Conventions

- `.github/copilot-instructions.md` is the authoritative guide to this repository's conventions:
  Rust nits (imports, visibility, error handling, logging, tests, serde types, Cargo hygiene),
  the crate map, "where does this code go", layering rules, code reuse, review etiquette and pull
  request descriptions. Read the sections relevant to your role before acting.
- `AGENTS.md` files, where present in a directory, add local rules for that directory.

## Build, test and validate

| Purpose | Command |
|---|---|
| Targeted Rust tests (task loop) | `cargo test -p <crate> <module or test name>` |
| Rust formatting, compilation, Clippy and rustdoc | `make check` |
| Full source validation (integration test) | `scripts/cloud-agent/validate.sh all` |
| Validation groups | `scripts/cloud-agent/validate.sh format`, `rust`, `go` or `tailor` |

`validate.sh` runs source-only validation that does not need virtual machine images. Tests that
need images, hardware or the end-to-end environments cannot run in the factory; record the
acceptance criteria that depend on them as `unverified (environment)` with what a human must run.

- **Rust:** Select the main-workspace pin from `scripts/cloud-agent/setup.sh` (currently 1.93.1)
  with a command-scoped `RUSTUP_TOOLCHAIN` and the rustup shims on `PATH`. `validate.sh` selects
  1.98.1 separately for Tailor. Clippy can flag existing `osutils` lints even when targeting a
  dependent crate; compare failures on the base revision under the same toolchain.
- **Formatting:** Check `python3 -m black --version` against the setup pin (24.1.0) before
  reformatting unchanged files. The format group also needs `gofmt`.
- **Build time:** Warm the Cargo target cache with the selected toolchain or allow time for
  workspace test compilation (`make test`). A cache from another toolchain may not cover this
  build. If the full run times out, report the interrupted step and which groups were not reached.
- **Go:** The `go` group generates code before running tests. Use the Go setup in
  `.github/workflows/copilot-setup-steps.yml` and the `protoc` and Go plugins specified in
  `scripts/cloud-agent/setup.sh`. `TestNebraskaProxy` (`tools/storm/aclagent/proxies/nebraska_test.go`)
  needs an authorized, isolated Docker daemon to start PostgreSQL. If
  `TestUefiFallbackScriptMatchesLegacy` (`tools/storm/e2e/scenario/uefi_fallback_test.go`)
  reports fixture drift, compare with the base revision before attributing it to the change.

## Rules

- Follow the "Pull request descriptions" section of `.github/copilot-instructions.md` for the
  final pull request.
- Documentation under `docs/` is part of the contract; when behaviour changes, update the
  documentation in the same change.
- Do not modify generated API schema or documentation files by hand; regenerate them with
  `make build-api-schema` and check them with `make validate-api-schema`.
