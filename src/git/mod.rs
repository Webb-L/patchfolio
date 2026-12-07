//! System Git boundary. Callers supply trusted subcommands and put literal paths after `--`.

use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

pub mod bundle;
pub mod changes;
pub mod credentials;
pub(crate) mod dashboard;
mod diagnostics;
pub mod diff;
pub(crate) mod discovery;
pub mod export;
pub mod history;
pub mod maintenance;
pub mod operations;
use crate::process;
pub mod refs;
pub mod repository;
pub mod saved_changes;
pub mod sparse;
pub mod submodules;

pub use diagnostics::Progress;

#[derive(Clone, Copy)]
pub enum Mode<'a> {
    /// The caller selected a query. Git may skip optional index refreshes.
    Read,
    /// Run on a worker thread. Setting the flag terminates and reaps this query.
    BackgroundRead(&'a AtomicBool),
    /// The caller coordinated this mutation. User Git config, helpers and signing apply.
    Write,
    /// Read local objects without fetching missing objects from a promisor remote.
    OfflineRead,
    /// Cancellable offline query or operation whose output is still private.
    OfflineBackgroundRead(&'a AtomicBool),
    /// Coordinated mutation without Git transports.
    OfflineWrite,
}

impl Mode<'_> {
    fn is_write(self) -> bool {
        matches!(self, Self::Write | Self::OfflineWrite)
    }

    fn is_offline(self) -> bool {
        matches!(
            self,
            Self::OfflineRead | Self::OfflineBackgroundRead(_) | Self::OfflineWrite
        )
    }
}

#[derive(Debug)]
pub enum GitError {
    Io(io::Error),
    UnsupportedVersion(Option<(u32, u32)>),
    Exit {
        status: ExitStatus,
        diagnostic: String,
    },
    Cancelled,
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "Git I/O failed: {e}"),
            Self::UnsupportedVersion(Some((major, minor))) => {
                write!(f, "Git 2.43 or later required (found {major}.{minor})")
            }
            Self::UnsupportedVersion(None) => f.write_str("Unrecognized Git version"),
            Self::Exit { status, diagnostic } => {
                write!(f, "Git failed ({status})")?;
                if !diagnostic.is_empty() {
                    write!(f, ": {diagnostic}")?;
                }
                Ok(())
            }
            Self::Cancelled => f.write_str("Git read cancelled"),
        }
    }
}

impl std::error::Error for GitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for GitError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

pub(crate) struct GitOutput<T = Vec<u8>> {
    pub status: ExitStatus,
    pub stdout: T,
    pub diagnostic: String,
}

impl<T> GitOutput<T> {
    pub fn checked(self) -> Result<T, GitError> {
        if self.status.success() {
            Ok(self.stdout)
        } else {
            Err(GitError::Exit {
                status: self.status,
                diagnostic: self.diagnostic,
            })
        }
    }
}

pub(crate) fn run(cwd: &Path, args: &[&OsStr]) -> Result<Vec<u8>, GitError> {
    execute(cwd, args, Mode::Read, |_| {})?.checked()
}

/// Blocking operation. The callback receives live progress on the stderr reader thread.
/// Some protocols (e.g. diff --quiet) use nonzero exit codes as data; inspect status or call checked().
pub(crate) fn execute(
    cwd: &Path,
    args: &[&OsStr],
    mode: Mode<'_>,
    on_progress: impl FnMut(Progress) + Send,
) -> Result<GitOutput, GitError> {
    invoke(git_command(cwd, mode)?, args, mode, on_progress)
}

/// Supply exact protocol bytes to Git. Like `execute`, this preserves nonzero status.
pub(crate) fn execute_with_input(
    cwd: &Path,
    args: &[&OsStr],
    mode: Mode<'_>,
    input: &[u8],
    on_progress: impl FnMut(Progress) + Send,
) -> Result<GitOutput, GitError> {
    pipe(
        git_command(cwd, mode)?,
        args,
        input_file(input)?,
        mode,
        on_progress,
        collect_stdout,
    )
}

/// Run a Git credential or credential-config command without attaching Patchfolio's
/// in-memory session credential bridge (so it interacts directly with system Git helpers).
pub(super) fn execute_credential_command(
    cwd: &Path,
    args: &[&OsStr],
    input: Option<&[u8]>,
    non_interactive: bool,
) -> Result<GitOutput, GitError> {
    let mode = Mode::Write;
    let mut command = git_command(cwd, mode)?;
    prepare_git(&mut command, args, mode);
    if non_interactive {
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "");
    }
    let stdin = match input {
        Some(bytes) => input_file(bytes)?,
        None => Stdio::null(),
    };
    run_pipe_inner(command, stdin, mode, |_| {}, collect_stdout, false)
}

/// Stream stdout into an already-open private temporary file at its current position.
/// The caller checks status and handles sync, cleanup, and publication.
pub(crate) fn execute_to_file(
    cwd: &Path,
    args: &[&OsStr],
    mode: Mode<'_>,
    file: &mut File,
    on_progress: impl FnMut(Progress) + Send,
) -> Result<GitOutput<u64>, GitError> {
    execute_to_file_with(cwd, args, mode, file, on_progress, |_| {})
}

fn execute_to_file_with(
    cwd: &Path,
    args: &[&OsStr],
    mode: Mode<'_>,
    file: &mut File,
    on_progress: impl FnMut(Progress) + Send,
    configure: impl FnOnce(&mut Command),
) -> Result<GitOutput<u64>, GitError> {
    let mut command = git_command(cwd, mode)?;
    prepare_git(&mut command, args, mode);
    configure(&mut command);
    run_pipe(command, Stdio::null(), mode, on_progress, |stdout| {
        Ok(io::copy(stdout, file)?)
    })
}

/// Run a controlled Notes command in an app-owned private repository, using the
/// caller-validated absolute object directory of the source repository.
pub(crate) fn execute_notes(
    cwd: &Path,
    args: &[&OsStr],
    objects: &Path,
    input: &[u8],
    on_progress: impl FnMut(Progress) + Send,
) -> Result<GitOutput, GitError> {
    if !objects.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Notes object directory must be absolute",
        )
        .into());
    }
    let mode = Mode::OfflineWrite;
    let mut command = git_command(cwd, mode)?;
    prepare_git(&mut command, args, mode);
    command.env("GIT_OBJECT_DIRECTORY", objects);
    run_pipe(
        command,
        input_file(input)?,
        mode,
        on_progress,
        collect_stdout,
    )
}

/// Consume stdout on a worker while Git is running. Return an error to stop the process.
/// A successful consumer reads through EOF; callbacks that block must observe cancellation.
pub(crate) fn stream(
    cwd: &Path,
    args: &[&OsStr],
    stdin: Stdio,
    cancel: &AtomicBool,
    read: impl FnOnce(&mut dyn BufRead) -> Result<(), GitError> + Send,
) -> Result<(), GitError> {
    stream_with_mode(cwd, args, stdin, Mode::BackgroundRead(cancel), read)
}

fn stream_with_mode(
    cwd: &Path,
    args: &[&OsStr],
    stdin: Stdio,
    mode: Mode<'_>,
    read: impl FnOnce(&mut dyn BufRead) -> Result<(), GitError> + Send,
) -> Result<(), GitError> {
    let mut git = git_command(cwd, mode)?;
    // Git log and blame should flush records even when stdout is a pipe.
    git.env("GIT_FLUSH", "1");
    pipe(git, args, stdin, mode, |_| {}, read)?.checked()
}

fn git_command(cwd: &Path, mode: Mode<'_>) -> Result<Command, GitError> {
    static COMPATIBLE: OnceLock<()> = OnceLock::new();
    let git = || {
        let mut command = Command::new("git");
        command.current_dir(cwd);
        command
    };
    if COMPATIBLE.get().is_none() {
        let probe = match mode {
            Mode::Write => Mode::Read,
            Mode::OfflineWrite => Mode::OfflineRead,
            _ => mode,
        };
        let output = invoke(git(), &[OsStr::new("--version")], probe, |_| {})?.checked()?;
        check_version(&output)?;
        let _ = COMPATIBLE.set(());
    }
    Ok(git())
}

fn check_version(output: &[u8]) -> Result<(), GitError> {
    let version = std::str::from_utf8(output)
        .ok()
        .and_then(|s| s.strip_prefix("git version "))
        .and_then(|s| s.split_ascii_whitespace().next())
        .and_then(|s| {
            let mut parts = s.split('.');
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        });
    match version {
        Some(v) if v >= (2, 43) => Ok(()),
        _ => Err(GitError::UnsupportedVersion(version)),
    }
}

fn invoke(
    command: Command,
    args: &[&OsStr],
    mode: Mode<'_>,
    on_progress: impl FnMut(Progress) + Send,
) -> Result<GitOutput, GitError> {
    pipe(
        command,
        args,
        Stdio::null(),
        mode,
        on_progress,
        collect_stdout,
    )
}

fn collect_stdout(stdout: &mut dyn BufRead) -> Result<Vec<u8>, GitError> {
    let mut bytes = Vec::new();
    stdout.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn pipe_input<T: Send>(
    command: Command,
    args: &[&OsStr],
    input: &[u8],
    read: impl FnOnce(&mut dyn BufRead) -> Result<T, GitError> + Send,
) -> Result<T, GitError> {
    pipe(command, args, input_file(input)?, Mode::Write, |_| {}, read)?.checked()
}

fn input_file(input: &[u8]) -> io::Result<Stdio> {
    // An anonymous file supplies arbitrary input without pipe backpressure.
    let mut source = tempfile::tempfile()?;
    source.write_all(input)?;
    source.rewind()?;
    Ok(source.into())
}

fn pipe<T: Send>(
    mut command: Command,
    args: &[&OsStr],
    stdin: Stdio,
    mode: Mode<'_>,
    on_progress: impl FnMut(Progress) + Send,
    read: impl FnOnce(&mut dyn BufRead) -> Result<T, GitError> + Send,
) -> Result<GitOutput<T>, GitError> {
    prepare_git(&mut command, args, mode);
    run_pipe(command, stdin, mode, on_progress, read)
}

fn prepare_git(command: &mut Command, args: &[&OsStr], mode: Mode<'_>) {
    // The selected cwd owns the repository, index and path matching, even when launched from Git.
    for key in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_PREFIX",
        "GIT_NAMESPACE",
        "GIT_REPLACE_REF_BASE",
        "GIT_QUARANTINE_PATH",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ] {
        command.env_remove(key);
    }
    // A writer may explicitly select its private index. Never inherit a caller's index.
    if !mode.is_write()
        || !command
            .get_envs()
            .any(|(key, value)| key == "GIT_INDEX_FILE" && value.is_some())
    {
        command.env_remove("GIT_INDEX_FILE");
    }
    command.args(["--no-pager", "--literal-pathspecs"]);
    if !mode.is_write() {
        command.arg("--no-optional-locks");
    }
    if mode.is_offline() {
        command
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "");
    }
    command
        .args(args)
        // Progress and diagnostic clauses belong to Git's command protocol, not the UI locale.
        .env("LC_ALL", "C");
}

fn run_pipe<T: Send>(
    command: Command,
    stdin: Stdio,
    mode: Mode<'_>,
    on_progress: impl FnMut(Progress) + Send,
    read: impl FnOnce(&mut dyn BufRead) -> Result<T, GitError> + Send,
) -> Result<GitOutput<T>, GitError> {
    run_pipe_inner(command, stdin, mode, on_progress, read, true)
}

fn run_pipe_inner<T: Send>(
    mut command: Command,
    stdin: Stdio,
    mode: Mode<'_>,
    on_progress: impl FnMut(Progress) + Send,
    read: impl FnOnce(&mut dyn BufRead) -> Result<T, GitError> + Send,
    attach_credentials: bool,
) -> Result<GitOutput<T>, GitError> {
    let cancel = match mode {
        Mode::BackgroundRead(flag) | Mode::OfflineBackgroundRead(flag) => Some(flag),
        _ => None,
    };
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(GitError::Cancelled);
    }
    let _credential_bridge = if attach_credentials {
        credentials::prepare_command(&mut command, mode)?
    } else {
        None
    };
    command
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    thread::scope(|scope| {
        let mut process = process::Running::spawn(command, cancel.is_some())?;
        let stdout = process.child.stdout.take().expect("piped stdout");
        let stderr = process.child.stderr.take().expect("piped stderr");
        let (output_live, output_closed) = mpsc::channel::<()>();
        let (messages_live, messages_closed) = mpsc::channel::<()>();
        let output = thread::Builder::new().spawn_scoped(scope, move || {
            let _live = output_live;
            read(&mut BufReader::new(stdout))
        })?;
        let messages = thread::Builder::new().spawn_scoped(scope, move || {
            let _live = messages_live;
            diagnostics::read(stderr, on_progress)
        })?;
        if let Some(flag) = cancel {
            wait_reader(&mut process, flag, &output_closed)?;
        }
        // A parser error drops Running (kills and waits) before scope joins the stderr reader.
        let stdout = output
            .join()
            .map_err(|_| io::Error::other("Git output reader panicked"))??;
        if let Some(flag) = cancel {
            // Leave the group leader unreaped until both pipes close: a helper can outlive Git.
            wait_reader(&mut process, flag, &messages_closed)?;
            while process.child.try_wait()?.is_none() {
                check_cancel(&mut process, flag)?;
                thread::sleep(Duration::from_millis(1));
            }
        }
        let status = process.wait()?;
        let diagnostic = messages
            .join()
            .map_err(|_| io::Error::other("Git progress callback panicked"))??;
        Ok(GitOutput {
            status,
            stdout,
            diagnostic,
        })
    })
}

fn wait_reader(
    process: &mut process::Running,
    flag: &AtomicBool,
    closed: &Receiver<()>,
) -> Result<(), GitError> {
    loop {
        check_cancel(process, flag)?;
        if closed.recv_timeout(Duration::from_millis(10)) == Err(RecvTimeoutError::Disconnected) {
            return check_cancel(process, flag);
        }
    }
}

fn check_cancel(process: &mut process::Running, flag: &AtomicBool) -> Result<(), GitError> {
    if flag.load(Ordering::Relaxed) {
        process.terminate()?;
        return Err(GitError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/support/mod.rs"]
pub(crate) mod support;

#[cfg(test)]
mod tests;
