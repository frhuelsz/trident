//! Integration tests for `tailor export` / `tailor export --check` (configs-only render-ahead).
//!
//! Each test scaffolds a real 4-cell matrix workspace via `tailor init … advanced`, so it runs
//! against a valid rendering workspace without hard-coding the schema. No Docker or network.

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

/// A scaffolded 4-cell matrix workspace (`variant × arch`).
fn workspace() -> TempDir {
    let tmp = TempDir::new().unwrap();
    tailor_in(tmp.path())
        .args(["init", "gadget", "advanced"])
        .assert()
        .success();
    tmp
}

/// Sorted `*.yaml` file names directly under `dir`.
fn yaml_files(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("yaml") {
            names.push(path.file_name().unwrap().to_str().unwrap().to_owned());
        }
    }
    names.sort();
    names
}

fn matrix_slug_set(ws: &Path) -> std::collections::BTreeSet<String> {
    let json = String::from_utf8(
        tailor_in(ws)
            .args(["matrix", "--format", "json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    let cells: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
    cells
        .iter()
        .map(|cell| cell["slug"].as_str().unwrap().to_owned())
        .collect()
}

fn rendered_slug_set(dir: &Path) -> std::collections::BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            std::path::Path::new(&name)
                .extension()
                .is_some_and(|ext| ext == "yaml")
                .then(|| {
                    std::path::Path::new(&name)
                        .file_stem()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
        })
        .collect()
}

#[test]
fn export_writes_one_yaml_per_cell_and_check_passes() {
    let ws = workspace();
    let out = ws.path().join("rendered");

    tailor_in(ws.path())
        .args(["export", "--output-dir", "rendered"])
        .assert()
        .success();
    // The advanced template is a variant[2] × arch[2] = 4-cell matrix.
    assert_eq!(yaml_files(&out).len(), 4, "one <slug>.yaml per cell");

    tailor_in(ws.path())
        .args(["export", "--check", "--output-dir", "rendered"])
        .assert()
        .success()
        .stdout(predicate::str::contains("up to date"));
}

#[test]
fn exported_config_matches_the_render_golden_bytes() {
    let ws = workspace();
    tailor_in(ws.path())
        .args(["export", "--output-dir", "rendered"])
        .assert()
        .success();
    // `tailor render` writes the same golden per cell under the image dir's `.rendered/`.
    tailor_in(ws.path()).arg("render").assert().success();

    for name in yaml_files(&ws.path().join("rendered")) {
        let exported = fs::read(ws.path().join("rendered").join(&name)).unwrap();
        let golden = fs::read(ws.path().join("gadget/.rendered").join(&name)).unwrap();
        assert_eq!(
            exported, golden,
            "export must match the render golden for {name}"
        );
    }
}

#[test]
fn check_detects_changed_missing_and_extra_drift() {
    let ws = workspace();
    let out = ws.path().join("rendered");
    tailor_in(ws.path())
        .args(["export", "--output-dir", "rendered"])
        .assert()
        .success();
    let first = out.join(&yaml_files(&out)[0]);

    // changed
    let mut content = fs::read(&first).unwrap();
    content.extend_from_slice(b"# drift\n");
    fs::write(&first, &content).unwrap();
    tailor_in(ws.path())
        .args(["export", "--check", "--output-dir", "rendered"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("changed").and(predicate::str::contains("out of date")));

    // re-export fixes the drift
    tailor_in(ws.path())
        .args(["export", "--output-dir", "rendered"])
        .assert()
        .success();
    tailor_in(ws.path())
        .args(["export", "--check", "--output-dir", "rendered"])
        .assert()
        .success();

    // extra (stale) file
    fs::write(out.join("stale_cell.yaml"), "x: 1\n").unwrap();
    tailor_in(ws.path())
        .args(["export", "--check", "--output-dir", "rendered"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("extra"));

    // re-export prunes the stale file
    tailor_in(ws.path())
        .args(["export", "--output-dir", "rendered"])
        .assert()
        .success()
        .stdout(predicate::str::contains("pruned"));
    assert!(!out.join("stale_cell.yaml").exists(), "stale file pruned");

    // missing file
    fs::remove_file(&first).unwrap();
    tailor_in(ws.path())
        .args(["export", "--check", "--output-dir", "rendered"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("missing"));
}

#[test]
fn export_block_makes_the_command_zero_arg() {
    let ws = workspace();
    // A declarative `export:` block (scope omitted → configsOnly) makes `tailor export` and
    // `tailor export --check` argument-free — the pre-commit/CI shape.
    let manifest = ws.path().join("tailor.yaml");
    let mut yaml = fs::read_to_string(&manifest).unwrap();
    yaml.push_str("\nexport:\n  outputDir: rendered\n");
    fs::write(&manifest, yaml).unwrap();

    tailor_in(ws.path()).arg("export").assert().success();
    assert_eq!(yaml_files(&ws.path().join("rendered")).len(), 4);

    tailor_in(ws.path())
        .args(["export", "--check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("up to date"));
}

#[test]
fn export_without_a_dir_or_config_is_an_error() {
    let ws = workspace();
    tailor_in(ws.path())
        .arg("export")
        .assert()
        .failure()
        .stderr(predicate::str::contains("outputDir"));
}

#[test]
fn slug_params_finalize_in_matrix_render_and_exact_export() {
    let ws = workspace();
    let image = ws.path().join("gadget/image.yaml");
    let mut text = fs::read_to_string(&image).unwrap();
    text = text.replace("  - format: cosi\n", "  - format: cosi\n  - format: vhd\n");
    text = text.replace(
        "base:\n",
        "params:\n  manifest: ../../artifacts/${slug}.spdx.json\n  alias: ${manifest}\nbase:\n",
    );
    text.push_str("  slugArtifact: ${alias}\n");
    fs::write(&image, text).unwrap();

    let matrix_slugs = matrix_slug_set(ws.path());
    assert_eq!(matrix_slugs.len(), 8);
    assert!(matrix_slugs.contains("gadget_full_arm64_vhd"));

    tailor_in(ws.path()).arg("render").assert().success();
    let rendered = ws.path().join("gadget/.rendered");
    let rendered_slugs = rendered_slug_set(&rendered);
    assert_eq!(rendered_slugs, matrix_slugs);
    for slug in &rendered_slugs {
        let value: serde_yaml_ng::Value =
            serde_yaml_ng::from_slice(&fs::read(rendered.join(format!("{slug}.yaml"))).unwrap())
                .unwrap();
        assert_eq!(
            value["slugArtifact"].as_str(),
            Some(format!("../../artifacts/{slug}.spdx.json").as_str())
        );
    }

    let out = ws.path().join("rendered");
    tailor_in(ws.path())
        .args([
            "export",
            "gadget",
            "--cell",
            "gadget_full_arm64_vhd",
            "--output-dir",
            "rendered",
        ])
        .assert()
        .success();
    assert_eq!(yaml_files(&out), vec!["gadget_full_arm64_vhd.yaml"]);
    let value: serde_yaml_ng::Value =
        serde_yaml_ng::from_slice(&fs::read(out.join("gadget_full_arm64_vhd.yaml")).unwrap())
            .unwrap();
    assert_eq!(
        value["slugArtifact"].as_str(),
        Some("../../artifacts/gadget_full_arm64_vhd.spdx.json")
    );
}

fn slug_acceptance_workspace(image_yaml: &str) -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("tailor.yaml"),
        r"schemaVersion: 1
toolchains:
  default: ic
  entries:
    - name: ic
      container: registry.example/imagecustomizer
defaults:
  outputs:
    - format: cosi
baseImages:
  - name: seed
    path: bases/seed.img
    arch: arm64
",
    )
    .unwrap();
    let image_dir = tmp.path().join("gadget");
    fs::create_dir(&image_dir).unwrap();
    fs::write(image_dir.join("image.yaml"), image_yaml).unwrap();
    (tmp, image_dir)
}

#[test]
fn inherited_architecture_slug_inventory_matches_rendered_outputs() {
    let (ws, image_dir) = slug_acceptance_workspace(
        r"name: gadget
matrix:
  edition: [lite, full]
outputs:
  - format: cosi
  - format: vhd
base:
  ref: seed
params:
  manifest: ../../artifacts/${slug}.spdx.json
  alias: ${manifest}
config:
  slugArtifact: ${alias}
",
    );
    let matrix_slugs = matrix_slug_set(ws.path());
    assert_eq!(matrix_slugs.len(), 4);
    assert!(matrix_slugs.contains("gadget_lite_arm64_cosi"));
    assert!(matrix_slugs.contains("gadget_full_arm64_vhd"));

    tailor_in(ws.path()).arg("render").assert().success();
    let rendered = image_dir.join(".rendered");
    let rendered_slugs = rendered_slug_set(&rendered);
    assert_eq!(rendered_slugs, matrix_slugs);
    for slug in &rendered_slugs {
        let value: serde_yaml_ng::Value =
            serde_yaml_ng::from_slice(&fs::read(rendered.join(format!("{slug}.yaml"))).unwrap())
                .unwrap();
        assert_eq!(
            value["slugArtifact"].as_str(),
            Some(format!("../../artifacts/{slug}.spdx.json").as_str())
        );
    }
}

#[test]
fn default_architecture_no_matrix_inventory_matches_rendered_outputs() {
    let (ws, image_dir) = slug_acceptance_workspace(
        r#"name: solo
outputs:
  - format: cosi
  - format: vhd
base:
  azureLinux:
    version: "3.0"
    variant: minimal-os
params:
  manifest: ../../artifacts/${slug}.spdx.json
  alias: ${manifest}
config:
  slugArtifact: ${alias}
"#,
    );
    let matrix_slugs = matrix_slug_set(ws.path());
    assert_eq!(matrix_slugs.len(), 2);
    assert_eq!(
        matrix_slugs,
        ["solo_amd64_cosi", "solo_amd64_vhd"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );

    tailor_in(ws.path()).arg("render").assert().success();
    let rendered = image_dir.join(".rendered");
    let rendered_slugs = rendered_slug_set(&rendered);
    assert_eq!(rendered_slugs, matrix_slugs);
    for slug in &rendered_slugs {
        let value: serde_yaml_ng::Value =
            serde_yaml_ng::from_slice(&fs::read(rendered.join(format!("{slug}.yaml"))).unwrap())
                .unwrap();
        assert_eq!(
            value["slugArtifact"].as_str(),
            Some(format!("../../artifacts/{slug}.spdx.json").as_str())
        );
    }
}

#[test]
fn build_help_lists_the_build_dir_base_override() {
    tailor()
        .args(["build", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--build-dir-base"));
}
