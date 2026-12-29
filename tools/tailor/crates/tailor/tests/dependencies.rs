//! CLI regression tests for selecting order-only dependency cells during a build.

use std::{fs, path::Path};

use assert_cmd::Command;
use tempfile::TempDir;

fn workspace() -> TempDir {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("tailor.yaml"),
        "schemaVersion: 1\ntoolchains:\n  default: ic\n  entries:\n    - name: ic\n      container: registry.example/imagecustomizer\n      tag: local\ndefaults:\n  outputs: [{format: cosi}]\n",
    )
    .unwrap();
    for (name, body) in [
        (
            "foundation",
            "name: foundation\nmatrix:\n  channel: [stable, edge]\nbase: {azureLinux: {version: '3.0', variant: minimal-os}}\nconfig: {os: {hostname: foundation}}\n",
        ),
        (
            "prepare",
            "name: prepare\ndependsOn: [foundation]\nbase: {azureLinux: {version: '3.0', variant: minimal-os}}\nconfig: {os: {hostname: prepare}}\n",
        ),
        (
            "payload",
            "name: payload\nmatrix:\n  channel: [stable, edge]\ndependsOn: [prepare]\nbase: {azureLinux: {version: '3.0', variant: minimal-os}}\nconfig: {os: {hostname: payload}}\n",
        ),
        (
            "consumer",
            "name: consumer\nmatrix:\n  channel: [stable, edge]\ndependsOn: [prepare, foundation]\ninputs: [{name: payload, image: payload}]\nbase: {azureLinux: {version: '3.0', variant: minimal-os}}\nconfig: {os: {hostname: consumer}}\n",
        ),
    ] {
        let dir = tmp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("image.yaml"), body).unwrap();
    }
    tmp
}

fn workspace_with_skipped_prepare_edge() -> TempDir {
    let tmp = workspace();
    let prepare = tmp.path().join("prepare");
    let image = prepare.join("image.yaml");
    let contents = fs::read_to_string(&image).unwrap();
    fs::write(
        image,
        contents.replace(
            "name: prepare\ndependsOn:",
            "name: prepare\nmatrix:\n  channel: [stable, edge]\ndependsOn:",
        ),
    )
    .unwrap();
    let fragments = prepare.join("by-channel");
    fs::create_dir_all(&fragments).unwrap();
    fs::write(fragments.join("edge.yaml"), "skip: true\n").unwrap();
    tmp
}

fn tailor(dir: &Path) -> Command {
    let mut command = Command::cargo_bin("tailor").unwrap();
    command.current_dir(dir);
    command
}

fn cell_markers(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.strip_prefix("# ")?;
            let slug = line.split_once(" —").map_or(line, |(slug, _)| slug);
            slug.ends_with("_cosi").then_some(slug)
        })
        .collect()
}

fn assert_cell_markers(output: &str, expected: &[&str]) {
    assert_eq!(cell_markers(output), expected);
}

#[test]
fn selected_build_schedules_prerequisites_transitively_once_before_consumers() {
    let ws = workspace();
    let output = tailor(ws.path())
        .args(["build", "--dry-run", "consumer", "-s", "channel=stable"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_cell_markers(
        &stdout,
        &[
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_amd64_cosi",
            "payload_stable_amd64_cosi",
            "consumer_stable_amd64_cosi",
        ],
    );
}

#[test]
fn positional_consumer_slug_keeps_prerequisites_unfiltered() {
    let ws = workspace();
    let output = tailor(ws.path())
        .args(["build", "--dry-run", "consumer_stable_amd64_cosi"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_cell_markers(
        &stdout,
        &[
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_amd64_cosi",
            "payload_stable_amd64_cosi",
            "consumer_stable_amd64_cosi",
        ],
    );
}

#[test]
fn explicitly_pinned_skipped_prerequisite_cell_is_unioned_with_enabled_cells_by_axis() {
    let ws = workspace_with_skipped_prepare_edge();
    let output = tailor(ws.path())
        .args([
            "build",
            "--dry-run",
            "consumer",
            "prepare",
            "-s",
            "channel=edge",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_cell_markers(
        &String::from_utf8(output.stdout).unwrap(),
        &[
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "payload_edge_amd64_cosi",
            "consumer_edge_amd64_cosi",
        ],
    );
}

#[test]
fn explicitly_pinned_skipped_prerequisite_cell_is_unioned_with_enabled_cells_by_slug() {
    let ws = workspace_with_skipped_prepare_edge();
    let output = tailor(ws.path())
        .args([
            "build",
            "--dry-run",
            "consumer_edge_amd64_cosi",
            "prepare_edge_amd64_cosi",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_cell_markers(
        &String::from_utf8(output.stdout).unwrap(),
        &[
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "payload_edge_amd64_cosi",
            "consumer_edge_amd64_cosi",
        ],
    );
}

#[test]
fn dependency_selection_respects_fragment_skip_but_includes_skip_images() {
    let ws = workspace();
    fs::write(
        ws.path().join("prepare/image.yaml"),
        "name: prepare\nskip: true\ndependsOn: [foundation]\nbase: {azureLinux: {version: '3.0', variant: minimal-os}}\nconfig: {os: {hostname: prepare}}\n",
    )
    .unwrap();
    let fragment_dir = ws.path().join("foundation/by-channel");
    fs::create_dir_all(&fragment_dir).unwrap();
    fs::write(fragment_dir.join("edge.yaml"), "skip: true\n").unwrap();

    let output = tailor(ws.path())
        .args(["build", "--dry-run", "consumer", "-s", "channel=stable"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let expected = [
        "foundation_stable_amd64_cosi",
        "prepare_amd64_cosi",
        "payload_stable_amd64_cosi",
        "consumer_stable_amd64_cosi",
    ];
    assert_cell_markers(&stdout, &expected);

    let output = tailor(ws.path())
        .args(["build", "--dry-run", "consumer_stable_amd64_cosi"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_cell_markers(&String::from_utf8(output.stdout).unwrap(), &expected);
}

#[test]
fn fully_fragment_skipped_order_only_intermediate_still_propagates_prerequisites() {
    let ws = workspace();
    let prepare = ws.path().join("prepare");
    fs::write(
        prepare.join("image.yaml"),
        "name: prepare\nmatrix:\n  channel: [stable, edge]\ndependsOn: [foundation]\nbase: {azureLinux: {version: '3.0', variant: minimal-os}}\nconfig: {os: {hostname: prepare}}\n",
    )
    .unwrap();
    let fragments = prepare.join("by-channel");
    fs::create_dir_all(&fragments).unwrap();
    fs::write(fragments.join("stable.yaml"), "skip: true\n").unwrap();
    fs::write(fragments.join("edge.yaml"), "skip: true\n").unwrap();
    let consumer = ws.path().join("consumer/image.yaml");
    let original = fs::read_to_string(&consumer).unwrap();
    fs::write(
        consumer,
        original.replace("dependsOn: [prepare, foundation]", "dependsOn: [prepare]"),
    )
    .unwrap();

    let output = tailor(ws.path())
        .args(["build", "--dry-run", "consumer", "-s", "channel=stable"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_cell_markers(
        &stdout,
        &[
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "payload_stable_amd64_cosi",
            "consumer_stable_amd64_cosi",
        ],
    );
}

#[test]
fn explicitly_requested_prerequisite_ignores_consumer_only_positional_selector() {
    let ws = workspace();
    let prepare = ws.path().join("prepare/image.yaml");
    let contents = fs::read_to_string(&prepare).unwrap();
    fs::write(
        prepare,
        contents.replace(
            "name: prepare\ndependsOn:",
            "name: prepare\nmatrix:\n  channel: [stable, edge]\ndependsOn:",
        ),
    )
    .unwrap();
    let output = tailor(ws.path())
        .args([
            "build",
            "--dry-run",
            "consumer_stable_amd64_cosi",
            "prepare",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_cell_markers(
        &String::from_utf8(output.stdout).unwrap(),
        &[
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "prepare_edge_amd64_cosi",
            "payload_stable_amd64_cosi",
            "consumer_stable_amd64_cosi",
        ],
    );
}

#[test]
fn explicitly_requested_prerequisite_with_different_axes_ignores_consumer_selector() {
    let ws = workspace();
    // The default fixture's prepare has no channel axis; only the consumer and payload do.
    let output = tailor(ws.path())
        .args([
            "build",
            "--dry-run",
            "consumer",
            "prepare",
            "-s",
            "channel=stable",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_cell_markers(
        &String::from_utf8(output.stdout).unwrap(),
        &[
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_amd64_cosi",
            "payload_stable_amd64_cosi",
            "consumer_stable_amd64_cosi",
        ],
    );
}

#[test]
fn unrelated_explicit_target_still_validates_consumer_selector_axes() {
    let ws = workspace();
    let unrelated = ws.path().join("unrelated");
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(
        unrelated.join("image.yaml"),
        "name: unrelated\nbase: {azureLinux: {version: '3.0', variant: minimal-os}}\nconfig: {os: {hostname: unrelated}}\n",
    )
    .unwrap();
    let output = tailor(ws.path())
        .args([
            "build",
            "--dry-run",
            "consumer",
            "unrelated",
            "-s",
            "channel=stable",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("which image `unrelated` does not declare (axes: arch)"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn input_only_producer_propagates_its_order_only_prerequisite() {
    let ws = workspace();
    let consumer = ws.path().join("consumer/image.yaml");
    let original = fs::read_to_string(&consumer).unwrap();
    fs::write(
        consumer,
        original.replace("dependsOn: [prepare, foundation]\n", ""),
    )
    .unwrap();
    let output = tailor(ws.path())
        .args(["build", "--dry-run", "consumer", "-s", "channel=stable"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_cell_markers(
        &String::from_utf8(output.stdout).unwrap(),
        &[
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_amd64_cosi",
            "payload_stable_amd64_cosi",
            "consumer_stable_amd64_cosi",
        ],
    );
}

#[test]
fn signed_order_only_prerequisite_uses_signed_dry_run_pipeline() {
    let ws = workspace();
    fs::write(
        ws.path().join("tailor.yaml"),
        "schemaVersion: 1\npreviewFeatures: [signing]\ntoolchains:\n  default: ic\n  entries:\n    - name: ic\n      container: registry.example/imagecustomizer\n      tag: local\ndefaults:\n  outputs: [{format: cosi}]\nsigning:\n  default: test-ca\n  profiles:\n    test-ca:\n      backend: local-test-ca\n      publishCaCert: ./artifacts/ca_cert.pem\n",
    )
    .unwrap();
    let foundation = fs::read_to_string(ws.path().join("foundation/image.yaml")).unwrap();
    fs::write(
        ws.path().join("foundation/image.yaml"),
        foundation.replacen("name: foundation\n", "name: foundation\nsigning: true\n", 1),
    )
    .unwrap();

    let output = tailor(ws.path())
        .args(["build", "--dry-run", "consumer", "-s", "channel=stable"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_cell_markers(
        &stdout,
        &[
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_amd64_cosi",
            "payload_stable_amd64_cosi",
            "consumer_stable_amd64_cosi",
        ],
    );
    assert!(
        stdout.contains("signing profile `test-ca` ready"),
        "{stdout}"
    );
    assert!(
        stdout.contains("foundation_stable_amd64_cosi — signed 3-pass"),
        "{stdout}"
    );
    assert!(stdout.contains("inject-files"), "{stdout}");
    assert!(stdout.contains("ca_cert.pem"), "{stdout}");
}
