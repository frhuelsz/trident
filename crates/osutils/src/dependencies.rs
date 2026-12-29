use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::process::ExitStatusExt,
    path::PathBuf,
    process::{Command as StdCommand, Output, Stdio},
};

use log::trace;
use strum_macros::IntoStaticStr;

use trident_api::error::{
    ExecutionEnvironmentMisconfigurationError, ServicingError, TridentError, TridentResultExt,
};

#[derive(Debug, thiserror::Error)]
pub enum DependencyError {
    #[error("Failed to find dependency '{dependency}': {source}")]
    NotFound {
        dependency: Dependency,
        #[source]
        source: which::Error,
    },

    #[error("Failed to execute dependency '{dependency}': {inner}")]
    CouldNotExecute {
        dependency: Dependency,
        #[source]
        inner: io::Error,
    },

    #[error("Dependency '{dependency}' finished unsuccessfully: {explanation}\nCmdline: {rendered_command}\n{output}")]
    ExecutionFailed {
        dependency: Dependency,
        rendered_command: String,
        code: Option<i32>,
        signal: Option<i32>,
        stdout: String,
        stderr: String,
        explanation: String,
        output: String,
    },
}

impl From<DependencyError> for TridentError {
    #[track_caller]
    fn from(value: DependencyError) -> Self {
        match value {
            DependencyError::NotFound { dependency, source } => TridentError::with_source(
                ExecutionEnvironmentMisconfigurationError::MissingBinary {
                    binary: dependency.name(),
                },
                source.into(),
            ),
            DependencyError::CouldNotExecute { dependency, inner } => TridentError::with_source(
                ServicingError::CommandCouldNotExecute {
                    binary: dependency.name(),
                },
                inner.into(),
            ),
            DependencyError::ExecutionFailed {
                dependency,
                explanation,
                ..
            } => TridentError::new(ServicingError::CommandFailed {
                binary: dependency.name(),
                explanation,
            }),
        }
    }
}

pub trait DependencyResultExt<T> {
    /// Attach a context message to the error.
    fn message(self, context: impl Into<Cow<'static, str>>) -> Result<T, TridentError>;
}

impl<T> DependencyResultExt<T> for Result<T, Box<DependencyError>> {
    #[track_caller]
    fn message(self, context: impl Into<Cow<'static, str>>) -> Result<T, TridentError> {
        let result: Result<T, TridentError> = self.map_err(|e| (*e).into());
        result.message(context)
    }
}

/// Enum of runtime and test dependencies used in the code base.
#[derive(Debug, Clone, Copy, IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
pub enum Dependency {
    Blkid,
    Chown,
    Chpasswd,
    Cryptsetup,
    Dd,
    Df,
    Dracut,
    E2fsck,
    Efivar,
    Efibootmgr,
    Eject,
    Findmnt,
    #[strum(serialize = "grub2-mkconfig")]
    Grub2Mkconfig,
    Id,
    Iptables,
    Journalctl,
    Losetup,
    Lsblk,
    Lsof,
    Mdadm,
    Mkdir,
    Mkfs,
    Mkinitrd,
    Mkswap,
    Mount,
    Mountpoint,
    Netplan,
    Openssl,
    Partx,
    Resize2fs,
    Setfiles,
    Sfdisk,
    Swapoff,
    Swapon,
    Systemctl,
    Useradd,
    Usermod,
    #[strum(serialize = "systemd-confext")]
    SystemdConfext,
    #[strum(serialize = "systemd-cryptenroll")]
    SystemdCryptenroll,
    #[strum(serialize = "systemd-firstboot")]
    SystemdFirstboot,
    #[strum(serialize = "systemd-pcrlock")]
    SystemdPcrlock,
    #[strum(serialize = "systemd-repart")]
    SystemdRepart,
    #[strum(serialize = "systemd-sysext")]
    SystemdSysext,
    Touch,
    #[strum(serialize = "tpm2_clear")]
    Tpm2Clear,
    #[strum(serialize = "tpm2_pcrread")]
    Tpm2Pcrread,
    Tune2fs,
    Udevadm,
    Umount,
    Uname,
    Veritysetup,
    Wipefs,
    // Test dependencies
    #[cfg(test)]
    DoesNotExist,
    #[cfg(test)]
    Echo,
    #[cfg(test)]
    Cat,
    #[cfg(test)]
    False,
}

impl std::fmt::Display for Dependency {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.into())
    }
}

impl Dependency {
    /// Gets the path for a dependency not in $PATH
    fn path_override(&self) -> Option<PathBuf> {
        Some(PathBuf::from(match self {
            Self::Netplan => "/usr/sbin/netplan",
            Self::SystemdPcrlock => "/usr/lib/systemd/systemd-pcrlock",
            _ => return None,
        }))
    }

    /// Gets the name of the dependency
    ///
    /// For example, Dependency::Mdadm => "mdadm"
    pub fn name(&self) -> &'static str {
        self.into()
    }

    /// Checks if the dependency is present in the system
    pub fn exists(&self) -> bool {
        self.path().is_ok()
    }

    /// Gets the path of the dependency
    pub fn path(&self) -> Result<PathBuf, Box<DependencyError>> {
        which::which(match self.path_override() {
            Some(path) => path,
            None => self.name().into(),
        })
        .map_err(|source| {
            Box::new(DependencyError::NotFound {
                dependency: *self,
                source,
            })
        })
    }

    /// Converts the dependency to a new Command instance
    /// (Note this does not create a std::process::Command instance)
    pub fn cmd(&self) -> Command {
        Command {
            dependency: *self,
            args: vec![],
            envs: vec![],
            stdin: None,
            redact_output: false,
        }
    }
}

pub struct Command {
    dependency: Dependency,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    stdin: Option<Vec<u8>>,
    redact_output: bool,
}

impl Command {
    pub fn arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn with_arg<S: AsRef<OsStr>>(mut self, arg: S) -> Self {
        self.arg(arg);
        self
    }

    /// Sets the data to write to the command's standard input.
    ///
    /// Replaces any stdin data previously set on this command.
    pub fn stdin(&mut self, data: impl Into<Vec<u8>>) -> &mut Self {
        self.stdin = Some(data.into());
        self
    }

    /// Sets the data to write to the command's standard input.
    ///
    /// Replaces any stdin data previously set on this command.
    pub fn with_stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin(data);
        self
    }

    /// Redacts stdout and stderr from wrapper traces and failure diagnostics.
    ///
    /// Captured output remains available to callers. Command arguments and
    /// environment variables are not protected by this setting.
    pub fn redact_output(&mut self) -> &mut Self {
        self.redact_output = true;
        self
    }

    /// Enables output redaction for wrapper traces and failure diagnostics.
    pub fn with_redacted_output(mut self) -> Self {
        self.redact_output();
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        for arg in args {
            self.arg(arg.as_ref());
        }
        self
    }

    pub fn env<K, V>(&mut self, key: K, val: V) -> &mut Command
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.envs
            .push((key.as_ref().to_os_string(), val.as_ref().to_os_string()));
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Command
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        for (ref key, ref val) in vars {
            self.envs
                .push((key.as_ref().to_os_string(), val.as_ref().to_os_string()));
        }
        self
    }

    pub fn run_and_check(&self) -> Result<(), Box<DependencyError>> {
        self.output()?.check()
    }

    pub fn output_and_check(&self) -> Result<String, Box<DependencyError>> {
        self.output()?.check_output()
    }

    pub fn raw_output_and_check(&self) -> Result<Output, Box<DependencyError>> {
        self.output()?.check_raw_output()
    }

    fn render_command(&self) -> String {
        let command = if self.args.is_empty() {
            self.dependency.to_string()
        } else {
            format!(
                "{} {}",
                self.dependency,
                self.args
                    .iter()
                    .map(|arg| arg.to_string_lossy())
                    .map(|arg| if arg.contains(' ') {
                        format!("'{arg}'")
                    } else {
                        arg.into()
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        };
        if self.stdin.is_some() {
            format!("{command} (with stdin)")
        } else {
            command
        }
    }

    pub fn output(&self) -> Result<CommandOutput, Box<DependencyError>> {
        let mut cmd = StdCommand::new(self.dependency.path()?);
        cmd.args(&self.args);
        cmd.envs(self.envs.clone());
        let rendered_command = self.render_command();
        trace!("Executing '{rendered_command}'");
        let output = if let Some(stdin_data) = &self.stdin {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd
                .spawn()
                .map_err(|inner| DependencyError::CouldNotExecute {
                    dependency: self.dependency,
                    inner,
                })?;
            let child_stdin = child.stdin.take().expect("stdin was configured as piped");
            let stdin_data = stdin_data.clone();
            let writer = std::thread::spawn(move || {
                let mut child_stdin = child_stdin;
                child_stdin.write_all(&stdin_data)
            });
            let output =
                child
                    .wait_with_output()
                    .map_err(|inner| DependencyError::CouldNotExecute {
                        dependency: self.dependency,
                        inner,
                    })?;
            let write_result = writer
                .join()
                .map_err(|_| DependencyError::CouldNotExecute {
                    dependency: self.dependency,
                    inner: io::Error::other("stdin writer thread panicked"),
                })?;
            if let Err(inner) = write_result {
                if inner.kind() != io::ErrorKind::BrokenPipe {
                    return Err(Box::new(DependencyError::CouldNotExecute {
                        dependency: self.dependency,
                        inner,
                    }));
                }
            }
            output
        } else {
            cmd.output()
                .map_err(|inner| DependencyError::CouldNotExecute {
                    dependency: self.dependency,
                    inner,
                })?
        };
        let output = CommandOutput {
            rendered_command: rendered_command.clone(),
            dependency: self.dependency,
            inner: output,
            redact_output: self.redact_output,
        };
        trace!(
            "Executed '{rendered_command}': {}. Report:\n{}",
            output.explain_exit(),
            output.diagnostic_report(),
        );
        Ok(output)
    }
}

#[derive(Debug)]
pub struct CommandOutput {
    rendered_command: String,
    dependency: Dependency,
    inner: Output,
    redact_output: bool,
}

impl CommandOutput {
    /// Checks if the process exited successfully
    pub fn success(&self) -> bool {
        self.inner.status.success()
    }

    /// Gets the exit code of the process, if it exited normally
    pub fn code(&self) -> Option<i32> {
        self.inner.status.code()
    }

    /// Gets the signal that terminated the process, if it was terminated by a signal
    fn signal(&self) -> Option<i32> {
        self.inner.status.signal()
    }

    /// Gets stderr
    pub fn error_output(&self) -> String {
        String::from_utf8_lossy(&self.inner.stderr).into()
    }

    /// Gets stdout
    pub fn output(&self) -> String {
        String::from_utf8_lossy(&self.inner.stdout).into()
    }

    /// Gets all available output, useful for reporting or debugging.
    ///
    /// This returns captured output even when wrapper diagnostics are redacted.
    pub fn output_report(&self) -> String {
        let stdout = self.output();
        let stderr = self.error_output();

        let mut res = String::with_capacity(stdout.len() + stderr.len() + 20);

        if !stdout.is_empty() {
            res += &format!("stdout:\n{stdout}\n");
        }

        if !stderr.is_empty() {
            if !res.is_empty() {
                res += "\n";
            }
            res += &format!("stderr:\n{stderr}\n");
        }

        res
    }

    fn diagnostic_report(&self) -> String {
        if self.redact_output {
            "(output redacted)".into()
        } else {
            self.output_report()
        }
    }

    /// Checks if the process exited successfully, otherwise produces an error
    pub fn check(&self) -> Result<(), Box<DependencyError>> {
        if self.success() {
            return Ok(());
        }

        Err(Box::new(DependencyError::ExecutionFailed {
            dependency: self.dependency,
            rendered_command: self.rendered_command.clone(),
            code: self.code(),
            signal: self.signal(),
            stdout: if self.redact_output {
                "(redacted)".into()
            } else {
                self.output()
            },
            stderr: if self.redact_output {
                "(redacted)".into()
            } else {
                self.error_output()
            },
            explanation: self.explain_exit(),
            output: match self.diagnostic_report() {
                s if !s.is_empty() => s,
                _ => "(no output collected)".into(),
            },
        }))
    }

    /// Checks if the process exited successfully and returns the output,
    /// otherwise produces an error with the output
    pub fn check_output(&self) -> Result<String, Box<DependencyError>> {
        self.check()?;
        Ok(self.output())
    }

    pub fn check_raw_output(self) -> Result<Output, Box<DependencyError>> {
        self.check()?;
        Ok(self.inner)
    }

    /// Produces a string explaining the exit status of the process
    fn explain_exit(&self) -> String {
        if let Some(code) = self.code() {
            format!("exited with status: {code}")
        } else if let Some(signal) = self.signal() {
            format!("terminated by signal: {signal}")
        } else {
            "exited with unknown status".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, sync::mpsc, thread, time::Duration};

    thread_local! {
        static TRACE_RECORDS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    struct TraceLogger;

    impl log::Log for TraceLogger {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Trace
        }

        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata())
                && record.target() == module_path!().trim_end_matches("::tests")
            {
                TRACE_RECORDS.with(|records| records.borrow_mut().push(record.args().to_string()));
            }
        }

        fn flush(&self) {}
    }

    static TRACE_LOGGER: TraceLogger = TraceLogger;

    fn complete_within<T: Send + 'static>(operation: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(operation());
        });
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("command did not complete within 10 seconds")
    }

    #[test]
    fn test_command() {
        let run_and_check_res = Dependency::Echo.cmd().arg("Hello, world").run_and_check();
        run_and_check_res.unwrap();
        let output_and_check_res = Dependency::Echo
            .cmd()
            .arg("Hello, world")
            .output_and_check();
        assert_eq!(output_and_check_res.unwrap(), "Hello, world\n");

        let raw_output_and_check_res = Dependency::Echo
            .cmd()
            .arg("Hello, world")
            .raw_output_and_check();
        assert_eq!(raw_output_and_check_res.unwrap().stdout, b"Hello, world\n");

        let render_command_res = Dependency::Echo.cmd().arg("Hello, world").render_command();
        assert_eq!(render_command_res, "echo 'Hello, world'");

        let output_res = Dependency::Echo.cmd().arg("Hello, world").output();
        assert_eq!(output_res.unwrap().output(), "Hello, world\n");
    }

    #[test]
    fn test_arg_and_args() {
        let arg = Dependency::Echo.cmd().arg("Hello, world").output();
        let args = Dependency::Echo.cmd().args(["Hello,", "world"]).output();

        let arg_output = arg.unwrap().output();
        let args_output = args.unwrap().output();
        assert_eq!(arg_output, args_output);
        assert_eq!(arg_output, "Hello, world\n");
    }

    #[test]
    fn test_nonexistent_dep() {
        let output = Dependency::DoesNotExist.cmd().output().unwrap_err();
        assert!(matches!(*output, DependencyError::NotFound { .. }));
        assert_eq!(
            output.to_string(),
            "Failed to find dependency 'doesnotexist': cannot find binary path"
        );
    }

    #[test]
    fn test_commandoutput() {
        // This command should succeed
        let output = Dependency::Echo.cmd().arg("Hello, world").output().unwrap();
        assert!(output.success());
        assert_eq!(output.code(), Some(0));
        assert_eq!(output.signal(), None);
        assert_eq!(output.error_output(), "");
        assert_eq!(output.output(), "Hello, world\n");
        assert_eq!(output.output_report(), "stdout:\nHello, world\n\n");
        assert!(matches!(output.check(), Ok(())));
        assert!(matches!(output.check_output(), Ok(s) if s == "Hello, world\n"));
        assert_eq!(output.explain_exit(), "exited with status: 0");

        // This command should fail
        let output = Dependency::False.cmd().output().unwrap();
        assert!(!output.success());
        assert_eq!(output.code(), Some(1));
        assert_eq!(output.signal(), None);
        assert_eq!(output.error_output(), "");
        assert_eq!(output.output(), "");
        assert_eq!(output.output_report(), "");
        assert!(matches!(
            *output.check().unwrap_err(),
            DependencyError::ExecutionFailed { .. }
        ));
        assert!(matches!(
            *output.check_output().unwrap_err(),
            DependencyError::ExecutionFailed { .. }
        ));
        assert_eq!(output.explain_exit(), "exited with status: 1");
    }

    #[test]
    fn test_redacted_output_traces_and_capture() {
        log::set_logger(&TRACE_LOGGER).unwrap();
        let previous_level = log::max_level();
        log::set_max_level(log::LevelFilter::Trace);
        TRACE_RECORDS.with(|records| records.borrow_mut().clear());

        let stdout_secret = "stdout-secret-marker-271";
        let stderr_secret = "stderr-secret-marker-271";
        let mut command = Dependency::Cat.cmd();
        command.stdin(stdout_secret).redact_output();
        assert_eq!(
            command.raw_output_and_check().unwrap().stdout,
            stdout_secret.as_bytes()
        );
        let mut stderr_command = Dependency::Dd.cmd().with_redacted_output();
        stderr_command
            .args(["of=/dev/stderr", "status=none"])
            .stdin(stderr_secret);
        let captured = stderr_command.raw_output_and_check().unwrap();
        assert_eq!(captured.stderr, stderr_secret.as_bytes());
        let mut failure = Dependency::Cat.cmd().with_redacted_output();
        failure
            .args(["-", "/nonexistent-osutils-trace-test-271"])
            .stdin("failure-trace-secret-271");
        assert!(failure.run_and_check().is_err());

        assert_eq!(
            Dependency::Echo
                .cmd()
                .with_redacted_output()
                .output_and_check()
                .unwrap(),
            "\n"
        );

        let normal_secret = "normal-stdin-marker-271";
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(normal_secret)
                .output_and_check()
                .unwrap(),
            normal_secret
        );
        Dependency::Echo
            .cmd()
            .arg("normal-no-stdin-marker-271")
            .run_and_check()
            .unwrap();

        let trace = TRACE_RECORDS.with(|records| records.borrow().join("\n"));
        log::set_max_level(previous_level);
        assert!(trace.contains(
            "Executed 'cat (with stdin)': exited with status: 0. Report:\n(output redacted)"
        ));
        assert!(trace.contains("Executed 'dd of=/dev/stderr status=none (with stdin)': exited with status: 0. Report:\n(output redacted)"));
        assert!(trace.contains("Executed 'cat - /nonexistent-osutils-trace-test-271 (with stdin)': exited with status: 1. Report:\n(output redacted)"));
        assert!(
            trace.contains("Executed 'echo': exited with status: 0. Report:\n(output redacted)")
        );
        assert!(!trace.contains(stdout_secret));
        assert!(!trace.contains(stderr_secret));
        assert!(!trace.contains("failure-trace-secret-271"));
        assert!(!trace.contains("No such file or directory"));
        assert!(trace.contains("stdout:\nnormal-stdin-marker-271"));
        assert!(trace.contains("stdout:\nnormal-no-stdin-marker-271"));
    }

    #[test]
    fn test_redacted_failure_preserves_captured_output() {
        let stdout_secret = "failure-stdout-secret-271";
        let stderr_secret = "failure-stderr-secret-271";
        let output = CommandOutput {
            rendered_command: "cat (with stdin)".into(),
            dependency: Dependency::Cat,
            inner: Output {
                status: std::process::ExitStatus::from_raw(1 << 8),
                stdout: stdout_secret.as_bytes().to_vec(),
                stderr: stderr_secret.as_bytes().to_vec(),
            },
            redact_output: true,
        };
        assert_eq!(output.output(), stdout_secret);
        assert_eq!(output.error_output(), stderr_secret);
        assert!(output.output_report().contains(stderr_secret));
        let error = output.check().unwrap_err();
        let display = error.to_string();
        let debug = format!("{error:?}");
        assert!(!display.contains(stdout_secret) && !display.contains(stderr_secret));
        assert!(!debug.contains(stdout_secret) && !debug.contains(stderr_secret));
        match *error {
            DependencyError::ExecutionFailed {
                rendered_command,
                code,
                signal,
                stdout,
                stderr,
                explanation,
                output,
                ..
            } => {
                assert_eq!(rendered_command, "cat (with stdin)");
                assert_eq!(code, Some(1));
                assert_eq!(signal, None);
                assert_eq!(stdout, "(redacted)");
                assert_eq!(stderr, "(redacted)");
                assert_eq!(explanation, "exited with status: 1");
                assert_eq!(output, "(output redacted)");
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(output.inner.stdout, stdout_secret.as_bytes());
        assert_eq!(output.inner.stderr, stderr_secret.as_bytes());
    }

    #[test]
    fn test_stdin_failure_diagnostics_default_and_redacted() {
        let secret = "real-failure-output-marker-271";
        let run = |redact| {
            let mut command = Dependency::Cat.cmd();
            command
                .args(["-", "/nonexistent-osutils-test-271"])
                .stdin(secret);
            if redact {
                command.redact_output();
            }
            command.output().unwrap()
        };
        let normal = run(false);
        let normal_error = normal.check().unwrap_err();
        match *normal_error {
            DependencyError::ExecutionFailed {
                stdout,
                stderr,
                output,
                ..
            } => {
                assert_eq!(stdout, secret);
                assert!(stderr.contains("/nonexistent-osutils-test-271"));
                assert!(output.contains(secret));
                assert!(output.contains(&stderr));
            }
            other => panic!("unexpected error: {other:?}"),
        }
        let redacted = run(true);
        assert_eq!(redacted.output(), secret);
        assert!(redacted
            .error_output()
            .contains("/nonexistent-osutils-test-271"));
        let error = redacted.check().unwrap_err();
        assert!(!format!("{error:?}").contains(secret));
        assert!(matches!(
            *error,
            DependencyError::ExecutionFailed { ref stdout, ref stderr, ref output, .. }
                if stdout == "(redacted)" && stderr == "(redacted)" && output == "(output redacted)"
        ));
    }

    #[test]
    fn test_stdin_methods() {
        let mut run_command = Dependency::Cat.cmd();
        run_command.stdin(b"run stdin".to_vec());
        run_command.run_and_check().unwrap();

        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(b"output stdin".to_vec())
                .output_and_check()
                .unwrap(),
            "output stdin"
        );
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(b"raw stdin".to_vec())
                .raw_output_and_check()
                .unwrap()
                .stdout,
            b"raw stdin"
        );
        let output = Dependency::Cat
            .cmd()
            .with_stdin(b"unchecked stdin".to_vec())
            .output()
            .unwrap();
        assert!(output.success());
        assert_eq!(output.output(), "unchecked stdin");
    }

    #[test]
    fn test_stdin_empty_and_replacement() {
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(Vec::new())
                .output_and_check()
                .unwrap(),
            ""
        );

        let mut command = Dependency::Cat.cmd();
        command.stdin(b"first".to_vec()).stdin(b"second".to_vec());
        assert_eq!(command.output_and_check().unwrap(), "second");
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(b"first".to_vec())
                .with_stdin(b"second".to_vec())
                .output_and_check()
                .unwrap(),
            "second"
        );
    }

    #[test]
    fn test_stdin_failure_uses_exit_status() {
        let output = Dependency::False
            .cmd()
            .with_stdin(b"payload".to_vec())
            .output()
            .unwrap();
        assert!(!output.success());
        assert!(matches!(
            *output.check().unwrap_err(),
            DependencyError::ExecutionFailed { .. }
        ));
        assert!(matches!(
            *Dependency::False
                .cmd()
                .with_stdin(b"payload".to_vec())
                .run_and_check()
                .unwrap_err(),
            DependencyError::ExecutionFailed { .. }
        ));
    }

    #[test]
    fn test_stdin_rendering_does_not_expose_payload() {
        let secret = "unique-stdin-secret-271";
        let without_args = Dependency::Cat.cmd().with_stdin(secret).render_command();
        assert_eq!(without_args, "cat (with stdin)");
        assert!(!without_args.contains(secret));

        let mut with_args_command = Dependency::Echo.cmd();
        with_args_command.arg("-n").stdin(secret);
        let with_args = with_args_command.render_command();
        assert_eq!(with_args, "echo -n (with stdin)");
        assert!(!with_args.contains(secret));
        assert_eq!(Dependency::Cat.cmd().render_command(), "cat");
    }

    #[test]
    fn test_stdin_does_not_deadlock_under_stdout_pressure() {
        let input = vec![b'x'; 1024 * 1024];
        let output = complete_within(move || {
            Dependency::Cat
                .cmd()
                .with_stdin(input)
                .raw_output_and_check()
        })
        .unwrap();
        assert_eq!(output.stdout.len(), 1024 * 1024);
        assert!(output.stderr.is_empty());
    }

    #[test]
    fn test_stdin_does_not_deadlock_under_stderr_pressure() {
        let input = vec![b'x'; 1024 * 1024];
        let output = complete_within(move || {
            let mut command = Dependency::Dd.cmd();
            command.args(["of=/dev/stderr", "status=none"]).stdin(input);
            command.raw_output_and_check()
        })
        .unwrap();
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr.len(), 1024 * 1024);
    }

    #[test]
    fn test_stdin_broken_pipe_does_not_override_exit_status() {
        let input = vec![b'x'; 1024 * 1024];
        let result =
            complete_within(move || Dependency::False.cmd().with_stdin(input).run_and_check());
        assert!(matches!(
            *result.unwrap_err(),
            DependencyError::ExecutionFailed { .. }
        ));
    }

    #[test]
    fn test_stdin_broken_pipe_does_not_override_success_status() {
        let input = vec![b'x'; 1024 * 1024];
        let result = complete_within(move || {
            let mut command = Dependency::Echo.cmd();
            command.arg("-n").stdin(input);
            command.run_and_check()
        });
        assert!(result.is_ok());
    }
}
