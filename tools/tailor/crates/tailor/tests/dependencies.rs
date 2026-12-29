//! CLI integration tests for explicit inter-image build dependencies.

use std::{fs, path::Path};

use assert_cmd::Command;
use tempfile::TempDir;

fn write(root: &Path, relative_path: &str, contents: &str) {
    let path = root.join(relative_path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn dependency_workspace() -> TempDir {
    let tmp = TempDir::new().unwrap();
    write(
        tmp.path(),
        "tailor.yaml",
        r#"
schemaVersion: 1
previewFeatures:
  - signing
toolchains:
  default: ic
  entries:
    - name: ic
      container: registry.example/imagecustomizer
      version: "2.0.0"
defaults:
  outputs:
    - format: cosi
signing:
  default: test-ca
  profiles:
    test-ca:
      backend: local-test-ca
      publishCaCert: ./artifacts/ca_cert.pem
"#,
    );
    write(
        tmp.path(),
        "foundation/image.yaml",
        r"
name: foundation
skip: true
matrix:
  flavor: [min, full, excluded]
selectors:
  include:
    - { flavor: [min, full] }
base:
  path: ./base.img
config:
  os:
    hostname: foundation
",
    );
    write(tmp.path(), "foundation/by-flavor/full.yaml", "skip: true\n");
    write(
        tmp.path(),
        "prepare/image.yaml",
        r"
name: prepare
dependsOn: [foundation, prepare-prereq]
signing: true
matrix:
  stage: [one, two]
base:
  path: ./base.img
config:
  os:
    hostname: prepare
",
    );
    write(
        tmp.path(),
        "prepare-prereq/image.yaml",
        r"
name: prepare-prereq
matrix:
  step: [first, second]
base:
  path: ./base.img
config:
  os:
    hostname: prepare-prereq
",
    );
    write(
        tmp.path(),
        "producer-setup/image.yaml",
        r"
name: producer-setup
matrix:
  step: [first, second]
base:
  path: ./base.img
config:
  os:
    hostname: producer-setup
",
    );
    write(
        tmp.path(),
        "producer/image.yaml",
        r"
name: producer
dependsOn: [producer-setup]
matrix:
  variant: [a, b]
base:
  path: ./base.img
config:
  os:
    hostname: producer
",
    );
    write(
        tmp.path(),
        "consumer/image.yaml",
        r#"
name: consumer
dependsOn: [prepare, foundation]
matrix:
  channel: [stable, edge]
inputs:
  - name: payload
    image: producer
    cell: { variant: b }
base:
  path: ./base.img
config:
  os:
    hostname: consumer
    additionalFiles:
      - source: "${inputs.payload}"
        destination: /payload.cosi
"#,
    );
    tmp
}

fn dry_run_invocations(workspace: &TempDir, args: &[&str]) -> (String, Vec<String>) {
    let mut command = Command::cargo_bin("tailor").unwrap();
    let output = command
        .current_dir(workspace.path())
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let invocations: Vec<String> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("# "))
        .filter_map(|heading| heading.split_whitespace().next())
        .filter(|heading| {
            [
                "consumer_",
                "foundation_",
                "prepare_",
                "prepare-",
                "producer_",
                "producer-",
            ]
            .iter()
            .any(|prefix| heading.starts_with(prefix))
        })
        .map(str::to_owned)
        .collect();
    (stdout, invocations)
}

fn assert_dependency_schedule(stdout: &str, invocations: &[String]) {
    let mut actual: Vec<&str> = invocations.iter().map(String::as_str).collect();
    actual.sort_unstable();
    assert_eq!(
        actual,
        [
            "consumer_stable_amd64_cosi",
            "foundation_min_amd64_cosi",
            "prepare-prereq_first_amd64_cosi",
            "prepare-prereq_second_amd64_cosi",
            "prepare_one_amd64_cosi",
            "prepare_two_amd64_cosi",
            "producer-setup_first_amd64_cosi",
            "producer-setup_second_amd64_cosi",
            "producer_b_amd64_cosi",
        ]
    );
    assert_eq!(invocations.len(), 9, "invocations: {invocations:?}");
    assert!(
        !actual.contains(&"consumer_edge_amd64_cosi")
            && !actual.contains(&"producer_a_amd64_cosi")
            && !actual.contains(&"foundation_full_amd64_cosi")
            && !actual.contains(&"foundation_excluded_amd64_cosi"),
        "unexpected cells: {invocations:?}"
    );

    let position = |slug: &str| {
        invocations
            .iter()
            .position(|invocation| invocation.as_str() == slug)
            .unwrap_or_else(|| panic!("missing {slug} in {invocations:?}"))
    };
    let consumer = position("consumer_stable_amd64_cosi");
    let foundation = position("foundation_min_amd64_cosi");
    for dependent in ["prepare_one_amd64_cosi", "prepare_two_amd64_cosi"] {
        assert!(
            foundation < position(dependent),
            "foundation must precede {dependent}: {invocations:?}"
        );
    }
    for transitive in [
        "prepare-prereq_first_amd64_cosi",
        "prepare-prereq_second_amd64_cosi",
    ] {
        assert!(
            position(transitive) < position("prepare_one_amd64_cosi")
                && position(transitive) < position("prepare_two_amd64_cosi"),
            "{transitive} must precede the intermediate prerequisite: {invocations:?}"
        );
        assert!(
            position(transitive) < consumer,
            "{transitive} must precede the consumer: {invocations:?}"
        );
    }
    for setup in [
        "producer-setup_first_amd64_cosi",
        "producer-setup_second_amd64_cosi",
    ] {
        assert!(
            position(setup) < position("producer_b_amd64_cosi"),
            "{setup} must precede the paired input producer: {invocations:?}"
        );
        assert!(
            position(setup) < consumer,
            "{setup} must precede the consumer: {invocations:?}"
        );
    }
    for prerequisite in [
        "foundation_min_amd64_cosi",
        "prepare_one_amd64_cosi",
        "prepare_two_amd64_cosi",
        "producer_b_amd64_cosi",
        "producer-setup_first_amd64_cosi",
        "producer-setup_second_amd64_cosi",
        "prepare-prereq_first_amd64_cosi",
        "prepare-prereq_second_amd64_cosi",
    ] {
        assert!(
            position(prerequisite) < consumer,
            "{prerequisite} must be invoked before the consumer: {invocations:?}"
        );
    }
    assert!(
        stdout.contains("# prepare_one_amd64_cosi — signed 3-pass")
            && stdout.contains("inject-files")
            && stdout.contains("signing profile `test-ca` ready"),
        "signed prerequisite dry-run was not reported:\n{stdout}"
    );
}

#[test]
fn filtered_consumer_builds_all_eligible_depends_on_cells_and_paired_input_cell() {
    let workspace = dependency_workspace();
    let (stdout, invocations) = dry_run_invocations(
        &workspace,
        &["build", "--dry-run", "consumer", "-s", "channel=stable"],
    );
    assert_dependency_schedule(&stdout, &invocations);
}

#[test]
fn positional_consumer_cell_slug_builds_all_eligible_prerequisites() {
    let workspace = dependency_workspace();
    let (stdout, invocations) = dry_run_invocations(
        &workspace,
        &["build", "--dry-run", "consumer_stable_amd64_cosi"],
    );
    assert_dependency_schedule(&stdout, &invocations);
}
