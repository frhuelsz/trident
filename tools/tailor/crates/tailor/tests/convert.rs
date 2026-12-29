//! Integration tests for `tailor convert` — the workspace-free `imagecustomizer convert` wrapper.
//!
//! The dry-run path is daemon-free (it renders the container invocation via a no-op runtime), so
//! these run in CI without Docker or network. The input lives in a subdirectory of the working
//! directory so the default output dir is a safe read-write mount.

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

fn tailor() -> Command {
    Command::cargo_bin("tailor").unwrap()
}

/// A temp working dir with a dummy input image at `imgs/disk.vhdx`.
fn workspace_with_input() -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("imgs");
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("disk.vhdx");
    fs::write(&input, b"not a real image, dry-run only").unwrap();
    (tmp, input)
}

fn convert_in(dir: &Path) -> Command {
    let mut cmd = tailor();
    cmd.current_dir(dir);
    cmd
}

// A local Docker API stub creates the requested staging artifact; no container or image is run.
// This exercises the real final rename, which the dry-run output cannot reveal.
struct FakeEngine {
    host: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeEngine {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let host = format!("tcp://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(err) => panic!("fake engine accept: {err}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buf = [0; 4096];
                let header_end = loop {
                    let n = stream.read(&mut buf).unwrap();
                    assert_ne!(n, 0);
                    request.extend_from_slice(&buf[..n]);
                    if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let header = String::from_utf8_lossy(&request[..header_end]).into_owned();
                let length = header
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                while request.len() < header_end + length {
                    let n = stream.read(&mut buf).unwrap();
                    assert_ne!(n, 0);
                    request.extend_from_slice(&buf[..n]);
                }
                let first = header.lines().next().unwrap();
                if first.contains("/containers/create") {
                    let body: serde_json::Value =
                        serde_json::from_slice(&request[header_end..header_end + length]).unwrap();
                    let args = body["Cmd"].as_array().unwrap();
                    if let Some(index) = args.iter().position(|v| v == "--output-image-file") {
                        let format = args
                            .iter()
                            .position(|v| v == "--output-image-format")
                            .unwrap();
                        assert_eq!(args[format + 1], "baremetal-image");
                        let path = args[index + 1]
                            .as_str()
                            .unwrap()
                            .strip_prefix("/host")
                            .unwrap();
                        fs::write(path, b"fake image").unwrap();
                    }
                }
                if first.contains("/attach?") {
                    stream
                        .write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n")
                        .unwrap();
                    continue;
                }
                let body = if first.contains("/version") {
                    "{}"
                } else if first.contains("/containers/create") {
                    r#"{"Id":"fake","Warnings":[]}"#
                } else if first.contains("/wait?") {
                    r#"{"StatusCode":0}"#
                } else {
                    "{}"
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        Self {
            host,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for FakeEngine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

#[test]
fn baremetal_convert_publishes_to_default_cosi_destination() {
    let engine = FakeEngine::new();
    let (tmp, input) = workspace_with_input();
    convert_in(tmp.path())
        .args(["--host", &engine.host, "convert"])
        .arg(&input)
        .args(["--to", "baremetal-image"])
        .assert()
        .success();
    assert!(
        input.with_extension("cosi").exists(),
        "expected disk.cosi; disk.raw exists: {}",
        input.with_extension("raw").exists()
    );
    assert_eq!(
        fs::read(input.with_extension("cosi")).unwrap(),
        b"fake image"
    );
    assert!(!input.with_extension("raw").exists());
}

#[test]
fn baremetal_convert_publishes_to_exact_explicit_destination() {
    let engine = FakeEngine::new();
    let (tmp, input) = workspace_with_input();
    let destination = tmp.path().join("imgs/chosen.custom");
    convert_in(tmp.path())
        .args(["--host", &engine.host, "convert"])
        .arg(&input)
        .args(["--to", "baremetal-image", "-o"])
        .arg(&destination)
        .assert()
        .success();
    assert_eq!(fs::read(&destination).unwrap(), b"fake image");
    assert!(!destination.with_extension("raw").exists());
    assert!(!destination.with_extension("cosi").exists());
}

#[test]
fn dry_run_renders_the_convert_invocation() {
    let (tmp, input) = workspace_with_input();
    convert_in(tmp.path())
        .args([
            "convert",
            input.to_str().unwrap(),
            "--to",
            "raw",
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("convert")
                .and(predicate::str::contains("--image-file"))
                .and(predicate::str::contains("--output-image-format"))
                .and(predicate::str::contains("--output-image-file")),
        );
}

#[test]
fn dry_run_baremetal_image_uses_cosi_default() {
    let (tmp, input) = workspace_with_input();
    convert_in(tmp.path())
        .args([
            "convert",
            input.to_str().unwrap(),
            "--to",
            "baremetal-image",
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("--output-image-format baremetal-image").and(
                predicate::str::is_match(r"--output-image-file \S*/disk\.cosi(?:\s|$)").unwrap(),
            ),
        );
}

#[test]
fn dry_run_baremetal_image_honors_explicit_output_stem() {
    let (tmp, input) = workspace_with_input();
    let destination = tmp.path().join("imgs/chosen.custom");
    convert_in(tmp.path())
        .args([
            "convert",
            input.to_str().unwrap(),
            "--to",
            "baremetal-image",
            "-o",
            destination.to_str().unwrap(),
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("--output-image-format baremetal-image").and(
                predicate::str::is_match(r"--output-image-file \S*/chosen\.cosi(?:\s|$)").unwrap(),
            ),
        );
}

#[test]
fn dry_run_honors_arch_and_container_overrides() {
    let (tmp, input) = workspace_with_input();
    convert_in(tmp.path())
        .args([
            "convert",
            input.to_str().unwrap(),
            "--to",
            "vhd-fixed",
            "--arch",
            "arm64",
            "--container",
            "example.test/ic:pinned",
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("--platform linux/arm64")
                .and(predicate::str::contains("example.test/ic:pinned"))
                .and(predicate::str::contains("--output-image-format vhd-fixed")),
        );
}

#[test]
fn an_unsupported_format_is_rejected() {
    let (tmp, input) = workspace_with_input();
    convert_in(tmp.path())
        .args([
            "convert",
            input.to_str().unwrap(),
            "--to",
            "iso",
            "--dry-run",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not a convert-supported format"));
}

#[test]
fn a_missing_input_is_a_clear_error() {
    let tmp = TempDir::new().unwrap();
    convert_in(tmp.path())
        .args(["convert", "does/not/exist.vhdx", "--to", "raw", "--dry-run"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not exist"));
}

#[test]
fn dry_run_uses_container_internal_build_dir_by_default() {
    // Regression: convert must NOT default `--build-dir` to a host temp dir. A host build-dir is
    // bound read-write and subject to the separate-device guard, so a `/tmp`-based default fails on
    // every system where the temp dir shares a device with `/` (CI runners, many dev machines). With
    // no `--build-dir-base`, IC uses its container-internal `/tmp` — rendered as a bare `--build-dir
    // /tmp`, never a translated `/host/...` path. `TMPDIR` points at the working dir to simulate a
    // runner where the system temp dir is on the root filesystem.
    let (tmp, input) = workspace_with_input();
    convert_in(tmp.path())
        .env("TMPDIR", tmp.path())
        .args([
            "convert",
            input.to_str().unwrap(),
            "--to",
            "raw",
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("--build-dir /tmp")
                .and(predicate::str::contains("--build-dir /host").not()),
        );
}

#[test]
fn dry_run_honors_an_explicit_build_dir_base() {
    // An explicit `--build-dir-base` on a separate-device scratch (tmpfs `/dev/shm`) is honored and
    // passes the guard, rendered as a translated `/host/...` build-dir. Skips where `/dev/shm` is
    // missing or shares a device with `/` (then the guard would correctly reject it).
    use std::os::unix::fs::MetadataExt;
    let shm = Path::new("/dev/shm");
    match (fs::metadata("/"), fs::metadata(shm)) {
        (Ok(root), Ok(scratch)) if root.dev() != scratch.dev() => {}
        _ => return,
    }
    let (tmp, input) = workspace_with_input();
    let base = shm.join(format!("tailor-convert-it-{}", std::process::id()));
    convert_in(tmp.path())
        .args([
            "convert",
            input.to_str().unwrap(),
            "--to",
            "raw",
            "--build-dir-base",
            base.to_str().unwrap(),
            "--dry-run",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("--build-dir /host"));
}

#[test]
fn convert_needs_no_workspace() {
    // No `tailor.yaml` anywhere: convert must still work (unlike the workspace verbs).
    let (tmp, input) = workspace_with_input();
    assert!(!tmp.path().join("tailor.yaml").exists());
    convert_in(tmp.path())
        .args([
            "convert",
            input.to_str().unwrap(),
            "--to",
            "qcow2",
            "--dry-run",
        ])
        .assert()
        .success();
}
