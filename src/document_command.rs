use std::{io, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Sh,
    Bash,
    Zsh,
    PowerShell,
}

impl Kind {
    pub(crate) fn from_marker(marker: &str) -> Option<Self> {
        match marker {
            "sh" | "shell" | "run-sh" if cfg!(unix) => Some(Self::Sh),
            "bash" | "run-bash" if cfg!(unix) => Some(Self::Bash),
            "zsh" | "run-zsh" if cfg!(unix) => Some(Self::Zsh),
            "powershell" | "ps1" | "run-powershell" if cfg!(windows) => Some(Self::PowerShell),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Sh => "sh",
            Self::Bash => "Bash",
            Self::Zsh => "Zsh",
            Self::PowerShell => "Windows PowerShell",
        }
    }
}

pub(crate) fn open_terminal(
    kind: Kind,
    text: &str,
    cwd: &Path,
    close_prompt: &str,
) -> io::Result<()> {
    #[cfg(unix)]
    {
        launch_unix(&unix_terminal_args(kind, text, cwd, close_prompt)?)
    }
    #[cfg(windows)]
    {
        let _ = close_prompt;
        match kind {
            Kind::PowerShell => launch_powershell(text, cwd),
            _ => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

#[cfg(unix)]
fn unix_terminal_args(
    kind: Kind,
    text: &str,
    cwd: &Path,
    close_prompt: &str,
) -> io::Result<Vec<std::ffi::OsString>> {
    let (shell, options): (&str, &[&str]) = match kind {
        Kind::Sh => ("sh", &[]),
        Kind::Bash => ("bash", &["--noprofile", "--norc"]),
        Kind::Zsh => ("zsh", &["-f"]),
        Kind::PowerShell => return Err(io::ErrorKind::Unsupported.into()),
    };
    let executable = [
        Path::new("/bin").join(shell),
        Path::new("/usr/bin").join(shell),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{shell} is not installed")))?;
    const RUN: &str = r#"
unset ENV BASH_ENV
cd -- "$1"
status=$?
prompt=$2
shift 2
if [ "$status" -eq 0 ]; then
    "$@"
    status=$?
fi
printf '\n%s\n' "$prompt"
IFS= read -r _
exit "$status"
"#;
    let mut args = vec![
        "/bin/sh".into(),
        "-c".into(),
        RUN.into(),
        "Patchfolio".into(),
        cwd.as_os_str().to_owned(),
        close_prompt.into(),
        executable.into_os_string(),
    ];
    args.extend(options.iter().copied().map(std::ffi::OsString::from));
    args.extend(["-c".into(), text.into()]);
    Ok(args)
}

#[cfg(target_os = "linux")]
fn launch_unix(args: &[std::ffi::OsString]) -> io::Result<()> {
    use std::{
        env,
        os::unix::fs::PermissionsExt,
        process::{Command, Stdio},
    };

    let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let preferred = desktop.split(':').find_map(|name| match name {
        "KDE" => Some("konsole"),
        "XFCE" => Some("xfce4-terminal"),
        "MATE" => Some("mate-terminal"),
        _ => None,
    });
    let defaults: &[(&str, &[&str])] = &[
        ("xdg-terminal-exec", &["--"]),
        ("x-terminal-emulator", &["-e"]),
    ];
    let terminals: &[(&str, &[&str])] = &[
        ("ptyxis", &["--new-window", "--"]),
        ("gnome-terminal", &["--"]),
        ("kgx", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["--execute"]),
        ("mate-terminal", &["--execute"]),
        ("alacritty", &["-e"]),
        ("kitty", &[]),
        ("foot", &["--"]),
        ("xterm", &["-e"]),
    ];
    let path = env::var_os("PATH").unwrap_or_default();
    for (name, options) in defaults
        .iter()
        .chain(
            terminals
                .iter()
                .filter(|(name, _)| Some(*name) == preferred),
        )
        .chain(
            terminals
                .iter()
                .filter(|(name, _)| Some(*name) != preferred),
        )
    {
        if let Some(executable) = env::split_paths(&path)
            .filter(|directory| directory.is_absolute())
            .map(|directory| directory.join(name))
            .find(|path| {
                path.metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            })
        {
            let mut terminal = Command::new(executable);
            terminal
                .args(*options)
                .args(args)
                .env_remove("ENV")
                .env_remove("BASH_ENV")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            return start_linux_terminal(terminal);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no supported system terminal was found",
    ))
}

#[cfg(target_os = "linux")]
fn start_linux_terminal(mut terminal: std::process::Command) -> io::Result<()> {
    use std::{sync::mpsc, thread, time::Duration};

    let (started, launch) = mpsc::channel();
    let (exited, completion) = mpsc::channel();
    thread::Builder::new().spawn(move || match terminal.spawn() {
        Ok(mut child) => {
            let _ = started.send(Ok(()));
            let _ = exited.send(child.wait());
        }
        Err(error) => {
            let _ = started.send(Err(error));
        }
    })?;
    launch.recv().map_err(io::Error::other)??;
    // A terminal can stay open, but a launcher that fails immediately should report its error.
    match completion.recv_timeout(Duration::from_millis(150)) {
        Ok(status) => {
            let status = status?;
            if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "terminal launch failed ({status})"
                )))
            }
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
        Err(error) => Err(io::Error::other(error)),
    }
}

#[cfg(target_os = "macos")]
fn launch_unix(args: &[std::ffi::OsString]) -> io::Result<()> {
    use std::{
        fs::Permissions,
        io::{BufWriter, Write},
        os::unix::fs::PermissionsExt,
        process::{Command, Stdio},
    };

    let mut file = tempfile::Builder::new()
        .prefix("patchfolio-")
        .suffix(".command")
        .tempfile_in("/tmp")?;
    let script = file.path().to_owned();
    let mut writer = BufWriter::new(&mut file);
    write_terminal_script(&mut writer, &script, args)?;
    writer.flush()?;
    drop(writer);
    file.as_file()
        .set_permissions(Permissions::from_mode(0o700))?;
    let mut path = file.into_temp_path();
    let status = Command::new("/usr/bin/open")
        .args(["-b", "com.apple.Terminal"])
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "terminal launch failed ({status})"
        )));
    }
    // Terminal owns the handoff now. The script removes its own directory entry when it starts.
    path.disable_cleanup(true);
    Ok(())
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn write_terminal_script(
    mut out: impl io::Write,
    script: &Path,
    args: &[std::ffi::OsString],
) -> io::Result<()> {
    out.write_all(b"#!/bin/sh\n/bin/rm -f --")?;
    write_shell_argument(&mut out, script.as_os_str())?;
    out.write_all(b"\nexec")?;
    for arg in args {
        write_shell_argument(&mut out, arg)?;
    }
    out.write_all(b"\n")
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn write_shell_argument(mut out: impl io::Write, arg: &std::ffi::OsStr) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;

    let bytes = arg.as_bytes();
    if bytes.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    out.write_all(b" '")?;
    for (index, part) in bytes.split(|&byte| byte == b'\'').enumerate() {
        if index != 0 {
            out.write_all(b"'\\''")?;
        }
        out.write_all(part)?;
    }
    out.write_all(b"'")
}

#[cfg(windows)]
fn launch_powershell(text: &str, cwd: &Path) -> io::Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
        path::PathBuf,
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::{
            SystemInformation::GetSystemDirectoryW,
            Threading::{CREATE_NEW_CONSOLE, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW},
        },
    };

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
    let executable = PathBuf::from(OsString::from_wide(&directory[..length]))
        .join(r"WindowsPowerShell\v1.0\powershell.exe");
    let application: Vec<_> = executable.as_os_str().encode_wide().chain([0]).collect();
    let encoded = STANDARD.encode(
        text.encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    let mut arguments: Vec<_> = [u16::from(b'"')]
        .into_iter()
        .chain(executable.as_os_str().encode_wide())
        .chain("\" -NoLogo -NoProfile -NoExit -EncodedCommand ".encode_utf16())
        .chain(encoded.encode_utf16())
        .chain([0])
        .collect();
    if arguments.len() > 32_767 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "PowerShell command is too long",
        ));
    }
    let cwd: Vec<_> = cwd.as_os_str().encode_wide().chain([0]).collect();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: all strings are terminated UTF-16. Both structures live through CreateProcessW.
    // The child gets its input and output handles from the new console.
    let launched = unsafe {
        CreateProcessW(
            application.as_ptr(),
            arguments.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            CREATE_NEW_CONSOLE,
            ptr::null(),
            cwd.as_ptr(),
            &startup,
            &mut process,
        )
    };
    if launched == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateProcessW returned success and transferred ownership of both handles.
    unsafe {
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(())
}

#[cfg(all(unix, test))]
mod tests {
    use super::*;
    use std::{
        fs,
        process::{Command, Stdio},
    };

    #[test]
    fn terminal_handoff_keeps_shell_arguments_and_native_working_directory() {
        let temporary = tempfile::tempdir().unwrap();
        #[cfg(target_os = "linux")]
        let directory = {
            use std::os::unix::ffi::OsStrExt;

            temporary
                .path()
                .join(std::ffi::OsStr::from_bytes(b"work's dir \xfe"))
        };
        #[cfg(not(target_os = "linux"))]
        let directory = temporary.path().join("work's 目录");
        fs::create_dir(&directory).unwrap();
        let body = r#"printf '%s\n' "a' \` \$HOME"; printf err >&2; : > marker; exit 7"#;
        let args = unix_terminal_args(Kind::Sh, body, &directory, "close's prompt").unwrap();
        let script = temporary.path().join("terminal's command.command");
        write_terminal_script(fs::File::create(&script).unwrap(), &script, &args).unwrap();
        for mut command in [
            {
                let mut command = Command::new(&args[0]);
                command.args(&args[1..]);
                command
            },
            {
                let mut command = Command::new("/bin/sh");
                command.arg(&script);
                command
            },
        ] {
            let output = command.stdin(Stdio::null()).output().unwrap();
            assert_eq!(output.status.code(), Some(7));
            assert_eq!(output.stdout, b"a' ` $HOME\n\nclose's prompt\n");
            assert_eq!(output.stderr, b"err");
            fs::remove_file(directory.join("marker")).unwrap();
        }
        assert!(!script.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_launcher_error_is_reported() {
        let mut terminal = Command::new("/bin/sh");
        terminal.args(["-c", "exit 12"]);
        assert!(start_linux_terminal(terminal).is_err());
    }
}
