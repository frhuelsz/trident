//! CLI regression tests for cell scheduling across order-only image dependencies.

use std::path::PathBuf;

use assert_cmd::Command;

fn dependencies_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dependencies")
}

fn tailor() -> Command {
    let mut cmd = Command::cargo_bin("tailor").unwrap();
    cmd.current_dir(dependencies_dir());
    cmd
}

fn dry_run(args: &[&str]) -> String {
    let output = tailor().args(args).output().expect("run tailor CLI");
    assert!(
        output.status.success(),
        "tailor failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn assert_once_before(output: &str, earlier: &str, later: &str) {
    let slugs = scheduled_slugs(output);
    assert_eq!(
        slugs.iter().filter(|slug| **slug == earlier).count(),
        1,
        "{output}"
    );
    assert_eq!(
        slugs.iter().filter(|slug| **slug == later).count(),
        1,
        "{output}"
    );
    assert!(
        slugs.iter().position(|slug| *slug == earlier).unwrap()
            < slugs.iter().position(|slug| *slug == later).unwrap(),
        "{earlier} must precede {later}: {slugs:?}"
    );
}

fn scheduled_slugs(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("# "))
        .collect()
}

#[test]
fn selected_consumer_builds_transitive_order_only_cells_once_in_order() {
    let output = dry_run(&["build", "--dry-run", "consumer"]);
    assert!(output.contains("6 cell(s) (dry-run)"), "{output}");
    let expected = [
        "foundation_one_amd64_raw",
        "foundation_two_amd64_raw",
        "prepare_alpha_amd64_raw",
        "prepare_beta_amd64_raw",
        "consumer_stable_amd64_raw",
        "consumer_edge_amd64_raw",
    ];
    let slugs = scheduled_slugs(&output);
    assert_eq!(slugs, expected, "{output}");
    for prerequisite in &expected[..4] {
        for consumer in &expected[4..] {
            assert_once_before(&output, prerequisite, consumer);
        }
    }
}

#[test]
fn consumer_selectors_do_not_narrow_order_only_prerequisites() {
    let by_axis = dry_run(&["build", "--dry-run", "consumer", "-s", "channel=stable"]);
    let by_slug = dry_run(&["build", "--dry-run", "consumer_stable_amd64_raw"]);
    for output in [&by_axis, &by_slug] {
        assert!(output.contains("5 cell(s) (dry-run)"), "{output}");
        let expected = [
            "foundation_one_amd64_raw",
            "foundation_two_amd64_raw",
            "prepare_alpha_amd64_raw",
            "prepare_beta_amd64_raw",
            "consumer_stable_amd64_raw",
        ];
        assert_eq!(scheduled_slugs(output), expected, "{output}");
        assert!(!output.contains("consumer_edge_amd64_raw"), "{output}");
    }
}

#[test]
fn input_producer_order_only_prerequisites_are_scheduled() {
    let output = dry_run(&["build", "--dry-run", "input-consumer"]);
    assert!(output.contains("4 cell(s) (dry-run)"), "{output}");
    assert_eq!(
        scheduled_slugs(&output),
        [
            "input-prereq_left_amd64_raw",
            "input-prereq_right_amd64_raw",
            "input-producer_amd64_raw",
            "input-consumer_amd64_raw",
        ],
        "{output}"
    );
    assert_once_before(
        &output,
        "input-prereq_left_amd64_raw",
        "input-producer_amd64_raw",
    );
    assert_once_before(
        &output,
        "input-prereq_right_amd64_raw",
        "input-producer_amd64_raw",
    );
    assert_once_before(
        &output,
        "input-producer_amd64_raw",
        "input-consumer_amd64_raw",
    );
}

#[test]
fn prerequisite_fragment_skips_remain_excluded_but_image_skip_does_not() {
    let output = dry_run(&["build", "--dry-run", "skip-consumer"]);
    assert!(output.contains("3 cell(s) (dry-run)"), "{output}");
    assert_eq!(
        scheduled_slugs(&output),
        [
            "fragment-prereq_kept_amd64_raw",
            "image-prereq_amd64_raw",
            "skip-consumer_amd64_raw",
        ],
        "{output}"
    );
}

#[test]
fn zero_cell_consumer_does_not_schedule_its_order_only_prerequisite() {
    let output = dry_run(&["build", "--dry-run", "zero-consumer"]);
    assert!(output.contains("0 cell(s) (dry-run)"), "{output}");
    assert!(scheduled_slugs(&output).is_empty(), "{output}");
    assert!(!output.contains("zero-prerequisite"), "{output}");
}
