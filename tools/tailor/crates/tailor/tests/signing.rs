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

fn dry_run_cell<'a>(output: &'a str, slug: &str) -> &'a str {
    let start = output
        .find(&format!("# {slug}"))
        .unwrap_or_else(|| panic!("missing dry-run section for {slug}:\n{output}"));
    let section = &output[start..];
    let next_cell = section.match_indices("\n# ").find_map(|(index, _)| {
        let line = section[index + 1..].lines().next().unwrap_or_default();
        (!line.starts_with("# pass ")).then_some(index)
    });
    &section[..next_cell.unwrap_or(section.len())]
}

fn workspace_with_signed_prerequisite() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let mut init = Command::cargo_bin("tailor").unwrap();
    init.current_dir(tmp.path())
        .args(["init", "gadget", "advanced"])
        .assert()
        .success();

    let fixture = signing_dir();
    fs::copy(fixture.join("tailor.yaml"), tmp.path().join("tailor.yaml")).unwrap();
    let signed = tmp.path().join("ok-default");
    fs::create_dir_all(&signed).unwrap();
    fs::copy(
        fixture.join("ok-default/image.yaml"),
        signed.join("image.yaml"),
    )
    .unwrap();
    let consumer = tmp.path().join("consumer");
    fs::create_dir_all(&consumer).unwrap();
    fs::write(
        consumer.join("image.yaml"),
        "name: consumer\ndependsOn: [ok-default]\nmatrix:\n  edition: [lite, pro]\nbase:\n  path: ./base.img\noutputs: [{format: cosi}]\nconfig:\n  os: {hostname: consumer}\n",
    )
    .unwrap();
    tmp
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
fn dry_run_includes_signing_for_a_signed_depends_on_prerequisite() {
    let ws = workspace_with_signed_prerequisite();
    let output = Command::cargo_bin("tailor")
        .unwrap()
        .current_dir(ws.path())
        .args(["build", "--dry-run", "consumer", "-s", "edition=lite"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8_lossy(&output);

    assert!(output.contains("2 cell(s) (dry-run)"), "{output}");
    let signed = dry_run_cell(&output, "ok-default_amd64_cosi");
    let unsigned = dry_run_cell(&output, "consumer_lite_amd64_cosi");
    assert!(
        output.contains("signing profile `test-ca` ready"),
        "{output}"
    );
    assert!(
        signed.contains("signed 3-pass")
            && signed.contains("--output-image-format raw")
            && signed.contains("pass 2/3: host-side sign")
            && signed.contains("pass 3/3: inject-files"),
        "signed prerequisite should render all signed passes:\n{signed}"
    );
    assert!(
        !unsigned.contains("signed 3-pass")
            && !unsigned.contains("--output-image-format raw")
            && !unsigned.contains("pass 2/3: host-side sign")
            && !unsigned.contains("pass 3/3: inject-files"),
        "unsigned consumer must retain its ordinary build path:\n{unsigned}"
    );
}
