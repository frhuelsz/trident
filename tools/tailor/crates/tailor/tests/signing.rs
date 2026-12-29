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

fn tailor_in(dir: &std::path::Path) -> Command {
    let mut cmd = Command::cargo_bin("tailor").unwrap();
    cmd.current_dir(dir);
    cmd
}

fn signing_workspace() -> TempDir {
    let tmp = TempDir::new().unwrap();
    tailor_in(tmp.path())
        .args(["init", "gadget", "advanced"])
        .assert()
        .success();
    fs::copy(
        signing_dir().join("tailor.yaml"),
        tmp.path().join("tailor.yaml"),
    )
    .unwrap();
    tmp
}

fn add_image(ws: &TempDir, name: &str, yaml: &str) {
    let image = ws.path().join(name);
    fs::create_dir_all(&image).unwrap();
    fs::write(image.join("image.yaml"), yaml).unwrap();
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

#[test]
fn signed_explicit_prerequisite_is_preflighted_and_renders_signed_passes() {
    let ws = signing_workspace();
    add_image(
        &ws,
        "signed-prerequisite",
        "name: signed-prerequisite\nsigning: true\nmatrix: { channel: [stable] }\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );
    add_image(
        &ws,
        "consumer",
        "name: consumer\ndependsOn: [prepare]\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );
    add_image(
        &ws,
        "prepare",
        "name: prepare\ndependsOn: [signed-prerequisite]\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );

    tailor_in(ws.path())
        .args(["build", "--dry-run", "consumer"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("signing profile `test-ca` ready")
                .and(predicate::str::contains("signed-prerequisite"))
                .and(predicate::str::contains("--output-image-format raw"))
                .and(predicate::str::contains("inject-files")),
        );
}

#[test]
fn signed_closure_target_with_no_scheduled_cells_is_not_preflighted() {
    let ws = signing_workspace();
    add_image(
        &ws,
        "signed-prerequisite",
        "name: signed-prerequisite\nsigning: true\nmatrix: { channel: [stable] }\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );
    let skipped = ws.path().join("signed-prerequisite/by-channel/stable.yaml");
    fs::create_dir_all(skipped.parent().unwrap()).unwrap();
    fs::write(skipped, "skip: true\n").unwrap();
    add_image(
        &ws,
        "consumer",
        "name: consumer\ndependsOn: [signed-prerequisite]\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );

    tailor_in(ws.path())
        .args(["build", "--dry-run", "consumer"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("1 cell(s) (dry-run)")
                .and(predicate::str::contains("consumer_"))
                .and(predicate::str::contains("signing profile").not()),
        );
}

#[test]
fn explicitly_requested_signed_target_keeps_signing_when_all_cells_are_skipped() {
    let ws = signing_workspace();
    add_image(
        &ws,
        "signed-image",
        "name: signed-image\nsigning: true\nmatrix: { channel: [stable] }\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );
    let skipped = ws.path().join("signed-image/by-channel/stable.yaml");
    fs::create_dir_all(skipped.parent().unwrap()).unwrap();
    fs::write(skipped, "skip: true\n").unwrap();

    tailor_in(ws.path())
        .args(["build", "--dry-run", "signed-image"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("signing profile `test-ca` ready")
                .and(predicate::str::contains("signed-image"))
                .and(predicate::str::contains("0 cell(s) (dry-run)")),
        );
}
