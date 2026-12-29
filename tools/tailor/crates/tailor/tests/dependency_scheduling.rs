//! CLI regressions for dependency-aware build scheduling.

use std::path::PathBuf;

use assert_cmd::Command;

fn dependency_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dependency-scheduling")
}

fn tailor() -> Command {
    let mut cmd = Command::cargo_bin("tailor").unwrap();
    cmd.current_dir(dependency_dir());
    cmd
}

fn scheduled_slugs(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter_map(|line| {
            line.strip_prefix("# ")
                .and_then(|line| line.split_whitespace().next())
        })
        .filter(|slug| slug.ends_with("_cosi"))
        .collect()
}

#[test]
fn selected_consumer_builds_all_enabled_direct_and_transitive_prerequisites() {
    let output = tailor()
        .args(["build", "--dry-run", "consumer", "-s", "channel=stable"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        scheduled_slugs(&stdout),
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "consumer_stable_amd64_cosi"
        ],
        "{stdout}"
    );
}

#[test]
fn selecting_a_consumer_cell_still_schedules_prerequisites_once_in_order() {
    let output = tailor()
        .args(["build", "--dry-run", "consumer_stable_amd64_cosi"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        scheduled_slugs(&stdout),
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "consumer_stable_amd64_cosi"
        ]
    );
}

#[test]
fn input_producer_closure_schedules_its_own_prerequisites_and_paired_cell() {
    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "input-consumer",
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
    let stdout = String::from_utf8_lossy(&output.stdout);
    let slugs = scheduled_slugs(&stdout);
    assert_eq!(
        slugs
            .iter()
            .filter(|slug| **slug == "paired_stable_amd64_cosi")
            .count(),
        1
    );
    assert_eq!(
        slugs,
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "paired_stable_amd64_cosi",
            "input-consumer_stable_amd64_cosi"
        ]
    );
}

#[test]
fn explicitly_requested_prerequisite_unions_selection_without_duplicate_cells() {
    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "consumer",
            "foundation",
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
    let stdout = String::from_utf8_lossy(&output.stdout);
    let slugs = scheduled_slugs(&stdout);
    assert_eq!(
        slugs
            .iter()
            .filter(|slug| **slug == "foundation_stable_amd64_cosi")
            .count(),
        1
    );
    assert!(slugs.contains(&"foundation_edge_amd64_cosi"));
    assert_eq!(slugs.last(), Some(&"consumer_stable_amd64_cosi"));
}

#[test]
fn positional_consumer_cell_and_explicit_prerequisite_union_their_cells() {
    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "consumer_stable_amd64_cosi",
            "foundation",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        scheduled_slugs(&stdout),
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "consumer_stable_amd64_cosi"
        ],
        "{stdout}"
    );
}

#[test]
fn cell_option_consumer_selection_and_explicit_prerequisite_union_their_cells() {
    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "consumer",
            "foundation",
            "--cell",
            "consumer_stable_amd64_cosi",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        scheduled_slugs(&stdout),
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "consumer_stable_amd64_cosi"
        ],
        "{stdout}"
    );
}

#[test]
fn unrelated_explicit_target_keeps_no_matching_cell_diagnostic() {
    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "consumer",
            "skip-order-only",
            "--cell",
            "consumer_stable_amd64_cosi",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no cells match the selection for image `skip-order-only`"),
        "{stderr}"
    );
}

#[test]
fn ordinary_skip_filtering_and_explicit_skip_pins_are_preserved() {
    let bulk = tailor().args(["build", "--dry-run"]).output().unwrap();
    assert!(bulk.status.success());
    assert!(
        !scheduled_slugs(&String::from_utf8_lossy(&bulk.stdout))
            .contains(&"prepare_edge_amd64_cosi")
    );

    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "input-consumer",
            "-s",
            "channel=stable",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let slugs = scheduled_slugs(&stdout);
    assert!(!slugs.contains(&"prepare_edge_amd64_cosi"));
    assert!(
        slugs.contains(&"paired_stable_amd64_cosi"),
        "the skipped paired artifact is still required: {slugs:?}"
    );

    let pinned = tailor()
        .args(["build", "--dry-run", "prepare", "-s", "channel=edge"])
        .output()
        .unwrap();
    assert!(pinned.status.success());
    assert_eq!(
        scheduled_slugs(&String::from_utf8_lossy(&pinned.stdout)),
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_edge_amd64_cosi"
        ]
    );

    let named = tailor()
        .args([
            "build",
            "--dry-run",
            "prepare",
            "--cell",
            "prepare_edge_amd64_cosi",
        ])
        .output()
        .unwrap();
    assert!(named.status.success());
    assert_eq!(
        scheduled_slugs(&String::from_utf8_lossy(&named.stdout)),
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_edge_amd64_cosi"
        ]
    );
}

#[test]
fn consumer_skip_pin_does_not_unskip_a_skipped_prerequisite_cell() {
    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "filter-consumer",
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
    let stdout = String::from_utf8_lossy(&output.stdout);
    let slugs = scheduled_slugs(&stdout);
    assert_eq!(
        slugs,
        [
            "filter-prereq_edge_amd64_cosi",
            "filter-consumer_stable_amd64_cosi"
        ]
    );
}

#[test]
fn image_level_skipped_order_only_prerequisite_is_not_scheduled_or_signed() {
    let output = tailor()
        .args(["build", "--dry-run", "consumer", "-s", "channel=stable"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        scheduled_slugs(&stdout),
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "consumer_stable_amd64_cosi"
        ]
    );
    assert!(!stdout.contains("skip-order-only"));
    assert!(!stdout.contains("skip-tail_"));
    assert!(
        !stdout.contains("image(s): skip-order-only"),
        "skipped prerequisite must not trigger signing preflight/report: {stdout}"
    );
}

#[test]
fn explicitly_named_image_level_skip_target_is_still_built() {
    let output = tailor()
        .args(["build", "--dry-run", "skip-order-only"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        scheduled_slugs(&stdout),
        [
            "skip-tail_amd64_cosi",
            "skip-order-only_stable_amd64_cosi",
            "skip-order-only_edge_amd64_cosi"
        ]
    );
    assert!(stdout.contains("image(s): skip-order-only"));
    assert_eq!(
        stdout
            .lines()
            .filter(|line| line.contains("signed 3-pass"))
            .count(),
        2
    );
}

#[test]
fn image_base_pairing_schedules_required_skipped_producer_before_consumer() {
    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "base-consumer",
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
    let stdout = String::from_utf8_lossy(&output.stdout);
    let slugs = scheduled_slugs(&stdout);
    assert_eq!(
        slugs,
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "base-producer_spicy_amd64_cosi",
            "base-consumer_stable_amd64_cosi"
        ]
    );
    assert_eq!(
        slugs
            .iter()
            .filter(|slug| **slug == "base-producer_spicy_amd64_cosi")
            .count(),
        1
    );
}

#[test]
fn explicitly_requested_base_producer_unions_its_required_paired_cell() {
    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "base-consumer",
            "base-producer",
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
    let stdout = String::from_utf8_lossy(&output.stdout);
    let slugs = scheduled_slugs(&stdout);
    assert_eq!(
        slugs,
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "base-producer_spicy_amd64_cosi",
            "base-consumer_stable_amd64_cosi"
        ],
        "{stdout}"
    );
    assert_eq!(
        slugs
            .iter()
            .filter(|slug| **slug == "base-producer_spicy_amd64_cosi")
            .count(),
        1
    );
}

#[test]
fn explicitly_requested_input_producer_unions_its_required_paired_cell() {
    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "input-consumer",
            "paired",
            "--cell",
            "input-consumer_stable_amd64_cosi",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let slugs = scheduled_slugs(&stdout);
    assert_eq!(
        slugs,
        [
            "foundation_stable_amd64_cosi",
            "foundation_edge_amd64_cosi",
            "prepare_stable_amd64_cosi",
            "paired_stable_amd64_cosi",
            "input-consumer_stable_amd64_cosi"
        ],
        "{stdout}"
    );
    assert_eq!(
        slugs
            .iter()
            .filter(|slug| **slug == "paired_stable_amd64_cosi")
            .count(),
        1
    );
}

#[test]
fn paired_required_selection_does_not_hide_unrelated_target_selector_error() {
    let output = tailor()
        .args([
            "build",
            "--dry-run",
            "base-consumer",
            "base-producer",
            "skip-order-only",
            "--cell",
            "base-consumer_stable_amd64_cosi",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no cells match the selection for image `skip-order-only`"),
        "{stderr}"
    );
}

#[test]
fn only_scheduled_targets_contribute_signing_reports_and_signed_passes() {
    let output = tailor()
        .args(["build", "--dry-run", "consumer", "-s", "channel=stable"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout
            .lines()
            .filter(|line| line.contains("signed 3-pass"))
            .count(),
        2,
        "only the two scheduled foundation cells are signed: {stdout}"
    );
    assert!(stdout.contains("signing profile `test-ca` ready (image(s): foundation)"));
    assert!(!stdout.contains("image(s): consumer"));
    assert!(!stdout.contains("image(s): prepare"));
    assert!(!stdout.contains("image(s): paired"));
    assert!(!stdout.contains("unused-signed"));
}
