use std::{
    ffi::{OsStr, OsString},
    iter::IntoIterator,
};

use oxdock_diagnostics::DiagnosticResult;
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
use std::fs::File;
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
use std::path::{Path, PathBuf};
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
use std::process::{Command as ProcessCommand, ExitStatus, Output as StdOutput, Stdio};

use crate::child::ChildHandle;
use crate::diagnostics as proc_diag;

/// Builder wrapper that centralizes direct usages of `std::process::Command`.
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub struct CommandBuilder {
    inner: ProcessCommand,
    program: OsString,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    cwd: Option<PathBuf>,
}

#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
impl CommandBuilder {
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        let prog = program.as_ref().to_os_string();
        Self {
            inner: ProcessCommand::new(&prog),
            program: prog,
            args: Vec::new(),
            envs: Vec::new(),
            cwd: None,
        }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        let val = arg.as_ref().to_os_string();
        self.inner.arg(&val);
        self.args.push(val);
        self
    }

    pub fn args<S, I>(&mut self, args: I) -> &mut Self
    where
        S: AsRef<OsStr>,
        I: IntoIterator<Item = S>,
    {
        for arg in args {
            self.arg(arg);
        }
        self
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        let key = key.as_ref().to_os_string();
        let value = value.as_ref().to_os_string();
        self.inner.env(&key, &value);
        self.envs.retain(|(k, _)| k != &key);
        self.envs.push((key, value));
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        let key = key.as_ref();
        self.inner.env_remove(key);
        self.envs.retain(|(k, _)| k != key);
        self
    }

    /// Clear the inherited host environment, so staged script env is the
    /// whole child env. Mirrors `std::process::Command::env_clear` while
    /// keeping the snapshot consistent for diagnostics.
    pub fn env_clear(&mut self) -> &mut Self {
        self.inner.env_clear();
        self.envs.clear();
        self
    }

    pub fn stdin_file(&mut self, file: File) -> &mut Self {
        self.inner.stdin(Stdio::from(file));
        self
    }

    pub fn stdin_piped(&mut self) -> &mut Self {
        self.inner.stdin(Stdio::piped());
        self
    }

    pub fn stdout_piped(&mut self) -> &mut Self {
        self.inner.stdout(Stdio::piped());
        self
    }

    pub fn stderr_piped(&mut self) -> &mut Self {
        self.inner.stderr(Stdio::piped());
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        let path = dir.as_ref();
        self.inner.current_dir(path);
        self.cwd = Some(path.to_path_buf());
        self
    }

    pub fn status(&mut self) -> DiagnosticResult<ExitStatus> {
        #[cfg(miri)]
        {
            let snap = self.snapshot();
            Ok(synthetic_status(&snap))
        }

        #[cfg(not(miri))]
        {
            self.inner
                .status()
                .map_err(|e| proc_diag::run_failed(&self.inner, &e))
        }
    }

    pub fn output(&mut self) -> DiagnosticResult<CommandOutput> {
        #[cfg(miri)]
        {
            let snap = self.snapshot();
            Ok(synthetic_output(&snap))
        }

        #[cfg(not(miri))]
        {
            self.inner
                .output()
                .map(CommandOutput::from)
                .map_err(|e| proc_diag::run_failed(&self.inner, &e))
        }
    }

    pub fn spawn(&mut self) -> DiagnosticResult<ChildHandle> {
        #[cfg(miri)]
        {
            Err(proc_diag::run_spawn_unsupported_miri())
        }

        #[cfg(not(miri))]
        {
            // Supervised spawn: own process group, so tree teardown and
            // the parent-death supervisor in `ChildHandle` can signal
            // the whole tree by pgid (the leader pid).
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                self.inner.process_group(0);
            }
            let child = self
                .inner
                .spawn()
                .map_err(|e| proc_diag::spawn_failed(&self.inner, &e))?;
            ChildHandle::new(child, None, Vec::new(), true)
        }
    }

    /// Spawn with piped stdio halves handed back for frame pumps: stdin and
    /// stdout are forced to pipes (stderr keeps whatever was configured,
    /// usually inherited for diagnostics). The remaining child is wrapped
    /// in a [`ChildHandle`] so kill-on-drop and reaping behave identically
    /// to [`spawn`](Self::spawn). Sessions own the halves and join their
    /// pump threads; dropping the halves closes the pipes.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn spawn_piped(&mut self) -> DiagnosticResult<PipedChild> {
        #[cfg(miri)]
        {
            let _ = self;
            Err(proc_diag::run_spawn_unsupported_miri())
        }

        #[cfg(not(miri))]
        {
            self.inner.stdin(Stdio::piped());
            self.inner.stdout(Stdio::piped());
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                self.inner.process_group(0);
            }
            let mut child = self
                .inner
                .spawn()
                .map_err(|e| proc_diag::spawn_failed(&self.inner, &e))?;
            // A missing pipe half ends the just-spawned child (kill plus
            // reap) instead of dropping it unkilled and unsupervised.
            let stdin = match child.stdin.take() {
                Some(stdin) => stdin,
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(proc_diag::spawn_pipe_half_missing(&self.inner, "stdin"));
                }
            };
            let stdout = match child.stdout.take() {
                Some(stdout) => stdout,
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(proc_diag::spawn_pipe_half_missing(&self.inner, "stdout"));
                }
            };
            let handle = ChildHandle::new(child, None, Vec::new(), true)?;
            Ok(PipedChild {
                handle,
                stdin,
                stdout,
                stderr: None,
            })
        }
    }

    /// Like [`spawn_piped`](Self::spawn_piped), but stderr is also piped
    /// and handed back: binary-safe sessions keep diagnostics off stdout
    /// and route them to their own pipe. Dropping the half closes it.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    pub fn spawn_piped_with_stderr(&mut self) -> DiagnosticResult<PipedChild> {
        #[cfg(miri)]
        {
            let _ = self;
            Err(proc_diag::run_spawn_unsupported_miri())
        }

        #[cfg(not(miri))]
        {
            self.inner.stdin(Stdio::piped());
            self.inner.stdout(Stdio::piped());
            self.inner.stderr(Stdio::piped());
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                self.inner.process_group(0);
            }
            let mut child = self
                .inner
                .spawn()
                .map_err(|e| proc_diag::spawn_failed(&self.inner, &e))?;
            let stdin = match child.stdin.take() {
                Some(stdin) => stdin,
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(proc_diag::spawn_pipe_half_missing(&self.inner, "stdin"));
                }
            };
            let stdout = match child.stdout.take() {
                Some(stdout) => stdout,
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(proc_diag::spawn_pipe_half_missing(&self.inner, "stdout"));
                }
            };
            let stderr = match child.stderr.take() {
                Some(stderr) => stderr,
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(proc_diag::spawn_pipe_half_missing(&self.inner, "stderr"));
                }
            };
            let handle = ChildHandle::new(child, None, Vec::new(), true)?;
            Ok(PipedChild {
                handle,
                stdin,
                stdout,
                stderr: Some(stderr),
            })
        }
    }

    /// Return a lightweight snapshot of the command configuration for testing.
    pub fn snapshot(&self) -> CommandSnapshot {
        CommandSnapshot {
            program: self.program.clone(),
            args: self.args.clone(),
            envs: self.envs.clone(),
            cwd: self.cwd.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub struct CommandSnapshot {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub envs: Vec<(OsString, OsString)>,
    pub cwd: Option<PathBuf>,
}

/// A spawned child with its stdio halves detached for frame pumps.
/// Dropping `stdin`/`stdout`/`stderr` closes the pipes; `handle` keeps
/// kill-on-drop and reaping semantics. Only constructed by
/// [`CommandBuilder::spawn_piped`] (stderr stays inherited there) and
/// [`CommandBuilder::spawn_piped_with_stderr`].
#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
pub struct PipedChild {
    pub handle: ChildHandle,
    pub stdin: std::process::ChildStdin,
    pub stdout: std::process::ChildStdout,
    pub stderr: Option<std::process::ChildStderr>,
}

pub struct CommandOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.status.success()
    }
}

#[allow(clippy::disallowed_types)]
impl From<StdOutput> for CommandOutput {
    fn from(value: StdOutput) -> Self {
        Self {
            status: value.status,
            stdout: value.stdout,
            stderr: value.stderr,
        }
    }
}

#[cfg(miri)]
use crate::synthetic::{synthetic_output, synthetic_status};

#[allow(clippy::disallowed_types, clippy::disallowed_methods)]
#[cfg(test)]
mod tests {
    use super::*;
    use oxdock_fs::GuardedPath;

    #[test]
    fn command_builder_snapshot_tracks_configuration() {
        let temp = GuardedPath::tempdir().expect("tempdir");
        let dir = temp.as_guarded_path().display().to_string();

        let mut builder = CommandBuilder::new("prog");
        builder.arg("a").args(["b", "c"]);
        builder.env("K", "V");
        builder.env("K", "V2"); // re-set replaces the earlier entry
        builder.env("GONE", "x");
        builder.env_remove("GONE");
        builder.current_dir(&dir);

        let snap = builder.snapshot();
        assert_eq!(snap.program, OsString::from("prog"));
        assert_eq!(
            snap.args,
            vec![
                OsString::from("a"),
                OsString::from("b"),
                OsString::from("c")
            ]
        );
        assert!(
            snap.envs
                .contains(&(OsString::from("K"), OsString::from("V2")))
        );
        assert!(
            !snap.envs.iter().any(|(k, _)| k == "GONE"),
            "env_remove must drop tracked entries"
        );
        assert_eq!(snap.cwd.as_deref(), Some(std::path::Path::new(&dir)));
    }
}
