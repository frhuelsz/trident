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

fn tailor(dir: &Path) -> Command {
    let mut command = Command::cargo_bin("tailor").unwrap();
    command.current_dir(dir);
    command
}

fn cell_markers(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter_map(|line| {
            line.strip_prefix("# ")
                .and_then(|line| line.split_once(" —").map(|(slug, _)| slug).or(Some(line)))
        })
        .collect()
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
    let markers = cell_markers(&stdout);
    assert_eq!(
        markers
            .iter()
            .filter(|slug| slug.starts_with("consumer_"))
            .count(),
        1,
        "{markers:?}"
    );
    assert_eq!(
        markers
            .iter()
            .filter(|slug| slug.starts_with("foundation_"))
            .count(),
        2,
        "{markers:?}"
    );
    assert_eq!(
        markers
            .iter()
            .filter(|slug| slug.starts_with("prepare_"))
            .count(),
        1,
        "{markers:?}"
    );
    assert_eq!(
        markers
            .iter()
            .filter(|slug| slug.starts_with("payload_"))
            .count(),
        1,
        "{markers:?}"
    );
    assert!(
        markers
            .iter()
            .any(|slug| slug.starts_with("payload_stable_")),
        "{markers:?}"
    );
    let index = |prefix: &str| {
        markers
            .iter()
            .position(|slug| slug.starts_with(prefix))
            .unwrap()
    };
    assert!(index("foundation_") < index("prepare_"), "{markers:?}");
    assert!(index("prepare_") < index("payload_"), "{markers:?}");
    assert!(index("payload_") < index("consumer_"), "{markers:?}");
    assert!(
        !markers
            .iter()
            .any(|slug| slug == &"consumer_edge_amd64_cosi")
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
    let markers = cell_markers(&stdout);
    assert_eq!(
        markers
            .iter()
            .filter(|slug| slug.starts_with("consumer_"))
            .count(),
        1,
        "{markers:?}"
    );
    assert_eq!(
        markers
            .iter()
            .filter(|slug| slug.starts_with("foundation_"))
            .count(),
        2,
        "{markers:?}"
    );
    assert_eq!(
        markers
            .iter()
            .filter(|slug| slug.starts_with("prepare_"))
            .count(),
        1,
        "{markers:?}"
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
    let markers = cell_markers(&stdout);
    assert!(
        markers
            .iter()
            .any(|slug| slug.starts_with("foundation_stable_"))
    );
    assert!(
        !markers
            .iter()
            .any(|slug| slug.starts_with("foundation_edge_"))
    );
    assert!(markers.iter().any(|slug| slug.starts_with("prepare_")));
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
    let markers = cell_markers(&stdout);
    assert_eq!(
        markers
            .iter()
            .filter(|slug| slug.starts_with("prepare_"))
            .count(),
        0,
        "{markers:?}"
    );
    assert_eq!(
        markers
            .iter()
            .filter(|slug| slug.starts_with("foundation_"))
            .count(),
        2,
        "{markers:?}"
    );
    assert!(
        markers
            .iter()
            .position(|slug| slug.starts_with("foundation_"))
            .unwrap()
            < markers
                .iter()
                .position(|slug| slug.starts_with("consumer_"))
                .unwrap(),
        "{markers:?}"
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
