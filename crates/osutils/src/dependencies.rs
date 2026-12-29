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
    Sh,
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
            sensitive_output: false,
        }
    }
}

pub struct Command {
    dependency: Dependency,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    stdin: Option<Vec<u8>>,
    sensitive_output: bool,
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

    /// Sets the bytes to send to stdin, replacing any previously configured input.
    ///
    /// Configuring empty input still closes stdin immediately, signaling EOF. The rendered
    /// command includes only ` (with stdin)`, not these bytes. Configured stdin suppresses the
    /// captured-output TRACE, but `CommandOutput` still retains raw child output. Failure output
    /// is censored only when [`with_sensitive_output`](Self::with_sensitive_output) is enabled;
    /// otherwise it may contain echoed input.
    pub fn stdin(&mut self, data: impl Into<Vec<u8>>) -> &mut Self {
        self.stdin = Some(data.into());
        self
    }

    /// Sets the bytes to send to stdin, replacing any previously configured input.
    ///
    /// Configuring empty input still closes stdin immediately, signaling EOF. The rendered
    /// command includes only ` (with stdin)`, not these bytes. Configured stdin suppresses the
    /// captured-output TRACE, but `CommandOutput` still retains raw child output. Failure output
    /// is censored only when [`with_sensitive_output`](Self::with_sensitive_output) is enabled;
    /// otherwise it may contain echoed input.
    pub fn with_stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin(data);
        self
    }

    /// Marks captured output as sensitive.
    ///
    /// The post-execution TRACE retains the command and exit status but omits the captured
    /// stdout/stderr report. If the command fails, its `ExecutionFailed` output fields are
    /// replaced with `[redacted]`; raw bytes remain available through `CommandOutput::output`
    /// and `CommandOutput::output_report`, and successful output is unchanged. Commands
    /// configured with stdin also suppress the captured-output TRACE, but require this opt-in
    /// to censor failure output.
    pub fn with_sensitive_output(mut self) -> Self {
        self.sensitive_output = true;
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
        let mut rendered_command = if self.args.is_empty() {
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
            rendered_command.push_str(" (with stdin)");
        }
        rendered_command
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
            let mut child_stdin = child.stdin.take().expect("piped stdin must be available");
            let stdin_data = stdin_data.clone();
            let stdin_writer = std::thread::spawn(move || {
                let result = child_stdin.write_all(&stdin_data);
                drop(child_stdin);
                result
            });
            let output =
                child
                    .wait_with_output()
                    .map_err(|inner| DependencyError::CouldNotExecute {
                        dependency: self.dependency,
                        inner,
                    })?;
            let stdin_result = stdin_writer
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("stdin writer thread panicked")));
            if let Err(inner) = stdin_result {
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
            sensitive_output: self.sensitive_output,
            inner: output,
        };
        if self.stdin.is_some() || self.sensitive_output {
            trace!("Executed '{rendered_command}': {}.", output.explain_exit(),);
        } else {
            trace!(
                "Executed '{rendered_command}': {}. Report:\n{}",
                output.explain_exit(),
                output.output_report(),
            );
        }
        Ok(output)
    }
}

#[derive(Debug)]
pub struct CommandOutput {
    rendered_command: String,
    dependency: Dependency,
    sensitive_output: bool,
    inner: Output,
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

    /// Gets all available output, useful for reporting or debugging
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

    /// Checks if the process exited successfully, otherwise produces an error
    pub fn check(&self) -> Result<(), Box<DependencyError>> {
        if self.success() {
            return Ok(());
        }

        let (stdout, stderr, output) = if self.sensitive_output {
            (
                "[redacted]".into(),
                "[redacted]".into(),
                "[redacted]".into(),
            )
        } else {
            let output_report = match self.output_report() {
                s if !s.is_empty() => s,
                _ => "(no output collected)".into(),
            };
            (self.output(), self.error_output(), output_report)
        };

        Err(Box::new(DependencyError::ExecutionFailed {
            dependency: self.dependency,
            rendered_command: self.rendered_command.clone(),
            code: self.code(),
            signal: self.signal(),
            stdout,
            stderr,
            explanation: self.explain_exit(),
            output,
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
    use std::sync::{Mutex, OnceLock};

    struct TraceLogger(Mutex<Vec<String>>);

    impl log::Log for TraceLogger {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Trace
        }

        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                self.0.lock().unwrap().push(record.args().to_string());
            }
        }

        fn flush(&self) {}
    }

    fn trace_logs() -> &'static TraceLogger {
        static LOGGER: OnceLock<TraceLogger> = OnceLock::new();
        let logger = LOGGER.get_or_init(|| TraceLogger(Mutex::new(Vec::new())));
        if log::set_logger(logger).is_ok() {
            log::set_max_level(log::LevelFilter::Trace);
        }
        logger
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
    fn test_stdin_empty_and_replacement() {
        let empty_output = Dependency::Cat
            .cmd()
            .with_stdin(Vec::new())
            .output()
            .unwrap();
        assert_eq!(empty_output.output(), "");
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(Vec::new())
                .render_command(),
            "cat (with stdin)"
        );

        let replacement_output = Dependency::Cat
            .cmd()
            .with_stdin(b"original".to_vec())
            .stdin(b"replacement".to_vec())
            .output()
            .unwrap();
        assert_eq!(replacement_output.output(), "replacement");
    }

    #[test]
    fn test_stdin_is_sent_by_every_execution_method() {
        let input = vec![b'x'; 4 * 1024 * 1024];

        let output = Dependency::Cat
            .cmd()
            .with_stdin(input.clone())
            .output()
            .unwrap();
        assert_eq!(output.output().as_bytes(), input);
        assert!(output
            .output_report()
            .contains(std::str::from_utf8(&input).unwrap()));

        let output = Dependency::Cat
            .cmd()
            .with_stdin(input.clone())
            .output_and_check()
            .unwrap();
        assert_eq!(output.as_bytes(), input);

        let output = Dependency::Cat
            .cmd()
            .with_stdin(input.clone())
            .raw_output_and_check()
            .unwrap();
        assert_eq!(output.stdout, input);
    }

    #[test]
    fn test_run_and_check_requires_complete_stdin_and_eof() {
        let mut command = Dependency::Sh.cmd();
        command
            .args(["-c", "test \"$(cat)\" = 'complete-input'"])
            .stdin(b"complete-input".to_vec());
        command.run_and_check().unwrap();
    }

    #[test]
    fn test_stdin_drain_precedes_child_input_read() {
        let input = vec![b'x'; 4 * 1024 * 1024];
        let script = "printf '%2097152s' '' | tr ' ' o; \
                      printf '%2097152s' '' | tr ' ' e >&2; \
                      input=$(cat); \
                      case \"$input\" in *[!x]*) exit 1 ;; esac; \
                      test \"${#input}\" -eq 4194304";
        let mut command = Dependency::Sh.cmd();
        command.args(["-c", script]).stdin(input);
        let output = command.output().unwrap();

        assert!(output.success());
        assert_eq!(output.inner.stdout, vec![b'o'; 2 * 1024 * 1024]);
        assert_eq!(output.inner.stderr, vec![b'e'; 2 * 1024 * 1024]);
    }

    #[test]
    fn test_stdin_broken_pipe_preserves_execution_failure() {
        let secret = b"stdin-secret-that-must-not-be-rendered";
        let mut input = secret.to_vec();
        input.resize(4 * 1024 * 1024, b'x');
        let error = Dependency::False
            .cmd()
            .with_stdin(input)
            .output()
            .unwrap()
            .check()
            .unwrap_err();
        assert!(matches!(
            *error,
            DependencyError::ExecutionFailed {
                ref rendered_command,
                code: Some(1),
                ..
            } if rendered_command == "false (with stdin)"
        ));
        assert!(!error
            .to_string()
            .contains(std::str::from_utf8(secret).unwrap()));
    }

    #[test]
    fn test_stdin_rendering_contains_marker_but_not_payload() {
        let payload = b"private-stdin-payload";
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(payload.to_vec())
                .render_command(),
            "cat (with stdin)"
        );
        let mut echo_command = Dependency::Echo.cmd().with_stdin(payload.to_vec());
        echo_command.arg("-n");
        assert_eq!(echo_command.render_command(), "echo -n (with stdin)");
        assert!(!Dependency::False
            .cmd()
            .with_stdin(payload.to_vec())
            .render_command()
            .contains(std::str::from_utf8(payload).unwrap()));
    }

    #[test]
    fn test_sensitive_output_redacts_errors_but_preserves_raw_capture() {
        let mut command = Dependency::Sh.cmd();
        command.args(["-c", "printf \"$OUT\"; printf \"$ERR\" >&2; exit 23"]);
        command
            .env("OUT", "stdout-secret")
            .env("ERR", "stderr-secret");
        let command = command.with_sensitive_output();
        let captured = command.output().unwrap();
        assert_eq!(captured.output(), "stdout-secret");
        assert_eq!(captured.error_output(), "stderr-secret");
        assert!(captured.output_report().contains("stdout-secret"));
        assert!(captured.output_report().contains("stderr-secret"));

        let error = captured.check().unwrap_err();
        match *error {
            DependencyError::ExecutionFailed {
                dependency,
                ref rendered_command,
                code,
                signal,
                ref stdout,
                ref stderr,
                ref explanation,
                ref output,
            } => {
                assert!(matches!(dependency, Dependency::Sh));
                assert!(rendered_command.starts_with("sh -c "));
                assert!(!rendered_command.contains("stdout-secret"));
                assert!(!rendered_command.contains("stderr-secret"));
                assert_eq!(code, Some(23));
                assert_eq!(signal, None);
                assert_eq!(explanation, "exited with status: 23");
                assert_eq!(stdout, "[redacted]");
                assert_eq!(stderr, "[redacted]");
                assert_eq!(output, "[redacted]");
            }
            other => panic!("expected execution failure, got {other:?}"),
        }
        let display = error.to_string();
        assert!(display.contains("[redacted]"));
        assert!(!display.contains("stdout-secret"));
        assert!(!display.contains("stderr-secret"));
    }

    #[test]
    fn test_generic_execution_error_keeps_captured_output() {
        let mut command = Dependency::Sh.cmd();
        command.args(["-c", "printf \"$OUT\"; printf \"$ERR\" >&2; exit 23"]);
        command
            .env("OUT", "stdout-visible")
            .env("ERR", "stderr-visible");
        let error = command.output().unwrap().check().unwrap_err();
        match *error {
            DependencyError::ExecutionFailed {
                code,
                ref stdout,
                ref stderr,
                ref output,
                ..
            } => {
                assert_eq!(code, Some(23));
                assert_eq!(stdout, "stdout-visible");
                assert_eq!(stderr, "stderr-visible");
                assert!(output.contains("stdout-visible"));
                assert!(output.contains("stderr-visible"));
            }
            other => panic!("expected execution failure, got {other:?}"),
        }
    }

    #[test]
    fn test_sensitive_output_trace_suppression_combinations() {
        let logger = trace_logs();
        let cases = [
            ("neither", false, false, true),
            ("stdin-only", true, false, false),
            ("sensitive-only", false, true, false),
            ("both", true, true, false),
        ];

        for (label, with_stdin, sensitive, expect_report) in cases {
            let marker = format!("trace-case-{label}");
            let mut command = if sensitive {
                Dependency::Echo.cmd().with_sensitive_output()
            } else {
                Dependency::Echo.cmd()
            };
            command.arg("-n").arg(&marker);
            if with_stdin {
                command.stdin(b"trace-input".to_vec());
            }
            command.output().unwrap();

            let rendered = if with_stdin {
                format!("echo -n {marker} (with stdin)")
            } else {
                format!("echo -n {marker}")
            };
            let messages: Vec<_> = logger
                .0
                .lock()
                .unwrap()
                .iter()
                .filter(|message| message.contains(&rendered))
                .cloned()
                .collect();
            assert!(
                messages
                    .iter()
                    .any(|message| message.starts_with(&format!("Executing '{rendered}'"))),
                "missing pre-execution trace for {label}: {messages:?}"
            );
            let status = messages
                .iter()
                .find(|message| message.starts_with(&format!("Executed '{rendered}'")))
                .unwrap_or_else(|| panic!("missing status trace for {label}: {messages:?}"));
            assert!(status.contains("exited with status: 0"));
            assert_eq!(
                status.contains("Report:\nstdout:\n"),
                expect_report,
                "captured output trace behavior for {label}: {status:?}"
            );
            if expect_report {
                assert!(status.contains(&format!("stdout:\n{marker}\n")));
            }
        }
    }
}
