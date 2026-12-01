use crate::process::Running;
use std::{
    io::{self, Read},
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Sh,
    PowerShell,
}

impl Kind {
    pub(crate) fn from_marker(marker: &str) -> Option<Self> {
        match marker {
            "run-sh" if cfg!(unix) => Some(Self::Sh),
            "run-powershell" if cfg!(windows) => Some(Self::PowerShell),
            _ => None,
        }
    }

    fn command(self, text: &str) -> io::Result<Command> {
        match self {
            #[cfg(unix)]
            Self::Sh => {
                let mut command = Command::new("/bin/sh");
                command
                    .args(["-c", text])
                    .env_remove("ENV")
                    .env_remove("BASH_ENV");
                Ok(command)
            }
            #[cfg(windows)]
            Self::PowerShell => windows_command(text),
            _ => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

#[cfg(windows)]
fn windows_command(text: &str) -> io::Result<Command> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut directory = vec![0; 32_768];
    // SAFETY: the vector is writable for the length supplied to the system API.
    let length =
        unsafe { GetSystemDirectoryW(directory.as_mut_ptr(), directory.len() as u32) } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length >= directory.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let executable = PathBuf::from(std::ffi::OsString::from_wide(&directory[..length]))
        .join(r"WindowsPowerShell\v1.0\powershell.exe");
    let encoded = STANDARD.encode(
        text.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    if executable.as_os_str().len() + encoded.len() + 100 >= 32_767 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "PowerShell command is too long",
        ));
    }
    let mut command = Command::new(executable);
    command.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
    Ok(command)
}

#[derive(Clone, Default)]
pub(crate) struct Output {
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

#[derive(Debug)]
pub(crate) enum Outcome {
    Exited(ExitStatus),
    Stopped,
}

const OUTPUT_LIMIT: usize = 256 * 1024;
const UPDATE_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Default)]
struct OutputTail {
    bytes: std::collections::VecDeque<u8>,
    truncated: bool,
}

impl OutputTail {
    fn append(&mut self, chunk: Vec<u8>) {
        let excess = (self.bytes.len() + chunk.len()).saturating_sub(OUTPUT_LIMIT);
        self.truncated |= excess > 0;
        let from_old = excess.min(self.bytes.len());
        self.bytes.drain(..from_old);
        self.bytes.extend(chunk.into_iter().skip(excess - from_old));
    }

    fn text(&mut self) -> String {
        String::from_utf8_lossy(self.bytes.make_contiguous()).into_owned()
    }
}

pub(crate) fn run(
    kind: Kind,
    command: String,
    cwd: PathBuf,
    cancel: Arc<AtomicBool>,
    mut on_output: impl FnMut(Output),
) -> io::Result<Outcome> {
    if cancel.load(Ordering::Acquire) {
        return Ok(Outcome::Stopped);
    }
    let mut command = kind.command(&command)?;
    command
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    thread::scope(|scope| {
        let mut child = Running::spawn(command, true)?;
        let stdout = child.child.stdout.take().expect("piped stdout");
        let stderr = child.child.stderr.take().expect("piped stderr");
        let (send, receive) = mpsc::sync_channel(16);
        let progress = send.clone();
        thread::Builder::new().spawn_scoped(scope, move || drain(stdout, false, progress))?;
        thread::Builder::new().spawn_scoped(scope, move || drain(stderr, true, send))?;

        let mut stdout = OutputTail::default();
        let mut stderr = OutputTail::default();
        let mut last_update = Instant::now();
        let mut pending = false;
        let mut pipes_open = true;
        let outcome = loop {
            if cancel.load(Ordering::Acquire) {
                child.terminate()?;
                break Outcome::Stopped;
            }
            if pipes_open {
                match receive.recv_timeout(Duration::from_millis(10)) {
                    Ok((is_error, chunk)) => {
                        if is_error { &mut stderr } else { &mut stdout }.append(chunk?);
                        pending = true;
                    }
                    Err(RecvTimeoutError::Disconnected) => pipes_open = false,
                    Err(RecvTimeoutError::Timeout) => {}
                }
            } else if child.child.try_wait()?.is_some() {
                break Outcome::Exited(child.wait()?);
            } else {
                thread::sleep(Duration::from_millis(10));
            }
            if pending && last_update.elapsed() >= UPDATE_INTERVAL {
                on_output(snapshot(&mut stdout, &mut stderr));
                pending = false;
                last_update = Instant::now();
            }
        };
        drop(receive);
        if pending {
            on_output(snapshot(&mut stdout, &mut stderr));
        }
        Ok(outcome)
    })
}

fn drain(mut pipe: impl Read, is_error: bool, send: mpsc::SyncSender<(bool, io::Result<Vec<u8>>)>) {
    let mut buffer = [0; 8192];
    loop {
        let chunk = match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(length) => Ok(buffer[..length].to_vec()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                let _ = send.send((is_error, Err(error)));
                break;
            }
        };
        if send.send((is_error, chunk)).is_err() {
            break;
        }
    }
}

fn snapshot(stdout: &mut OutputTail, stderr: &mut OutputTail) -> Output {
    Output {
        stdout: stdout.text(),
        stderr: stderr.text(),
        stdout_truncated: stdout.truncated,
        stderr_truncated: stderr.truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_tail_keeps_only_recent_bytes() {
        let mut tail = OutputTail::default();
        tail.append(vec![b'a'; OUTPUT_LIMIT]);
        tail.append(b"end".to_vec());
        assert!(tail.truncated);
        assert_eq!(tail.bytes.len(), OUTPUT_LIMIT);
        assert!(tail.text().ends_with("end"));
    }

    #[cfg(unix)]
    #[test]
    fn command_reports_two_streams_directory_and_status() {
        let directory = tempfile::tempdir().unwrap();
        let mut output = Output::default();
        let result = run(
            Kind::Sh,
            "pwd; printf err >&2; exit 7".into(),
            directory.path().to_path_buf(),
            Arc::default(),
            |value| output = value,
        )
        .unwrap();
        assert!(matches!(result, Outcome::Exited(status) if status.code() == Some(7)));
        assert_eq!(
            std::fs::canonicalize(output.stdout.trim()).unwrap(),
            directory.path().canonicalize().unwrap()
        );
        assert_eq!(output.stderr, "err");
    }

    #[cfg(unix)]
    #[test]
    fn stopping_reaps_command_group_with_open_output_pipe() {
        let directory = tempfile::tempdir().unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let result = run(
            Kind::Sh,
            "printf started; sleep 30 & wait".into(),
            directory.path().to_path_buf(),
            cancel.clone(),
            |output| {
                if output.stdout.contains("started") {
                    cancel.store(true, Ordering::Release);
                }
            },
        )
        .unwrap();
        assert!(matches!(result, Outcome::Stopped));
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
