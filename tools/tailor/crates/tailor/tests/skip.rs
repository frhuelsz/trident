//! Integration tests for image-level `skip:` — excluding an image from bulk selection so the
//! pipeline never grabs it, while still allowing an explicit build. No Docker or network.

use std::{fs, path::Path};

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

fn tailor() -> Command {
    Command::cargo_bin("tailor").unwrap()
}

fn tailor_in(dir: &Path) -> Command {
    let mut cmd = tailor();
    cmd.current_dir(dir);
    cmd
}

fn dependency_image(root: &Path, name: &str, body: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("image.yaml"), body).unwrap();
    fs::write(dir.join("base.img"), []).unwrap();
}

fn scheduled_cells(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("# "))
        .collect()
}

fn workspace_with_depends_on() -> TempDir {
    let tmp = TempDir::new().unwrap();
    tailor_in(tmp.path())
        .args(["init", "gadget", "advanced"])
        .assert()
        .success();
    dependency_image(
        tmp.path(),
        "foundation",
        "name: foundation\nskip: true\nmatrix:\n  arch: [amd64, arm64]\nbase:\n  path: ./base.img\noutputs: [{format: cosi}]\nconfig:\n  os: {hostname: foundation}\n",
    );
    fs::create_dir_all(tmp.path().join("foundation/by-arch")).unwrap();
    fs::write(
        tmp.path().join("foundation/by-arch/arm64.yaml"),
        "skip: true\n",
    )
    .unwrap();
    dependency_image(
        tmp.path(),
        "prepare",
        "name: prepare\ndependsOn: [foundation]\nmatrix:\n  arch: [amd64, arm64]\nbase:\n  path: ./base.img\noutputs: [{format: cosi}]\nconfig:\n  os: {hostname: prepare}\n",
    );
    dependency_image(
        tmp.path(),
        "consumer",
        "name: consumer\ndependsOn: [prepare, foundation]\nmatrix:\n  edition: [lite, pro]\n  arch: [amd64, arm64]\nbase:\n  path: ./base.img\noutputs: [{format: cosi}]\nconfig:\n  os: {hostname: consumer}\n",
    );
    tmp
}

/// A scaffolded workspace (`gadget`, 4 cells) plus an experimental `exp` image marked `skip: true`.
fn workspace_with_skip() -> TempDir {
    let tmp = TempDir::new().unwrap();
    tailor_in(tmp.path())
        .args(["init", "gadget", "advanced"])
        .assert()
        .success();
    let exp = tmp.path().join("exp");
    fs::create_dir_all(&exp).unwrap();
    fs::write(
        exp.join("image.yaml"),
        "name: exp\nskip: true\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    )
    .unwrap();
    tmp
}

#[test]
fn bulk_selection_skips_a_skip_image() {
    let ws = workspace_with_skip();
    // No image named ⇒ bulk selection ⇒ the skip image is omitted, the normal one is present.
    tailor_in(ws.path())
        .arg("slugs")
        .assert()
        .success()
        .stdout(predicate::str::contains("gadget_").and(predicate::str::contains("exp_").not()));
}

#[test]
fn naming_a_skip_image_builds_it() {
    let ws = workspace_with_skip();
    // Explicitly naming the skip image overrides the skip.
    tailor_in(ws.path())
        .args(["slugs", "exp"])
        .assert()
        .success()
        .stdout(predicate::str::contains("exp_"));
}

#[test]
fn list_marks_a_skip_image() {
    let ws = workspace_with_skip();
    tailor_in(ws.path())
        .arg("list")
        .assert()
        .success()
        .stdout(predicate::str::contains("exp").and(predicate::str::contains("(skip)")));
}

// ───────────────────────────── fragment/value-level skip ─────────────────────────────

/// A 4-cell matrix workspace whose `variant=full` fragment is marked `skip: true`.
fn workspace_with_fragment_skip() -> TempDir {
    let tmp = TempDir::new().unwrap();
    tailor_in(tmp.path())
        .args(["init", "gadget", "advanced"])
        .assert()
        .success();
    let frag = tmp.path().join("gadget/by-variant/full.yaml");
    let orig = fs::read_to_string(&frag).unwrap();
    fs::write(&frag, format!("skip: true\n{orig}")).unwrap();
    tmp
}

#[test]
fn fragment_skip_drops_matching_cells_in_bulk() {
    let ws = workspace_with_fragment_skip();
    tailor_in(ws.path()).arg("slugs").assert().success().stdout(
        predicate::str::contains("gadget_minimal_").and(predicate::str::contains("full").not()),
    );
}

#[test]
fn pinning_the_skip_value_keeps_the_cells() {
    let ws = workspace_with_fragment_skip();
    tailor_in(ws.path())
        .args(["slugs", "-s", "variant=full"])
        .assert()
        .success()
        .stdout(predicate::str::contains("gadget_full_"));
}

#[test]
fn a_non_pinning_selector_does_not_resurrect_skip_cells() {
    // `-s arch=amd64` matches the skipped cells but does not pin `variant=full`, so they stay dropped.
    let ws = workspace_with_fragment_skip();
    tailor_in(ws.path())
        .args(["slugs", "-s", "arch=amd64"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("gadget_minimal_amd64")
                .and(predicate::str::contains("full").not()),
        );
}

#[test]
fn naming_a_skip_cell_keeps_it() {
    let ws = workspace_with_fragment_skip();
    tailor_in(ws.path())
        .args(["slugs", "--cell", "gadget_full_amd64_cosi"])
        .assert()
        .success()
        .stdout(predicate::str::contains("gadget_full_amd64_cosi"));
}

#[test]
fn named_build_schedules_transitive_depends_on_cells_before_consumer() {
    let ws = workspace_with_depends_on();
    let output = tailor_in(ws.path())
        .args(["build", "--dry-run", "consumer", "-s", "edition=lite"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8_lossy(&output);

    assert!(output.contains("5 cell(s) (dry-run)"), "{output}");
    assert_eq!(
        scheduled_cells(&output),
        [
            "foundation_amd64_cosi",
            "prepare_amd64_cosi",
            "prepare_arm64_cosi",
            "consumer_lite_amd64_cosi",
            "consumer_lite_arm64_cosi",
        ],
        "{output}"
    );
}

#[test]
fn consumer_filter_does_not_invalidate_an_explicit_depends_on_target() {
    let ws = workspace_with_depends_on();
    let output = tailor_in(ws.path())
        .args([
            "build",
            "--dry-run",
            "consumer_lite_amd64_cosi",
            "prepare",
            "foundation",
            "-s",
            "edition=lite",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8_lossy(&output);
    assert_eq!(
        scheduled_cells(&output),
        [
            "foundation_amd64_cosi",
            "prepare_amd64_cosi",
            "prepare_arm64_cosi",
            "consumer_lite_amd64_cosi",
        ],
        "{output}"
    );

    let output = tailor_in(ws.path())
        .args([
            "build",
            "--dry-run",
            "consumer",
            "prepare",
            "foundation",
            "--cell",
            "consumer_lite_amd64_cosi",
            "-s",
            "edition=lite",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8_lossy(&output);
    assert_eq!(
        scheduled_cells(&output),
        [
            "foundation_amd64_cosi",
            "prepare_amd64_cosi",
            "prepare_arm64_cosi",
            "consumer_lite_amd64_cosi",
        ],
        "{output}"
    );

    tailor_in(ws.path())
        .args(["build", "--dry-run", "foundation", "-s", "edition=lite"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("edition").and(predicate::str::contains("foundation")));

    tailor_in(ws.path())
        .args(["build", "--dry-run", "foundation", "-s", "arch=ppc64"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "no cells match the selection for image `foundation`",
        ));
}

#[test]
fn compatible_prerequisite_selector_unions_required_cells_and_pins_skips() {
    let ws = workspace_with_depends_on();
    let output = tailor_in(ws.path())
        .args([
            "build",
            "--dry-run",
            "consumer",
            "foundation",
            "-s",
            "arch=arm64",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8_lossy(&output);
    let scheduled: Vec<&str> = output
        .lines()
        .filter_map(|line| line.strip_prefix("# "))
        .collect();

    assert_eq!(
        scheduled,
        [
            "foundation_arm64_cosi",
            "foundation_amd64_cosi",
            "prepare_amd64_cosi",
            "prepare_arm64_cosi",
            "consumer_lite_arm64_cosi",
            "consumer_pro_arm64_cosi",
        ],
        "{output}"
    );
}

#[test]
fn input_producer_keeps_its_order_only_prerequisites() {
    let ws = workspace_with_depends_on();
    fs::write(
        ws.path().join("consumer/image.yaml"),
        "name: consumer\nmatrix:\n  arch: [amd64]\nbase:\n  path: ./base.img\ninputs:\n  - name: payload\n    image: prepare\n    output: cosi\noutputs: [{format: cosi}]\nconfig:\n  os:\n    hostname: consumer\n    additionalFiles:\n      - source: \"${inputs.payload}\"\n        destination: /payload.cosi\n",
    )
    .unwrap();
    let output = tailor_in(ws.path())
        .args(["build", "--dry-run", "consumer"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8_lossy(&output);
    let scheduled: Vec<&str> = output
        .lines()
        .filter_map(|line| line.strip_prefix("# "))
        .collect();

    assert_eq!(
        scheduled,
        [
            "foundation_amd64_cosi",
            "prepare_amd64_cosi",
            "consumer_amd64_cosi",
        ],
        "{output}"
    );
}
