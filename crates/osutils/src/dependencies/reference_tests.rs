use super::*;

#[test]
fn test_reference_cat_stdin_nonempty() {
    let output = Dependency::Cat
        .cmd()
        .with_stdin(b"hello from stdin".to_vec())
        .output_and_check()
        .unwrap();
    assert_eq!(output, "hello from stdin");
}

#[test]
fn test_reference_cat_stdin_empty() {
    let output = Dependency::Cat
        .cmd()
        .with_stdin(Vec::<u8>::new())
        .output_and_check()
        .unwrap();
    assert_eq!(output, "");
}

#[test]
fn test_reference_stdin_replaces_data() {
    let output = Dependency::Cat
        .cmd()
        .with_stdin(b"first".to_vec())
        .with_stdin(b"second".to_vec())
        .output_and_check()
        .unwrap();
    assert_eq!(output, "second");
}

#[test]
fn test_reference_mutable_stdin_replaces_data() {
    let mut command = Dependency::Cat.cmd();
    command.stdin(b"first".to_vec());
    assert_eq!(command.render_command(), "cat (with stdin)");
    command.stdin(b"second".to_vec());
    let output = command.output_and_check().unwrap();
    assert_eq!(output, "second");
}

#[test]
fn test_reference_false_stdin_execution_failed() {
    let output = Dependency::False
        .cmd()
        .with_stdin(b"false stdin".to_vec())
        .output()
        .unwrap();

    assert!(matches!(
        *output.check().unwrap_err(),
        DependencyError::ExecutionFailed { .. }
    ));
}

#[test]
fn test_reference_render_stdin_and_redaction() {
    let cat = Dependency::Cat.cmd();
    assert_eq!(cat.render_command(), "cat");

    let cat = cat.with_stdin(b"distinctive cat payload".to_vec());
    assert_eq!(cat.render_command(), "cat (with stdin)");
    assert!(!cat.render_command().contains("distinctive"));

    let echo = Dependency::Echo
        .cmd()
        .with_arg("-n")
        .with_stdin(b"distinctive echo payload".to_vec());
    assert_eq!(echo.render_command(), "echo -n (with stdin)");
    assert!(!echo.render_command().contains("distinctive"));

    let payload = "DISTINCTIVE-STDIN-PAYLOAD-339";
    let error = Dependency::False
        .cmd()
        .with_stdin(payload.as_bytes().to_vec())
        .output()
        .unwrap()
        .check()
        .unwrap_err();
    let rendered = match error.as_ref() {
        DependencyError::ExecutionFailed {
            rendered_command, ..
        } => rendered_command.as_str(),
        other => panic!("unexpected error: {other:?}"),
    };
    assert_eq!(rendered, "false (with stdin)");
    assert!(!rendered.contains(payload));
    assert!(!error.to_string().contains(payload));
    assert!(error.to_string().contains("(with stdin)"));
}

#[test]
fn test_reference_all_execution_entry_points_with_stdin() {
    Dependency::Cat
        .cmd()
        .with_stdin(b"run".to_vec())
        .run_and_check()
        .unwrap();

    let output = Dependency::Cat
        .cmd()
        .with_stdin(b"output".to_vec())
        .output()
        .unwrap();
    assert_eq!(output.output(), "output");

    let checked = Dependency::Cat
        .cmd()
        .with_stdin(b"checked".to_vec())
        .output_and_check()
        .unwrap();
    assert_eq!(checked, "checked");

    let raw = Dependency::Cat
        .cmd()
        .with_stdin(b"raw".to_vec())
        .raw_output_and_check()
        .unwrap();
    assert_eq!(raw.stdout, b"raw");
}

#[test]
fn test_reference_stdin_large_payload_no_deadlock() {
    let payload = vec![b'x'; 2 * 1024 * 1024];
    let output = Dependency::Cat
        .cmd()
        .with_stdin(payload.clone())
        .output_and_check()
        .unwrap();
    assert_eq!(output.len(), payload.len());
    assert!(output.bytes().all(|byte| byte == b'x'));
}

#[test]
fn test_reference_false_large_payload_execution_failed() {
    let payload = vec![b'x'; 1024 * 1024];
    let output = Dependency::False
        .cmd()
        .with_stdin(payload)
        .output()
        .unwrap();

    assert!(!output.success());
    let error = output.check().unwrap_err();
    assert!(matches!(
        *error,
        DependencyError::ExecutionFailed {
            rendered_command,
            ..
        } if rendered_command == "false (with stdin)"
    ));
}
