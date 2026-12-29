//! CLI contract tests for dependency-closed Tailor builds. All builds use `--dry-run`, so they
//! exercise scheduling and signing without Docker or network access.

use std::{fs, path::Path};

use assert_cmd::Command;
use tempfile::TempDir;

fn workspace() -> TempDir {
    let tmp = TempDir::new().unwrap();
    write(
        tmp.path(),
        "tailor.yaml",
        "schemaVersion: 1\npreviewFeatures: [signing]\ntoolchains:\n  default: ic\n  entries:\n    - name: ic\n      container: registry.example/imagecustomizer\n      tag: '1.0.0'\nsigning:\n  default: test-ca\n  profiles:\n    test-ca:\n      backend: local-test-ca\n      publishCaCert: ./artifacts/ca_cert.pem\n",
    );
    tmp
}

fn write(root: &Path, path: &str, body: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn image(ws: &TempDir, name: &str, body: &str) {
    write(ws.path(), &format!("{name}/image.yaml"), body);
}

fn build(ws: &TempDir, args: &[&str]) -> String {
    let output = Command::cargo_bin("tailor")
        .unwrap()
        .current_dir(ws.path())
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "tailor {} failed:\n{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn invocation_artifacts(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let (_, path) = line.split_once("--output-image-file ")?;
            Some(
                path.trim()
                    .trim_end_matches('\\')
                    .rsplit('/')
                    .next()?
                    .to_owned(),
            )
        })
        .collect()
}

fn dependency_workspace() -> TempDir {
    let ws = workspace();
    image(
        &ws,
        "foundation",
        "name: foundation\nsigning: true\nmatrix:\n  edition: [lite, pro]\nbase: {path: ./base.img}\nconfig: {os: {hostname: foundation}}\n",
    );
    write(ws.path(), "foundation/by-edition/pro.yaml", "skip: true\n");
    image(
        &ws,
        "prepare",
        "name: prepare\nskip: true\ndependsOn: [foundation]\nmatrix:\n  arch: [amd64, arm64]\nbase: {path: ./base.img}\nconfig: {os: {hostname: prepare}}\n",
    );
    image(
        &ws,
        "consumer",
        "name: consumer\ndependsOn: [prepare]\nmatrix:\n  channel: [stable, edge]\n  arch: [amd64]\nbase: {path: ./base.img}\nconfig: {os: {hostname: consumer}}\n",
    );
    image(
        &ws,
        "orphan",
        "name: orphan\nskip: true\nbase: {path: ./base.img}\nconfig: {os: {hostname: orphan}}\n",
    );
    ws
}

#[test]
fn selected_build_schedules_transitive_prerequisites_before_consumer_and_preserves_skip_and_signing()
 {
    let ws = dependency_workspace();
    let output = build(
        &ws,
        &["build", "--dry-run", "-s", "channel=stable", "consumer"],
    );

    assert!(output.contains("4 cell(s) (dry-run)"), "{output}");
    let foundation = output.find("foundation_lite_").unwrap();
    let prepare_amd64 = output.find("prepare_amd64").unwrap();
    let prepare_arm64 = output.find("prepare_arm64").unwrap();
    let consumer = output.find("consumer_stable_amd64").unwrap();
    assert!(
        foundation < prepare_amd64 && prepare_amd64 < consumer,
        "{output}"
    );
    assert!(prepare_arm64 < consumer, "{output}");
    assert!(!output.contains("foundation_pro_"), "{output}");
    assert!(output.contains("signing profile `test-ca`"), "{output}");
    assert!(output.contains("inject-files"), "{output}");
    assert_eq!(output.matches("--output-image-file").count(), 4, "{output}");
    assert_eq!(output.matches("inject-files").count(), 1, "{output}");

    let bulk = build(&ws, &["build", "--dry-run"]);
    assert!(
        !bulk.contains("orphan_"),
        "image skip should exclude bulk selection:\n{bulk}"
    );
}

#[test]
fn unnamed_bulk_build_omits_image_level_skips() {
    let ws = workspace();
    image(
        &ws,
        "normal",
        "name: normal\nbase: {path: ./base.img}\nconfig: {os: {hostname: normal}}\n",
    );
    image(
        &ws,
        "skipped",
        "name: skipped\nskip: true\nbase: {path: ./base.img}\nconfig: {os: {hostname: skipped}}\n",
    );
    let output = build(&ws, &["build", "--dry-run"]);
    assert!(output.contains("1 cell(s) (dry-run)"), "{output}");
    assert!(output.contains("normal_amd64_cosi"), "{output}");
    assert!(!output.contains("skipped_"), "{output}");
}

#[test]
fn consumer_selector_does_not_resurrect_fragment_skipped_prerequisite() {
    let ws = workspace();
    image(
        &ws,
        "foundation",
        "name: foundation\nmatrix:\n  channel: [stable, edge]\nbase: {path: ./base.img}\nconfig: {os: {hostname: foundation}}\n",
    );
    write(
        ws.path(),
        "foundation/by-channel/stable.yaml",
        "skip: true\n",
    );
    image(
        &ws,
        "consumer",
        "name: consumer\ndependsOn: [foundation]\nmatrix:\n  channel: [stable, edge]\nbase: {path: ./base.img}\nconfig: {os: {hostname: consumer}}\n",
    );

    let output = build(
        &ws,
        &["build", "--dry-run", "consumer", "-s", "channel=stable"],
    );
    assert_eq!(
        invocation_artifacts(&output)
            .iter()
            .map(|artifact| artifact.trim())
            .collect::<Vec<_>>(),
        [
            "foundation_edge_amd64_cosi.cosi",
            "consumer_stable_amd64_cosi.cosi"
        ],
        "{output}"
    );
}

#[test]
fn zero_cell_base_producer_does_not_schedule_its_dependencies_or_signing() {
    let ws = workspace();
    image(
        &ws,
        "consumer",
        "name: consumer\nmatrix:\n  channel: [stable, edge]\nbase: {path: ./base.img}\nconfig: {os: {hostname: consumer}}\n",
    );
    write(
        ws.path(),
        "consumer/by-channel/edge.yaml",
        "base:\n  $set:\n    image: producer\n",
    );
    image(
        &ws,
        "producer",
        "name: producer\nsigning: true\ndependsOn: [orphan]\nbase: {path: ./base.img}\nconfig: {os: {hostname: producer}}\n",
    );
    image(
        &ws,
        "orphan",
        "name: orphan\nsigning: true\nbase: {path: ./base.img}\nconfig: {os: {hostname: orphan}}\n",
    );

    let output = build(
        &ws,
        &["build", "--dry-run", "-s", "channel=stable", "consumer"],
    );
    assert!(output.contains("1 cell(s) (dry-run)"), "{output}");
    assert!(output.contains("consumer_stable_amd64_cosi"), "{output}");
    assert!(!output.contains("producer_"), "{output}");
    assert!(!output.contains("orphan_"), "{output}");
    assert!(!output.contains("signing profile"), "{output}");
    assert!(!output.contains("inject-files"), "{output}");
}

#[test]
fn input_producer_dependencies_schedule_their_all_cell_prerequisites() {
    let ws = workspace();
    image(
        &ws,
        "prepare",
        "name: prepare\nmatrix:\n  arch: [amd64, arm64]\nbase: {path: ./base.img}\nconfig: {os: {hostname: prepare}}\n",
    );
    image(
        &ws,
        "producer",
        "name: producer\ndependsOn: [prepare]\nmatrix:\n  edition: [lite, pro]\nbase: {path: ./base.img}\nconfig: {os: {hostname: producer}}\n",
    );
    image(
        &ws,
        "consumer",
        "name: consumer\ninputs:\n  - name: payload\n    image: producer\n    cell: {edition: lite}\nbase: {path: ./base.img}\nconfig:\n  os:\n    additionalFiles:\n      - source: \"${inputs.payload}\"\n        destination: /images/payload.cosi\n",
    );
    let output = build(&ws, &["build", "--dry-run", "consumer"]);
    assert!(output.contains("4 cell(s) (dry-run)"), "{output}");
    let prepare_amd64 = output.find("prepare_amd64").unwrap();
    let prepare_arm64 = output.find("prepare_arm64").unwrap();
    let producer_lite = output.find("producer_lite_").unwrap();
    let consumer = output.find("consumer_amd64_").unwrap();
    assert!(
        prepare_amd64 < producer_lite && prepare_arm64 < producer_lite,
        "{output}"
    );
    assert!(producer_lite < consumer, "{output}");
    assert!(!output.contains("producer_pro_"), "{output}");
}

#[test]
fn positional_consumer_cell_and_explicit_cell_selection_schedule_same_prerequisites() {
    let ws = dependency_workspace();
    let positional = build(&ws, &["build", "--dry-run", "consumer_stable_amd64_cosi"]);
    let selected = build(
        &ws,
        &[
            "build",
            "--dry-run",
            "consumer",
            "--cell",
            "consumer_stable_amd64_cosi",
        ],
    );
    assert_eq!(
        invocation_artifacts(&positional),
        invocation_artifacts(&selected)
    );
    assert!(positional.contains("consumer_stable_amd64"), "{positional}");
    assert!(selected.contains("consumer_stable_amd64"), "{selected}");
    for slug in ["prepare_amd64", "prepare_arm64", "foundation_lite_"] {
        assert!(positional.contains(slug), "{positional}");
        assert!(selected.contains(slug), "{selected}");
    }
}
