//! CLI regression tests for scheduling declared image prerequisites.

use std::{fs, path::Path};

use assert_cmd::Command;
use tempfile::TempDir;

fn tailor_in(dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("tailor").unwrap();
    cmd.current_dir(dir);
    cmd
}

fn workspace() -> TempDir {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("tailor.yaml"),
        "schemaVersion: 1\ntoolchains:\n  default: ic\n  entries:\n    - name: ic\n      container: registry.example/imagecustomizer\n      tag: \"1.0.0\"\ndefaults:\n  outputs: [{ format: cosi }]\n",
    )
    .unwrap();
    tmp
}

fn image(root: &Path, name: &str, yaml: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("image.yaml"),
        format!(
            "name: {name}\nbase:\n  azureLinux:\n    version: \"3.0\"\n    variant: minimal-os\n{yaml}"
        ),
    )
    .unwrap();
}

fn output(dir: &Path, args: &[&str]) -> String {
    let result = tailor_in(dir).args(args).output().unwrap();
    assert!(
        result.status.success(),
        "tailor {:?} failed:\n{}",
        args,
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn assert_once_before(output: &str, earlier: &[&str], later: &str) {
    for slug in earlier {
        assert_eq!(
            output
                .lines()
                .filter(|line| *line == format!("# {slug}"))
                .count(),
            1,
            "expected one invocation of {slug} in:\n{output}"
        );
        assert!(
            output.find(&format!("# {slug}\n")).unwrap()
                < output.find(&format!("# {later}\n")).unwrap(),
            "{slug} must be scheduled before {later}:\n{output}"
        );
    }
}

fn transitive_workspace() -> TempDir {
    let ws = workspace();
    image(
        ws.path(),
        "foundation",
        "matrix:\n  tier: [base, extra]\nconfig: {}\n",
    );
    image(
        ws.path(),
        "prepare",
        "matrix:\n  flavor: [small, large]\ndependsOn: [foundation]\nconfig: {}\n",
    );
    image(
        ws.path(),
        "consumer",
        "matrix:\n  channel: [stable, edge]\ndependsOn: [prepare, foundation]\nconfig: {}\n",
    );
    ws
}

#[test]
fn selected_axis_schedules_all_transitive_prerequisite_cells_once_and_first() {
    let ws = transitive_workspace();
    let out = output(
        ws.path(),
        &["build", "--dry-run", "consumer", "-s", "channel=stable"],
    );
    assert!(out.contains("5 cell(s) (dry-run)"), "{out}");
    assert!(!out.contains("consumer_edge_"), "{out}");
    for prepare in ["prepare_small_amd64_cosi", "prepare_large_amd64_cosi"] {
        assert_once_before(
            &out,
            &["foundation_base_amd64_cosi", "foundation_extra_amd64_cosi"],
            prepare,
        );
    }
    assert_once_before(
        &out,
        &[
            "foundation_base_amd64_cosi",
            "foundation_extra_amd64_cosi",
            "prepare_small_amd64_cosi",
            "prepare_large_amd64_cosi",
        ],
        "consumer_stable_amd64_cosi",
    );
}

#[test]
fn exact_consumer_slug_keeps_prerequisites_but_only_that_consumer_cell() {
    let ws = transitive_workspace();
    let out = output(
        ws.path(),
        &["build", "--dry-run", "consumer_stable_amd64_cosi"],
    );
    assert!(out.contains("5 cell(s) (dry-run)"), "{out}");
    assert!(!out.contains("consumer_edge_"), "{out}");
    for prepare in ["prepare_small_amd64_cosi", "prepare_large_amd64_cosi"] {
        assert_once_before(
            &out,
            &["foundation_base_amd64_cosi", "foundation_extra_amd64_cosi"],
            prepare,
        );
    }
    assert_once_before(
        &out,
        &[
            "foundation_base_amd64_cosi",
            "foundation_extra_amd64_cosi",
            "prepare_small_amd64_cosi",
            "prepare_large_amd64_cosi",
        ],
        "consumer_stable_amd64_cosi",
    );
}

#[test]
fn input_producer_prerequisites_are_scheduled_with_the_paired_producer() {
    let ws = workspace();
    image(ws.path(), "input-base", "config: {}\n");
    image(
        ws.path(),
        "input-producer",
        "dependsOn: [input-base]\nconfig: {}\n",
    );
    image(
        ws.path(),
        "consumer",
        "inputs: [{ name: payload, image: input-producer }]\nconfig: {}\n",
    );
    let out = output(ws.path(), &["build", "--dry-run", "consumer"]);
    assert!(out.contains("3 cell(s) (dry-run)"), "{out}");
    assert_once_before(
        &out,
        &["input-base_amd64_cosi"],
        "input-producer_amd64_cosi",
    );
    assert_once_before(
        &out,
        &["input-base_amd64_cosi", "input-producer_amd64_cosi"],
        "consumer_amd64_cosi",
    );
}

#[test]
fn fragment_skip_is_preserved_but_image_skip_does_not_block_dependency_build() {
    let ws = workspace();
    image(
        ws.path(),
        "foundation",
        "matrix:\n  tier: [base, extra]\nconfig: {}\n",
    );
    let fragment = ws.path().join("foundation/by-tier/extra.yaml");
    fs::create_dir_all(fragment.parent().unwrap()).unwrap();
    fs::write(&fragment, "skip: true\n").unwrap();
    image(ws.path(), "bulk-skipped", "skip: true\nconfig: {}\n");
    image(
        ws.path(),
        "consumer",
        "dependsOn: [foundation, bulk-skipped]\nconfig: {}\n",
    );
    let out = output(ws.path(), &["build", "--dry-run", "consumer"]);
    assert!(out.contains("3 cell(s) (dry-run)"), "{out}");
    assert!(out.contains("foundation_base_amd64_cosi"), "{out}");
    assert!(!out.contains("foundation_extra_amd64_cosi"), "{out}");
    assert!(out.contains("# bulk-skipped_amd64_cosi"), "{out}");
}

#[test]
fn signing_prerequisite_uses_its_configured_profile_in_dry_run() {
    let ws = workspace();
    fs::write(
        ws.path().join("tailor.yaml"),
        "schemaVersion: 1\npreviewFeatures: [signing]\ntoolchains:\n  default: ic\n  entries:\n    - name: ic\n      container: registry.example/imagecustomizer\n      tag: \"1.0.0\"\ndefaults:\n  outputs: [{ format: cosi }]\nsigning:\n  default: test-ca\n  profiles:\n    test-ca:\n      backend: local-test-ca\n      publishCaCert: ./artifacts/ca_cert.pem\n",
    )
    .unwrap();
    image(ws.path(), "signed-prepare", "signing: true\nconfig: {}\n");
    image(
        ws.path(),
        "consumer",
        "dependsOn: [signed-prepare]\nconfig: {}\n",
    );
    let out = output(ws.path(), &["build", "--dry-run", "consumer"]);
    assert!(out.contains("2 cell(s) (dry-run)"), "{out}");
    assert!(out.contains("signing profile `test-ca` ready"), "{out}");
    let signed = out.find("inject-files").expect("signed three-pass");
    let prerequisite = out
        .find("# signed-prepare_amd64_cosi")
        .expect("signed prerequisite cell");
    let consumer = out.find("consumer_amd64_cosi").unwrap();
    assert!(prerequisite < consumer && signed > prerequisite, "{out}");
}
