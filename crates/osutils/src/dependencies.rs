use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::unix::process::ExitStatusExt,
    path::PathBuf,
    process::{Command as StdCommand, Output, Stdio},
    sync::mpsc,
    thread,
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
        }
    }
}

pub struct Command {
    dependency: Dependency,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    stdin: Option<Vec<u8>>,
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

    pub fn stdin(&mut self, data: impl Into<Vec<u8>>) -> &mut Self {
        self.stdin = Some(data.into());
        self
    }

    pub fn with_stdin(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.stdin(data);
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
        let output = match &self.stdin {
            Some(data) => self.output_with_stdin(cmd, data)?,
            None => cmd
                .output()
                .map_err(|inner| could_not_execute(self.dependency, inner))?,
        };
        let output = CommandOutput {
            rendered_command: rendered_command.clone(),
            dependency: self.dependency,
            inner: output,
        };
        trace!(
            "Executed '{rendered_command}': {}. Report:\n{}",
            output.explain_exit(),
            output.output_report(),
        );
        Ok(output)
    }

    fn output_with_stdin(
        &self,
        mut cmd: StdCommand,
        data: &[u8],
    ) -> Result<Output, Box<DependencyError>> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|inner| could_not_execute(self.dependency, inner))?;
        let stdin = child.stdin.take().expect("piped stdin was not available");
        let stdout = child.stdout.take().expect("piped stdout was not available");
        let stderr = child.stderr.take().expect("piped stderr was not available");

        thread::scope(|scope| {
            let writer = match thread::Builder::new().spawn_scoped(scope, move || {
                let mut stdin = stdin;
                let _ = stdin.write_all(data);
            }) {
                Ok(writer) => writer,
                Err(inner) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(could_not_execute(self.dependency, inner));
                }
            };

            let (capture_error_tx, capture_error_rx) = mpsc::channel();
            let stdout_error_tx = capture_error_tx.clone();
            let stdout_reader = match thread::Builder::new()
                .spawn_scoped(scope, move || read_child_output(stdout, stdout_error_tx))
            {
                Ok(reader) => reader,
                Err(inner) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = writer.join();
                    return Err(could_not_execute(self.dependency, inner));
                }
            };
            let stderr_reader = match thread::Builder::new()
                .spawn_scoped(scope, move || read_child_output(stderr, capture_error_tx))
            {
                Ok(reader) => reader,
                Err(inner) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = writer.join();
                    let _ = stdout_reader.join();
                    return Err(could_not_execute(self.dependency, inner));
                }
            };

            let mut wait_error = None;
            let status = loop {
                if capture_error_rx.try_recv().is_ok() {
                    let _ = child.kill();
                    let _ = child.wait();
                    wait_error = Some(io::Error::other("failed to capture child output"));
                    break None;
                }
                match child.try_wait() {
                    Ok(Some(status)) => break Some(status),
                    Ok(None) => thread::sleep(std::time::Duration::from_millis(10)),
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        wait_error = Some(error);
                        break None;
                    }
                }
            };

            let writer_result = writer.join();
            writer_result.map_err(|_| {
                could_not_execute(
                    self.dependency,
                    io::Error::other("stdin writer thread panicked"),
                )
            })?;
            let stdout = stdout_reader
                .join()
                .map_err(|_| {
                    could_not_execute(
                        self.dependency,
                        io::Error::other("stdout reader thread panicked"),
                    )
                })?
                .map_err(|inner| could_not_execute(self.dependency, inner))?;
            let stderr = stderr_reader
                .join()
                .map_err(|_| {
                    could_not_execute(
                        self.dependency,
                        io::Error::other("stderr reader thread panicked"),
                    )
                })?
                .map_err(|inner| could_not_execute(self.dependency, inner))?;
            if let Some(inner) = wait_error {
                return Err(could_not_execute(self.dependency, inner));
            }
            Ok(Output {
                status: status.expect("successful wait must return an exit status"),
                stdout,
                stderr,
            })
        })
    }
}

fn read_child_output<R: Read>(mut stream: R, errors: mpsc::Sender<()>) -> io::Result<Vec<u8>> {
    #[cfg(test)]
    if std::env::var_os("TRIDENT_OSUTILS_CAPTURE_ERROR").is_some() {
        let error = io::Error::other("injected child output capture error");
        let _ = errors.send(());
        return Err(error);
    }

    let mut output = Vec::new();
    if let Err(error) = stream.read_to_end(&mut output) {
        let _ = errors.send(());
        return Err(error);
    }
    Ok(output)
}

fn could_not_execute(dependency: Dependency, inner: io::Error) -> Box<DependencyError> {
    Box::new(DependencyError::CouldNotExecute { dependency, inner })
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
        fs,
        os::unix::{fs::PermissionsExt, process::CommandExt},
        process::Child,
        time::{Duration, Instant},
    };

    const HELPER_ENV: &str = "TRIDENT_OSUTILS_STDIN_HELPER";
    const CAPTURE_ERROR_ENV: &str = "TRIDENT_OSUTILS_CAPTURE_ERROR";
    const PIPE_FIXTURE_SIZE: usize = 2 * 1024 * 1024;
    const LARGE_STDIN_SIZE: usize = 8 * 1024 * 1024;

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
    fn test_stdin_execution_entry_points() {
        let output = Dependency::Cat
            .cmd()
            .with_stdin(b"output stdin".to_vec())
            .output()
            .unwrap();
        assert!(output.success());
        assert_eq!(output.output(), "output stdin");

        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(b"checked stdin".to_vec())
                .output_and_check()
                .unwrap(),
            "checked stdin"
        );
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(Vec::new())
                .output_and_check()
                .unwrap(),
            ""
        );
        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(b"first".to_vec())
                .with_stdin(b"second".to_vec())
                .output_and_check()
                .unwrap(),
            "second"
        );

        let mut command = Dependency::Cat.cmd();
        command.stdin(b"first".to_vec());
        command = command.with_stdin(b"second".to_vec());
        assert_eq!(command.output_and_check().unwrap(), "second");

        let raw_output = Dependency::Cat
            .cmd()
            .with_stdin(b"raw stdin".to_vec())
            .raw_output_and_check()
            .unwrap();
        assert_eq!(raw_output.stdout, b"raw stdin");
        assert!(raw_output.stderr.is_empty());
    }

    #[test]
    fn test_stdin_failure_and_rendering_do_not_expose_payload() {
        let secret = b"secret stdin payload";
        let output = Dependency::False
            .cmd()
            .with_stdin(secret.to_vec())
            .output()
            .unwrap();
        let error = output.check().unwrap_err();
        let rendered = match &*error {
            DependencyError::ExecutionFailed {
                rendered_command, ..
            } => rendered_command,
            other => panic!("expected execution failure, got {other:?}"),
        };
        assert_eq!(rendered, "false (with stdin)");
        assert!(!rendered.contains(std::str::from_utf8(secret).unwrap()));
        assert!(!error
            .to_string()
            .contains(std::str::from_utf8(secret).unwrap()));

        assert_eq!(
            Dependency::Cat
                .cmd()
                .with_stdin(secret.to_vec())
                .render_command(),
            "cat (with stdin)"
        );
        assert_eq!(
            Dependency::Echo
                .cmd()
                .with_arg("-n")
                .with_stdin(secret.to_vec())
                .render_command(),
            "echo -n (with stdin)"
        );

        let error = Dependency::False
            .cmd()
            .with_stdin(secret.to_vec())
            .output_and_check()
            .unwrap_err();
        assert!(matches!(
            *error,
            DependencyError::ExecutionFailed { code: Some(1), .. }
        ));
    }

    #[test]
    fn test_could_not_execute_mapping() {
        let error = could_not_execute(Dependency::Cat, io::Error::other("capture failed"));
        assert!(matches!(
            *error,
            DependencyError::CouldNotExecute {
                dependency: Dependency::Cat,
                ..
            }
        ));
    }

    #[test]
    fn test_bounded_deadlock_subprocess() {
        run_bounded_helper("bounded_deadlock_helper", "deadlock");
    }

    #[test]
    fn bounded_deadlock_helper() {
        if std::env::var(HELPER_ENV).as_deref() != Ok("deadlock") {
            return;
        }

        let temp_dir = tempfile::tempdir().unwrap();
        let real_cat = Dependency::Cat.path().unwrap();
        let fixture = temp_dir.path().join("cat");
        let script = format!(
            "#!/bin/sh\n\
             head -c {PIPE_FIXTURE_SIZE} /dev/zero | tr '\\000' O\n\
             head -c {PIPE_FIXTURE_SIZE} /dev/zero | tr '\\000' E >&2\n\
             exec '{}'\n",
            real_cat.display()
        );
        fs::write(&fixture, script).unwrap();
        fs::set_permissions(&fixture, fs::Permissions::from_mode(0o755)).unwrap();

        let inherited_path = std::env::var_os("PATH").unwrap_or_default();
        let fixture_path = std::env::join_paths(
            std::iter::once(temp_dir.path().to_path_buf())
                .chain(std::env::split_paths(&inherited_path)),
        )
        .unwrap();
        std::env::set_var("PATH", fixture_path);

        let input = vec![b'I'; LARGE_STDIN_SIZE];
        let output = Dependency::Cat
            .cmd()
            .with_stdin(input.clone())
            .raw_output_and_check()
            .unwrap();
        assert_eq!(output.stdout.len(), PIPE_FIXTURE_SIZE + input.len());
        assert!(output.stdout[..PIPE_FIXTURE_SIZE]
            .iter()
            .all(|byte| *byte == b'O'));
        assert_eq!(&output.stdout[PIPE_FIXTURE_SIZE..], input);
        assert_eq!(output.stderr.len(), PIPE_FIXTURE_SIZE);
        assert!(output.stderr.iter().all(|byte| *byte == b'E'));
    }

    #[test]
    fn test_bounded_broken_pipe_subprocess() {
        run_bounded_helper("bounded_broken_pipe_helper", "broken-pipe");
    }

    #[test]
    fn test_bounded_capture_error_cleanup_subprocess() {
        run_bounded_helper("bounded_capture_error_helper", "capture-error");
    }

    #[test]
    fn test_run_and_check_payload_subprocess() {
        run_bounded_helper("run_and_check_payload_helper", "run-and-check");
    }

    #[test]
    fn bounded_broken_pipe_helper() {
        if std::env::var(HELPER_ENV).as_deref() != Ok("broken-pipe") {
            return;
        }

        let input = vec![b'I'; LARGE_STDIN_SIZE];
        let successful = Dependency::Echo
            .cmd()
            .with_arg("-n")
            .with_arg("completed")
            .with_stdin(input.clone())
            .output()
            .unwrap();
        assert!(successful.success());
        assert_eq!(successful.output(), "completed");

        let failing = Dependency::False.cmd().with_stdin(input).output().unwrap();
        assert!(matches!(
            *failing.check().unwrap_err(),
            DependencyError::ExecutionFailed { code: Some(1), .. }
        ));
    }

    #[test]
    fn bounded_capture_error_helper() {
        if std::env::var(HELPER_ENV).as_deref() != Ok("capture-error") {
            return;
        }

        let temp_dir = tempfile::tempdir().unwrap();
        let fixture = temp_dir.path().join("cat");
        fs::write(&fixture, "#!/bin/sh\nexec sleep 120\n").unwrap();
        fs::set_permissions(&fixture, fs::Permissions::from_mode(0o755)).unwrap();
        let inherited_path = std::env::var_os("PATH").unwrap_or_default();
        let fixture_path = std::env::join_paths(
            std::iter::once(temp_dir.path().to_path_buf())
                .chain(std::env::split_paths(&inherited_path)),
        )
        .unwrap();
        std::env::set_var("PATH", fixture_path);
        std::env::set_var(CAPTURE_ERROR_ENV, "true");
        let output = Dependency::Cat
            .cmd()
            .with_stdin(vec![b'I'; LARGE_STDIN_SIZE])
            .output()
            .unwrap_err();
        assert!(matches!(
            *output,
            DependencyError::CouldNotExecute {
                dependency: Dependency::Cat,
                ..
            }
        ));
    }

    #[test]
    fn run_and_check_payload_helper() {
        if std::env::var(HELPER_ENV).as_deref() != Ok("run-and-check") {
            return;
        }

        let temp_dir = tempfile::tempdir().unwrap();
        let real_cat = Dependency::Cat.path().unwrap();
        let fixture = temp_dir.path().join("cat");
        let script = format!(
            "#!/bin/sh\n\
             actual=$(\"{}\")\n\
             if [ \"$actual\" = 'expected from stdin' ]; then exit 0; fi\n\
             exit 17\n",
            real_cat.display()
        );
        fs::write(&fixture, script).unwrap();
        fs::set_permissions(&fixture, fs::Permissions::from_mode(0o755)).unwrap();
        let inherited_path = std::env::var_os("PATH").unwrap_or_default();
        let fixture_path = std::env::join_paths(
            std::iter::once(temp_dir.path().to_path_buf())
                .chain(std::env::split_paths(&inherited_path)),
        )
        .unwrap();
        std::env::set_var("PATH", fixture_path);

        Dependency::Cat
            .cmd()
            .with_stdin(b"expected from stdin".to_vec())
            .run_and_check()
            .unwrap();
        assert!(matches!(
            *Dependency::Cat
                .cmd()
                .with_stdin(b"wrong payload".to_vec())
                .run_and_check()
                .unwrap_err(),
            DependencyError::ExecutionFailed { code: Some(17), .. }
        ));
        assert!(matches!(
            *Dependency::Cat.cmd().run_and_check().unwrap_err(),
            DependencyError::ExecutionFailed { code: Some(17), .. }
        ));
    }

    fn run_bounded_helper(filter: &str, mode: &str) {
        let executable = std::env::current_exe().unwrap();
        let mut command = StdCommand::new(executable);
        command
            .arg(filter)
            .arg("--nocapture")
            .env(HELPER_ENV, mode)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        command.process_group(0);

        let mut child = command.spawn().unwrap();
        wait_for_bounded_helper(&mut child, Duration::from_secs(30));
    }

    fn wait_for_bounded_helper(child: &mut Child, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    assert!(status.success(), "bounded helper exited with {status}");
                    return;
                }
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(20));
                }
                Ok(None) => {
                    terminate_helper_group(child);
                    panic!("bounded helper exceeded its {timeout:?} deadline");
                }
                Err(error) => {
                    terminate_helper_group(child);
                    panic!("failed to poll bounded helper: {error}");
                }
            }
        }
    }

    fn terminate_helper_group(child: &mut Child) {
        let process_group = nix::unistd::Pid::from_raw(child.id() as i32);
        let _ = nix::sys::signal::killpg(process_group, nix::sys::signal::Signal::SIGKILL);
        let _ = child.kill();
        let _ = child.wait();
    }
}
