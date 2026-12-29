use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::process::ExitStatusExt,
    path::PathBuf,
    process::{Command as StdCommand, Output, Stdio},
    thread,
};

use log::trace;
use strum_macros::IntoStaticStr;

use trident_api::error::{
    ExecutionEnvironmentMisconfigurationError, ServicingError, TridentError, TridentResultExt,
};

fn trace_output_report(
    stdin_configured: bool,
    output_report: impl FnOnce() -> String,
) -> Option<String> {
    if !log::log_enabled!(log::Level::Trace) {
        return None;
    }

    Some(if stdin_configured {
        "(output omitted: command configured with stdin)".to_owned()
    } else {
        output_report()
    })
}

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
    False,
    #[cfg(test)]
    Cat,
    #[cfg(test)]
    Sh,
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
            #[cfg(test)]
            inject_stdin_write_error: false,
        }
    }
}

pub struct Command {
    dependency: Dependency,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    stdin: Option<Vec<u8>>,
    #[cfg(test)]
    inject_stdin_write_error: bool,
}

impl Command {
    pub fn stdin(&mut self, stdin: impl Into<Vec<u8>>) -> &mut Self {
        self.stdin = Some(stdin.into());
        self
    }

    pub fn with_stdin(mut self, stdin: impl Into<Vec<u8>>) -> Self {
        self.stdin(stdin);
        self
    }

    pub fn arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn with_arg<S: AsRef<OsStr>>(mut self, arg: S) -> Self {
        self.arg(arg);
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
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        if self.stdin.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        let rendered_command = self.render_command();
        trace!("Executing '{rendered_command}'");
        let mut child = cmd
            .spawn()
            .map_err(|inner| DependencyError::CouldNotExecute {
                dependency: self.dependency,
                inner,
            })?;
        let stdin_writer = self.stdin.as_ref().map(|stdin| {
            let mut child_stdin = child
                .stdin
                .take()
                .expect("stdin is piped when stdin data is configured");
            let stdin = stdin.clone();
            #[cfg(test)]
            let inject_error = self.inject_stdin_write_error;
            thread::spawn(move || {
                #[cfg(test)]
                if inject_error {
                    return Err(io::Error::other("injected stdin write failure"));
                }
                child_stdin.write_all(&stdin)
            })
        });
        let output =
            child
                .wait_with_output()
                .map_err(|inner| DependencyError::CouldNotExecute {
                    dependency: self.dependency,
                    inner,
                })?;
        if let Some(stdin_writer) = stdin_writer {
            match stdin_writer.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) if error.kind() == io::ErrorKind::BrokenPipe => {}
                Ok(Err(inner)) => {
                    return Err(Box::new(DependencyError::CouldNotExecute {
                        dependency: self.dependency,
                        inner,
                    }));
                }
                Err(_) => {
                    return Err(Box::new(DependencyError::CouldNotExecute {
                        dependency: self.dependency,
                        inner: io::Error::other("stdin writer thread panicked"),
                    }));
                }
            }
        }
        let output = CommandOutput {
            rendered_command: rendered_command.clone(),
            dependency: self.dependency,
            inner: output,
        };
        if let Some(output_report) =
            trace_output_report(self.stdin.is_some(), || output.output_report())
        {
            trace!(
                "Executed '{rendered_command}': {}. Report:\n{}",
                output.explain_exit(),
                output_report,
            );
        }
        Ok(output)
    }
}

#[derive(Debug)]
pub struct CommandOutput {
    rendered_command: String,
    dependency: Dependency,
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
        #[cfg(test)]
        tests::record_output_report_call();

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

        Err(Box::new(DependencyError::ExecutionFailed {
            dependency: self.dependency,
            rendered_command: self.rendered_command.clone(),
            code: self.code(),
            signal: self.signal(),
            stdout: self.output(),
            stderr: self.error_output(),
            explanation: self.explain_exit(),
            output: match self.output_report() {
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
    use std::{
        cell::{Cell, RefCell},
        sync::OnceLock,
    };

    struct TraceCapturingLogger;

    impl log::Log for TraceCapturingLogger {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Trace && TRACE_LOGS_ENABLED.with(Cell::get)
        }

        fn log(&self, record: &log::Record<'_>) {
            if CAPTURE_TRACE_LOGS.with(Cell::get) {
                TRACE_LOG_MESSAGES.with(|messages| {
                    messages.borrow_mut().push(format!("{}", record.args()));
                });
            }
        }

        fn flush(&self) {}
    }

    static TRACE_LOGGER: TraceCapturingLogger = TraceCapturingLogger;
    static TRACE_LOGGER_INIT: OnceLock<()> = OnceLock::new();

    thread_local! {
        static CAPTURE_TRACE_LOGS: Cell<bool> = const { Cell::new(false) };
        static TRACE_LOGS_ENABLED: Cell<bool> = const { Cell::new(true) };
        static TRACE_LOG_MESSAGES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        static OUTPUT_REPORT_CALLS: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn record_output_report_call() {
        OUTPUT_REPORT_CALLS.with(|calls| calls.set(calls.get() + 1));
    }

    fn ensure_test_trace_logger() {
        TRACE_LOGGER_INIT.get_or_init(|| {
            log::set_logger(&TRACE_LOGGER).expect("install test trace logger");
            log::set_max_level(log::LevelFilter::Trace);
        });
    }

    fn capture_trace_logs<T>(run: impl FnOnce() -> T) -> (T, Vec<String>) {
        ensure_test_trace_logger();
        TRACE_LOG_MESSAGES.with(|messages| messages.borrow_mut().clear());
        CAPTURE_TRACE_LOGS.with(|capture| capture.set(true));
        let result = run();
        CAPTURE_TRACE_LOGS.with(|capture| capture.set(false));
        let messages = TRACE_LOG_MESSAGES.with(|messages| messages.borrow().clone());
        (result, messages)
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
    fn stdin_is_fed_to_each_execution_form() {
        let payload = b"input payload".to_vec();

        let mut command = Dependency::Sh.cmd();
        command.args([
            "-c",
            "IFS= read -r line; [ \"$line\" = \"$EXPECTED_INPUT\" ]",
        ]);
        command.env("EXPECTED_INPUT", "input payload");
        command.stdin(b"input payload\n".to_vec());
        command.run_and_check().unwrap();
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(payload.clone())
                .output_and_check()
                .unwrap(),
            "input payload"
        );
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(payload.clone())
                .raw_output_and_check()
                .unwrap()
                .stdout,
            payload
        );
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(b"input payload".to_vec())
                .output()
                .unwrap()
                .output(),
            "input payload"
        );
    }

    #[test]
    fn stdin_replaces_previous_input_and_empty_input_is_piped() {
        let mut command = Dependency::Cat.cmd();
        command.stdin(b"first".to_vec()).stdin(b"second".to_vec());
        assert_eq!(command.output().unwrap().output(), "second");

        let output = Dependency::Cat
            .cmd()
            .with_stdin(b"first".to_vec())
            .with_stdin(Vec::new())
            .output()
            .unwrap();
        assert_eq!(output.output(), "");
        assert_eq!(output.rendered_command, "cat (with stdin)");
    }

    #[test]
    fn stdin_rendering_never_includes_payload() {
        let command = Dependency::Cat
            .cmd()
            .with_arg("fixed arg")
            .with_stdin("sensitive payload");
        let rendered = command.render_command();
        assert_eq!(rendered, "cat 'fixed arg' (with stdin)");
        assert!(!rendered.contains("sensitive payload"));

        assert_eq!(Dependency::Cat.cmd().render_command(), "cat");
    }

    #[test]
    fn stdin_trace_logs_do_not_include_echoed_payload() {
        let secret = "secret echoed payload";
        let (output, messages) =
            capture_trace_logs(|| Dependency::Cat.cmd().with_stdin(secret).output().unwrap());
        assert_eq!(output.output(), secret);
        let trace = messages.join("\n");
        assert!(trace.contains("output omitted: command configured with stdin"));
        assert!(!trace.contains(secret));
    }

    #[test]
    fn no_stdin_command_keeps_output_report_lazy_when_trace_is_disabled() {
        ensure_test_trace_logger();
        OUTPUT_REPORT_CALLS.with(|calls| calls.set(0));
        TRACE_LOGS_ENABLED.with(|enabled| enabled.set(false));
        let output = Dependency::Echo
            .cmd()
            .arg("disabled trace output")
            .output()
            .unwrap();
        TRACE_LOGS_ENABLED.with(|enabled| enabled.set(true));

        assert_eq!(output.output(), "disabled trace output\n");
        assert_eq!(OUTPUT_REPORT_CALLS.with(Cell::get), 0);
    }

    #[test]
    fn no_stdin_command_logs_captured_output_when_trace_is_enabled() {
        OUTPUT_REPORT_CALLS.with(|calls| calls.set(0));
        let (output, messages) = capture_trace_logs(|| {
            Dependency::Echo
                .cmd()
                .arg("captured no-stdin output")
                .output()
                .unwrap()
        });

        assert_eq!(output.output(), "captured no-stdin output\n");
        assert_eq!(OUTPUT_REPORT_CALLS.with(Cell::get), 1);
        let trace = messages.join("\n");
        assert!(trace.contains("stdout:\ncaptured no-stdin output\n"));
        assert!(!trace.contains("output omitted: command configured with stdin"));
    }

    #[test]
    fn stdin_failure_reports_status_and_captured_output_without_payload() {
        let mut command = Dependency::Sh.cmd();
        command.args([
                "-c",
                "IFS= read -r line; [ \"$line\" = \"$EXPECTED_INPUT\" ] || exit 24; printf 'recognizable stdout'; printf 'recognizable stderr' >&2; exit 23",
            ]);
        command.env("EXPECTED_INPUT", "secret input");
        let output = command
            .with_stdin(b"secret input\n".to_vec())
            .output()
            .unwrap();

        match *output.check().unwrap_err() {
            DependencyError::ExecutionFailed {
                rendered_command,
                code,
                stdout,
                stderr,
                ..
            } => {
                assert_eq!(code, Some(23));
                assert_eq!(stdout, "recognizable stdout");
                assert_eq!(stderr, "recognizable stderr");
                assert!(rendered_command.ends_with(" (with stdin)"));
                assert!(!rendered_command.contains("secret input"));
            }
            error => panic!("expected execution failure, got {error:?}"),
        }
    }

    #[test]
    fn non_broken_pipe_stdin_error_wins_after_child_completion() {
        let marker = std::env::temp_dir().join(format!(
            "trident-osutils-stdin-error-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);

        let mut command = Dependency::Sh.cmd();
        command.args([
            "-c",
            "sleep 0.2; printf completed > \"$TEST_MARKER\"; printf child-stdout; printf child-stderr >&2; exit 23",
        ]);
        command.env("TEST_MARKER", marker.to_str().unwrap());
        command.stdin(b"ignored by injected writer".to_vec());
        command.inject_stdin_write_error = true;

        let error = command.output().unwrap_err();
        assert!(matches!(
            *error,
            DependencyError::CouldNotExecute { ref inner, .. }
                if inner.to_string() == "injected stdin write failure"
        ));
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "completed");
        std::fs::remove_file(marker).unwrap();
    }

    #[test]
    fn stdin_and_output_larger_than_pipe_buffers_do_not_deadlock() {
        let payload = vec![b'x'; 2 * 1024 * 1024];
        let output = Dependency::Cat
            .cmd()
            .with_stdin(payload.clone())
            .raw_output_and_check()
            .unwrap();
        assert_eq!(output.stdout, payload);

        // Emit more than a pipe buffer before reading stdin. The parent must
        // drain stdout while its writer thread is still feeding the child.
        let mut command = Dependency::Sh.cmd();
        command.args(["-c", "head -c 131072 /dev/zero; cat >/dev/null"]);
        let output = command
            .with_stdin(vec![b'y'; 2 * 1024 * 1024])
            .raw_output_and_check()
            .unwrap();
        assert_eq!(output.stdout.len(), 131072);
        assert!(output.stdout.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn early_child_exit_status_is_authoritative_for_large_stdin() {
        let payload = vec![b'z'; 8 * 1024 * 1024];
        let mut command = Dependency::Sh.cmd();
        command.args(["-c", "exit 0"]);
        let succeeded = command.with_stdin(payload.clone()).output().unwrap();
        assert!(succeeded.success());
        assert_eq!(succeeded.code(), Some(0));

        let mut command = Dependency::Sh.cmd();
        command.args(["-c", "exit 29"]);
        let failed = command.with_stdin(payload).output().unwrap();
        assert!(matches!(
            *failed.check().unwrap_err(),
            DependencyError::ExecutionFailed { code: Some(29), .. }
        ));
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
}
