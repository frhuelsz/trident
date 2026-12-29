//! End-to-end CLI integration tests for the signing foundation (`meta/docs/2026-06-29-signing.md`).
//!
//! These drive the real `tailor` binary against the synthetic `tests/fixtures/signing/` workspace.
//! They cover the `signing:` config surface, profile resolution, the fail-fast preflight, and the
//! signed dry-run rendering the three-pass. No Docker or network is involved: every signing path
//! resolves before the engine, and the dry-run renders the passes without running them.
//!
//! The `keys/db.{key,crt}` fixtures are PEM-armored stubs (header only), not real key material —
//! enough for the preflight's PEM-shape check.

use std::{fs, path::PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

fn signing_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/signing")
}

fn tailor() -> Command {
    let mut cmd = Command::cargo_bin("tailor").unwrap();
    cmd.current_dir(signing_dir());
    cmd
}

#[test]
fn validate_reports_a_ready_signing_profile_non_fatally() {
    tailor()
        .args(["validate", "ok-default"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("ok-default")
                .and(predicate::str::contains("signing profile `test-ca` ready")),
        );
}

#[test]
fn validate_reports_a_missing_prerequisite_without_failing() {
    // `missing-key` uses the `broken` keypair profile whose key path does not exist.
    tailor()
        .args(["validate", "missing-key"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("not ready")
                .and(predicate::str::contains("broken"))
                .and(predicate::str::contains("cannot read `key`")),
        );
}

#[test]
fn build_fails_fast_when_a_signing_key_is_missing() {
    // Fail-fast preflight (§5.1): aborts before any IC run, naming the unmet prerequisite.
    tailor()
        .args(["build", "missing-key"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("signing preflight failed")
                .and(predicate::str::contains("cannot read `key`"))
                .and(predicate::str::contains("missing-key")),
        );
}

#[test]
fn dry_run_byo_renders_the_signed_pass_after_preflight() {
    // `ok-byo` references the committed PEM stubs, so the keypair preflight passes; a dry-run then
    // renders the signed pass daemon-free (no real signing happens, so the stub keys are fine).
    tailor()
        .args(["build", "--dry-run", "ok-byo"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("signing profile `byo` ready")
                .and(predicate::str::contains("inject-files")),
        );
}

#[test]
fn dry_run_of_a_signed_image_is_daemon_free_and_renders_the_three_pass() {
    // Signing is implemented: a signed dry-run renders the real three-pass (customize → raw
    // intermediate, sign, inject-files) without contacting any engine.
    tailor()
        .args(["build", "--dry-run", "ok-default"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("(dry-run)")
                .and(predicate::str::contains("signing profile `test-ca` ready"))
                .and(predicate::str::contains("--output-image-format raw"))
                .and(predicate::str::contains("inject-files"))
                .and(predicate::str::contains("ca_cert.pem")),
        );
}

fn signed_depends_on_workspace(foundation_skip: bool) -> TempDir {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("tailor.yaml"),
        "schemaVersion: 1\ntoolchains:\n  default: ic\n  entries:\n    - name: ic\n      container: registry.example/imagecustomizer\n      tag: \"1.0.0\"\npreviewFeatures:\n  - signing\nsigning:\n  default: test-ca\n  profiles:\n    test-ca:\n      backend: local-test-ca\n      publishCaCert: ./artifacts/ca_cert.pem\n",
    )
    .unwrap();
    fs::create_dir_all(tmp.path().join("artifacts")).unwrap();
    fs::write(tmp.path().join("artifacts/ca_cert.pem"), "PEM").unwrap();
    for name in ["foundation", "consumer"] {
        let dir = tmp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let body = if name == "foundation" {
            format!(
                "name: foundation\n{}signing: true\nbase:\n  azureLinux:\n    version: \"3.0\"\n    variant: minimal-os\noutputs:\n  - format: cosi\nconfig:\n  os:\n    hostname: foundation\n",
                if foundation_skip { "skip: true\n" } else { "" },
            )
        } else {
            "name: consumer\ndependsOn: [foundation]\nbase:\n  azureLinux:\n    version: \"3.0\"\n    variant: minimal-os\noutputs:\n  - format: cosi\nconfig:\n  os:\n    hostname: consumer\n"
                .to_owned()
        };
        fs::write(dir.join("image.yaml"), body).unwrap();
    }
    tmp
}

#[test]
fn signed_depends_on_prerequisite_is_preflighted_and_rendered() {
    let ws = signed_depends_on_workspace(false);
    let mut cmd = tailor();
    cmd.current_dir(ws.path());
    cmd.args(["build", "--dry-run", "consumer"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("foundation_amd64_cosi")
                .and(predicate::str::contains("signing profile `test-ca` ready"))
                .and(predicate::str::contains("--output-image-format raw"))
                .and(predicate::str::contains("inject-files")),
        );
}

#[test]
fn skipped_signed_depends_on_prerequisite_is_not_preflighted_or_rendered() {
    let ws = signed_depends_on_workspace(true);
    let mut cmd = tailor();
    cmd.current_dir(ws.path());
    cmd.args(["build", "--dry-run", "consumer"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("consumer_amd64_cosi")
                .and(predicate::str::contains("foundation_amd64_cosi").not())
                .and(predicate::str::contains("signing profile").not()),
        );
}

#[test]
fn an_unknown_signing_profile_is_a_clear_error() {
    tailor()
        .args(["validate", "bad-profile"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown signing profile `nope`"));
}

#[test]
fn an_unsigned_image_is_unaffected_by_signing() {
    // No `signing:` ⇒ no signing report, and the dry-run renders as usual.
    tailor()
        .args(["build", "--dry-run", "unsigned"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("(dry-run)")
                .and(predicate::str::contains("signing profile").not()),
        );
}
