use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

pub struct GitFixture {
    sandbox: TempDir,
    pub repo: PathBuf,
}

impl GitFixture {
    /// Creates a repository on main with a local identity and one empty commit.
    pub fn new() -> Self {
        let sandbox = tempfile::tempdir().unwrap();
        let temp_parent = sandbox.path().parent().unwrap();
        assert_eq!(
            env::split_paths(temp_parent.as_os_str()).count(),
            1,
            "Git cannot use {temp_parent:?} as a single discovery ceiling"
        );
        let repo = sandbox.path().join("repo");
        fs::create_dir(&repo).unwrap();
        fs::create_dir_all(sandbox.path().join("home/.config")).unwrap();
        let fixture = Self { sandbox, repo };
        fixture.git(&fixture.repo, ["init", "--template=", "-b", "main"]);
        fixture.git(
            &fixture.repo,
            ["config", "--local", "user.name", "Patchfolio"],
        );
        fixture.git(
            &fixture.repo,
            ["config", "--local", "user.email", "fixture@example.invalid"],
        );
        // Both fixture commands and application commands need the same checkout bytes.
        fixture.git(
            &fixture.repo,
            ["config", "--local", "core.autocrlf", "false"],
        );
        fixture.git(&fixture.repo, ["commit", "--allow-empty", "-m", "Initial"]);
        fixture
    }

    pub fn root(&self) -> &Path {
        self.sandbox.path()
    }

    /// Creates a detached worktree at the current HEAD inside this fixture.
    pub fn add_worktree(&self, name: impl AsRef<OsStr>) -> PathBuf {
        let name = name.as_ref();
        assert_eq!(
            Path::new(name).file_name(),
            Some(name),
            "expected one directory name"
        );
        let path = self.root().join(name);
        fs::create_dir(&path).unwrap();
        self.git(
            &self.repo,
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--detach"),
                OsStr::new("--"),
                path.as_os_str(),
            ],
        );
        path
    }

    /// Returns an isolated command for tests that need to inspect failures or pipe data.
    pub fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new("git");
        command.current_dir(cwd).env_clear();
        if let Some(path) = env::var_os("PATH") {
            command.env("PATH", path);
        }
        #[cfg(windows)]
        for key in ["SystemRoot", "ComSpec", "PATHEXT"] {
            if let Some(value) = env::var_os(key) {
                command.env(key, value);
            }
        }
        let home = self.root().join("home");
        command
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("GIT_CEILING_DIRECTORIES", self.root().parent().unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("TMPDIR", self.root())
            .env("TMP", self.root())
            .env("TEMP", self.root());
        command
    }

    /// Runs Git successfully and preserves its stdout, including non-UTF-8 paths.
    #[track_caller]
    pub fn git(&self, cwd: &Path, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Vec<u8> {
        let mut command = self.command(cwd);
        command.args(args);
        let output = command.output().expect("could not start Git");
        assert!(
            output.status.success(),
            "git {:?} in {cwd:?} returned {}: {}",
            command.get_args(),
            output.status,
            String::from_utf8_lossy(&output.stderr),
        );
        output.stdout
    }
}
