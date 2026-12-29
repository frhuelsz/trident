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

fn initialized_workspace() -> TempDir {
    let tmp = TempDir::new().unwrap();
    tailor_in(tmp.path())
        .args(["init", "gadget", "advanced"])
        .assert()
        .success();
    tmp
}

fn add_image(ws: &TempDir, name: &str, yaml: &str) {
    let image = ws.path().join(name);
    fs::create_dir_all(&image).unwrap();
    fs::write(image.join("image.yaml"), yaml).unwrap();
}

fn assert_cell_headers_once(output: &str, slugs: &[&str]) {
    for slug in slugs {
        let expected = format!("# {slug}");
        let count = output.lines().filter(|line| *line == expected).count();
        assert_eq!(
            count, 1,
            "expected exactly one `{expected}` header:\n{output}"
        );
    }
}

fn cell_header_position(output: &str, slug: &str) -> usize {
    let expected = format!("# {slug}");
    output
        .lines()
        .position(|line| line == expected)
        .unwrap_or_else(|| panic!("missing `{expected}` cell header:\n{output}"))
}

/// A scaffolded workspace (`gadget`, 4 cells) plus an experimental `exp` image marked `skip: true`.
fn workspace_with_skip() -> TempDir {
    let tmp = initialized_workspace();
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
    tailor_in(ws.path())
        .args(["build", "--dry-run"])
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

fn workspace_with_explicit_dependencies() -> TempDir {
    let tmp = initialized_workspace();
    add_image(
        &tmp,
        "foundation",
        "name: foundation\nskip: true\nmatrix:\n  channel: [stable, edge]\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );
    add_image(
        &tmp,
        "prepare",
        "name: prepare\ndependsOn: [foundation]\nmatrix:\n  channel: [stable, edge]\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );
    add_image(
        &tmp,
        "consumer",
        "name: consumer\ndependsOn: [prepare, foundation]\nmatrix:\n  channel: [stable, edge]\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );
    tmp
}

#[test]
fn selected_consumer_builds_every_enabled_explicit_prerequisite_cell() {
    let ws = workspace_with_explicit_dependencies();
    let output = tailor_in(ws.path())
        .args(["build", "--dry-run", "consumer", "-s", "channel=stable"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();

    // Both prerequisite matrices are independent of the consumer's selector; the consumer itself
    // remains narrowed to stable. The duplicate direct/transitive foundation edge schedules once.
    let slugs = [
        "foundation_stable_amd64_cosi",
        "foundation_edge_amd64_cosi",
        "prepare_stable_amd64_cosi",
        "prepare_edge_amd64_cosi",
        "consumer_stable_amd64_cosi",
    ];
    assert_cell_headers_once(&output, &slugs);
    assert_eq!(
        output.lines().filter(|line| line.starts_with("# ")).count(),
        5
    );
    assert!(output.contains("5 cell(s) (dry-run)"), "{output}");
    assert!(
        cell_header_position(&output, "foundation_stable_amd64_cosi")
            < cell_header_position(&output, "prepare_stable_amd64_cosi")
            && cell_header_position(&output, "prepare_stable_amd64_cosi")
                < cell_header_position(&output, "consumer_stable_amd64_cosi"),
        "prerequisites must render before the consumer:\n{output}"
    );
}

#[test]
fn positional_consumer_cell_still_builds_all_explicit_prerequisite_cells() {
    let ws = workspace_with_explicit_dependencies();
    let output = tailor_in(ws.path())
        .args(["build", "--dry-run", "consumer_stable_amd64_cosi"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();

    let slugs = [
        "foundation_stable_amd64_cosi",
        "foundation_edge_amd64_cosi",
        "prepare_stable_amd64_cosi",
        "prepare_edge_amd64_cosi",
        "consumer_stable_amd64_cosi",
    ];
    assert_cell_headers_once(&output, &slugs);
    assert_eq!(
        output.lines().filter(|line| line.starts_with("# ")).count(),
        5
    );
    assert!(output.contains("5 cell(s) (dry-run)"), "{output}");
}

#[test]
fn pure_depends_on_keeps_fragment_skipped_prerequisite_cells_out() {
    let ws = initialized_workspace();
    add_image(
        &ws,
        "producer",
        "name: producer\nmatrix:\n  channel: [stable, edge]\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );
    let edge = ws.path().join("producer/by-channel/edge.yaml");
    fs::create_dir_all(edge.parent().unwrap()).unwrap();
    fs::write(edge, "skip: true\n").unwrap();
    add_image(
        &ws,
        "consumer",
        "name: consumer\ndependsOn: [producer]\nbase: { path: ./base.raw }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );

    let output = tailor_in(ws.path())
        .args(["build", "--dry-run", "consumer"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();

    assert_cell_headers_once(
        &output,
        &["producer_stable_amd64_cosi", "consumer_amd64_cosi"],
    );
    assert_eq!(
        output.lines().filter(|line| line.starts_with("# ")).count(),
        2
    );
    assert!(
        !output
            .lines()
            .any(|line| line == "# producer_edge_amd64_cosi")
    );
    assert!(output.contains("2 cell(s) (dry-run)"), "{output}");
    assert!(
        cell_header_position(&output, "producer_stable_amd64_cosi")
            < cell_header_position(&output, "consumer_amd64_cosi"),
        "prerequisite must render before consumer:\n{output}"
    );
}

#[test]
fn image_level_skip_does_not_block_an_artifact_paired_producer() {
    let ws = initialized_workspace();
    add_image(
        &ws,
        "producer",
        "name: producer\nskip: true\nbase: { path: ./base.raw }\noutputs: [{ format: raw }]\nconfig: {}\n",
    );
    add_image(
        &ws,
        "consumer",
        "name: consumer\nbase: { image: producer }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );

    let output = tailor_in(ws.path())
        .args(["build", "--dry-run", "consumer"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();

    assert!(output.contains("producer_"));
    assert!(output.contains("consumer_"));
    assert!(output.contains("2 cell(s) (dry-run)"), "{output}");
    assert!(
        output.find("producer_").unwrap() < output.find("consumer_").unwrap(),
        "paired producer must render before consumer:\n{output}"
    );
}

#[test]
fn explicit_and_paired_edges_union_cells_but_keep_fragment_skip_boundary() {
    let ws = initialized_workspace();
    add_image(
        &ws,
        "producer",
        "name: producer\nmatrix:\n  channel: [stable, edge]\nbase: { path: ./base.raw }\noutputs: [{ format: raw }]\nconfig: {}\n",
    );
    let edge = ws.path().join("producer/by-channel/edge.yaml");
    fs::create_dir_all(edge.parent().unwrap()).unwrap();
    fs::write(edge, "skip: true\n").unwrap();
    add_image(
        &ws,
        "consumer",
        "name: consumer\ndependsOn: [producer]\nmatrix:\n  channel: [edge]\nbase: { image: producer }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );

    let output = tailor_in(ws.path())
        .args(["build", "--dry-run", "consumer", "-s", "channel=edge"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();

    // The enabled stable cell comes from dependsOn; the fragment-skipped edge cell is still
    // required by the base artifact pairing. Each producer cell is emitted once.
    assert_cell_headers_once(
        &output,
        &[
            "producer_stable_amd64_raw",
            "producer_edge_amd64_raw",
            "consumer_edge_amd64_cosi",
        ],
    );
    assert_eq!(
        output.lines().filter(|line| line.starts_with("# ")).count(),
        3
    );
    assert!(output.contains("3 cell(s) (dry-run)"), "{output}");
    assert!(
        cell_header_position(&output, "producer_stable_amd64_raw")
            < cell_header_position(&output, "consumer_edge_amd64_cosi"),
        "producer must render before consumer:\n{output}"
    );
}

#[test]
fn input_producer_depends_on_foundation_and_preserves_reverse_schedule_closure() {
    let ws = initialized_workspace();
    add_image(
        &ws,
        "foundation",
        "name: foundation\nmatrix:\n  channel: [stable, edge]\nbase: { path: ./base.raw }\noutputs: [{ format: raw }]\nconfig: {}\n",
    );
    let skipped = ws.path().join("foundation/by-channel/edge.yaml");
    fs::create_dir_all(skipped.parent().unwrap()).unwrap();
    fs::write(skipped, "skip: true\n").unwrap();
    add_image(
        &ws,
        "producer",
        "name: producer\ndependsOn: [foundation]\nmatrix: { channel: [edge] }\nbase: { image: foundation }\noutputs: [{ format: cosi }]\nconfig: {}\n",
    );
    add_image(
        &ws,
        "consumer",
        "name: consumer\nbase: { path: ./base.raw }\ninputs: [{ name: payload, image: producer, output: cosi }]\noutputs: [{ format: cosi }]\nconfig:\n  os:\n    additionalFiles:\n      - source: \"${inputs.payload}\"\n        destination: /payload.cosi\n",
    );

    let output = tailor_in(ws.path())
        .args(["build", "--dry-run", "consumer"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();

    // The consumer requires the producer cell. Planning that producer in reverse topological
    // order reveals its paired, fragment-skipped foundation artifact; dependsOn also requires the
    // enabled foundation cell.
    let slugs = [
        "foundation_stable_amd64_raw",
        "foundation_edge_amd64_raw",
        "producer_edge_amd64_cosi",
        "consumer_amd64_cosi",
    ];
    assert_cell_headers_once(&output, &slugs);
    assert_eq!(
        output.lines().filter(|line| line.starts_with("# ")).count(),
        4
    );
    assert!(output.contains("4 cell(s) (dry-run)"), "{output}");
    assert!(
        cell_header_position(&output, slugs[0]) < cell_header_position(&output, slugs[2])
            && cell_header_position(&output, slugs[1]) < cell_header_position(&output, slugs[2])
            && cell_header_position(&output, slugs[2]) < cell_header_position(&output, slugs[3]),
        "foundation and producer cells must precede downstream consumers:\n{output}"
    );
}
