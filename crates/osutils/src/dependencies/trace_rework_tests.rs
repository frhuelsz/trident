use std::process::Command as ProcessCommand;
use std::sync::Mutex;

use log::{LevelFilter, Log, Metadata, Record};

use super::*;

const CHILD_MARKER: &str = "TRIDENT_OSUTILS_TRACE_REWORK_CHILD";
const TEST_NAME: &str = "dependencies::trace_rework_tests::test_trace_output_security";
const STDIN_SUCCESS_MARKER: &str = "TRACE-STDIN-SUCCESS-339";
const STDIN_FAILURE_MARKER: &str = "TRACE-STDIN-FAILURE-339";
const EMPTY_MARKER: &str = "TRACE-EMPTY-STDIN-339";
const NO_STDIN_MARKER: &str = "TRACE-NO-STDIN-339";

struct CapturingLogger;

static CAPTURE: Mutex<Vec<String>> = Mutex::new(Vec::new());

impl Log for CapturingLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Trace
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            CAPTURE.lock().unwrap().push(format!("{}", record.args()));
        }
    }

    fn flush(&self) {}
}

static LOGGER: CapturingLogger = CapturingLogger;

fn executed_records() -> Vec<String> {
    CAPTURE
        .lock()
        .unwrap()
        .iter()
        .filter(|record| record.starts_with("Executed '"))
        .cloned()
        .collect()
}

fn assert_no_sensitive_trace_text(records: &[String], sensitive: &[&str]) {
    for record in records {
        for marker in sensitive {
            assert!(
                !record.contains(marker),
                "execution trace leaked sensitive text {marker:?}: {record}"
            );
        }
        assert!(
            !record.contains("Report:\n"),
            "execution trace leaked output report: {record}"
        );
    }
}

#[test]
fn test_trace_output_security() {
    if std::env::var_os(CHILD_MARKER).is_none() {
        let child = ProcessCommand::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_MARKER, "1")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "isolated trace test failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }

    log::set_logger(&LOGGER).unwrap();
    log::set_max_level(LevelFilter::Trace);

    let success = Dependency::Cat
        .cmd()
        .with_stdin(STDIN_SUCCESS_MARKER.as_bytes().to_vec())
        .output()
        .unwrap();
    assert_eq!(success.output(), STDIN_SUCCESS_MARKER);
    assert!(success.success());
    assert_eq!(success.code(), Some(0));

    let mut failure_command = Dependency::Cat.cmd();
    failure_command.args(["-", "/definitely-missing-trace-output-339"]);
    failure_command.stdin(STDIN_FAILURE_MARKER.as_bytes().to_vec());
    let failure = failure_command.output().unwrap();
    assert_eq!(failure.output(), STDIN_FAILURE_MARKER);
    assert!(!failure.success());
    assert_eq!(failure.code(), Some(1));
    let failure_stderr = failure.error_output();
    assert!(!failure_stderr.is_empty());
    let error = failure.check().unwrap_err();
    assert!(matches!(
        *error,
        DependencyError::ExecutionFailed {
            ref stdout,
            ref stderr,
            ..
        } if stdout == STDIN_FAILURE_MARKER && !stderr.is_empty()
    ));

    let empty = Dependency::Cat
        .cmd()
        .with_stdin(Vec::<u8>::new())
        .output()
        .unwrap();
    assert_eq!(empty.output(), "");
    assert!(empty.success());
    assert_eq!(empty.code(), Some(0));

    let no_stdin = Dependency::Echo
        .cmd()
        .arg(NO_STDIN_MARKER)
        .output()
        .unwrap();
    assert_eq!(no_stdin.output(), format!("{NO_STDIN_MARKER}\n"));
    assert!(no_stdin.success());

    let records = executed_records();
    assert_eq!(
        records.len(),
        4,
        "unexpected command trace records: {records:#?}"
    );
    assert_no_sensitive_trace_text(
        &records[..3],
        &[STDIN_SUCCESS_MARKER, STDIN_FAILURE_MARKER, EMPTY_MARKER],
    );

    let success_trace = records
        .iter()
        .find(|record| {
            record.contains("cat (with stdin)") && record.contains("exited with status: 0")
        })
        .expect("missing successful stdin trace");
    assert!(!success_trace.contains(STDIN_SUCCESS_MARKER));

    let failure_trace = records
        .iter()
        .find(|record| {
            record.contains("cat - ")
                && record.contains("(with stdin)")
                && record.contains("exited with status: 1")
        })
        .expect("missing failing stdin trace");
    assert!(!failure_trace.contains(STDIN_FAILURE_MARKER));
    assert!(!failure_trace.contains(&failure_stderr));

    let empty_trace = &records[2];
    assert!(
        empty_trace.contains("Executed 'cat (with stdin)'")
            && empty_trace.contains("exited with status: 0"),
        "empty-stdin trace did not retain its own command and status: {empty_trace}"
    );
    assert!(
        !empty_trace.contains("Report:\n"),
        "empty-stdin trace leaked an output report: {empty_trace}"
    );

    let no_stdin_trace = records
        .iter()
        .find(|record| record.contains(&format!("echo {NO_STDIN_MARKER}")))
        .expect("missing no-stdin trace");
    assert!(
        no_stdin_trace.contains("exited with status: 0. Report:\nstdout:\nTRACE-NO-STDIN-339\n"),
        "no-stdin trace lost its output report: {no_stdin_trace}"
    );
}
