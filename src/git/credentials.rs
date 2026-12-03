//! Git remote HTTPS credentials and SSH identity management.
//!
//! Session credentials stay in process memory only and are supplied to child Git
//! processes through a short-lived loopback bridge scoped per `(protocol, host)`.
//! Passwords and tokens are never placed in CLI arguments, remote URLs, or diagnostics.

use super::{GitError, Mode, execute_credential_command, run};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::ffi::OsStr;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

const HELPER_FLAG: &str = "--patchfolio-credential-helper";
const ENV_ADDR: &str = "PATCHFOLIO_CREDENTIAL_ADDR";
const ENV_TOKEN: &str = "PATCHFOLIO_CREDENTIAL_TOKEN";
const ENV_HELPER_EXE: &str = "PATCHFOLIO_CREDENTIAL_HELPER_EXE";
const ENV_SSH_IDENTITY: &str = "PATCHFOLIO_SSH_IDENTITY";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportKind {
    Http,
    Ssh,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CredentialKey {
    pub protocol: String,
    pub host: String,
}

impl CredentialKey {
    pub fn new(protocol: &str, host: &str) -> Result<Self, io::Error> {
        let protocol = protocol.trim().to_ascii_lowercase();
        if protocol != "http" && protocol != "https" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "only http and https credential protocols are supported",
            ));
        }
        let host = normalize_host(host)?;
        Ok(Self { protocol, host })
    }

    pub fn display_origin(&self) -> String {
        format!("{}://{}", self.protocol, self.host)
    }

    fn git_config_key(&self) -> String {
        format!("credential.{}://{}.helper", self.protocol, self.host)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialTarget {
    pub transport: TransportKind,
    pub protocol: String,
    pub host: String,
    pub username_hint: Option<String>,
}

impl CredentialTarget {
    /// Parse a Git remote address or host input into a credential-stripped target.
    /// Any embedded password, path, or query string is discarded immediately.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.contains(['\0', '\r', '\n'])
            || trimmed.starts_with("ext::")
        {
            return None;
        }
        let normalized = trimmed
            .strip_prefix("git+https://")
            .map(|rest| format!("https://{rest}"))
            .or_else(|| {
                trimmed
                    .strip_prefix("git+http://")
                    .map(|rest| format!("http://{rest}"))
            })
            .unwrap_or_else(|| trimmed.to_owned());

        if let Ok(url) = Url::parse(&normalized) {
            let scheme = url.scheme().to_ascii_lowercase();
            let transport = match scheme.as_str() {
                "http" | "https" => TransportKind::Http,
                "ssh" => TransportKind::Ssh,
                _ => return None,
            };
            let host_str = url.host_str()?;
            let host = match url.port() {
                Some(port) => format!("{host_str}:{port}"),
                None => host_str.to_owned(),
            };
            let host = normalize_host(&host).ok()?;
            let username_hint = (!url.username().is_empty()).then(|| url.username().to_owned());
            return Some(Self {
                transport,
                protocol: scheme,
                host,
                username_hint,
            });
        }

        // SCP-style SSH remote: [user@]host:path (exclude Windows drive letters like C:\...)
        if let Some((left, right)) = trimmed.split_once(':')
            && !left.is_empty()
            && !right.is_empty()
            && !left.contains(['/', '\\'])
            && !(left.len() == 1 && left.as_bytes()[0].is_ascii_alphabetic())
        {
            let (username_hint, host_part) = match left.rsplit_once('@') {
                Some((user, host)) if !host.is_empty() => {
                    let user = user.split_once(':').map_or(user, |(u, _)| u);
                    ((!user.is_empty()).then(|| user.to_owned()), host)
                }
                _ => (None, left),
            };
            let host = normalize_host(host_part).ok()?;
            return Some(Self {
                transport: TransportKind::Ssh,
                protocol: "ssh".to_owned(),
                host,
                username_hint,
            });
        }

        None
    }

    /// Parse user input from the HTTPS sign-in form, accepting either a full URL or a bare host.
    pub fn parse_http_input(raw: &str) -> Result<Self, io::Error> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "host is required",
            ));
        }
        if let Some(target) = Self::parse(trimmed) {
            if target.transport == TransportKind::Http {
                return Ok(target);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an http or https host",
            ));
        }
        if trimmed.contains("://") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported protocol",
            ));
        }
        let candidate = format!("https://{trimmed}");
        Self::parse(&candidate)
            .filter(|t| t.transport == TransportKind::Http)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid host"))
    }

    pub fn http_key(&self) -> Option<CredentialKey> {
        if self.transport == TransportKind::Http {
            CredentialKey::new(&self.protocol, &self.host).ok()
        } else {
            None
        }
    }

    pub fn display_origin(&self) -> String {
        if self.transport == TransportKind::Ssh {
            match &self.username_hint {
                Some(user) => format!("{user}@{}", self.host),
                None => format!("ssh://{}", self.host),
            }
        } else {
            format!("{}://{}", self.protocol, self.host)
        }
    }
}

fn normalize_host(raw: &str) -> Result<String, io::Error> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.contains(['\0', '\r', '\n', '/', '\\', '@', ' ', '\t']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid host"));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn validate_credential_field(value: &str, name: &str) -> Result<(), io::Error> {
    if value.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} cannot be empty"),
        ));
    }
    if value.contains(['\0', '\r', '\n']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} contains unsupported control characters"),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageMode {
    SessionOnly,
    GitHelper,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedAccountSummary {
    pub key: CredentialKey,
    pub username: String,
    pub persisted: bool,
}

struct SessionCredential {
    username: String,
    secret: Vec<u8>,
    persisted: bool,
}

impl SessionCredential {
    fn new(username: String, secret: String, persisted: bool) -> Self {
        Self {
            username,
            secret: secret.into_bytes(),
            persisted,
        }
    }

    fn secret_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.secret).ok()
    }
}

impl Drop for SessionCredential {
    fn drop(&mut self) {
        self.secret.fill(0);
        self.secret.clear();
    }
}

fn session_store() -> &'static RwLock<BTreeMap<CredentialKey, SessionCredential>> {
    static STORE: OnceLock<RwLock<BTreeMap<CredentialKey, SessionCredential>>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

fn active_ssh_store() -> &'static RwLock<Option<PathBuf>> {
    static SSH: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();
    SSH.get_or_init(|| RwLock::new(None))
}

fn helper_exe_override() -> &'static RwLock<Option<PathBuf>> {
    static EXE: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();
    EXE.get_or_init(|| RwLock::new(None))
}

#[doc(hidden)]
pub fn set_helper_exe_for_tests(path: Option<PathBuf>) {
    if let Ok(mut guard) = helper_exe_override().write() {
        *guard = path;
    }
}

fn helper_exe() -> Option<PathBuf> {
    if let Ok(guard) = helper_exe_override().read()
        && let Some(path) = guard.as_ref()
    {
        return Some(path.clone());
    }
    std::env::current_exe().ok()
}

pub fn set_session_credential(
    key: CredentialKey,
    username: String,
    secret: String,
    persisted: bool,
) -> Result<(), io::Error> {
    validate_credential_field(&username, "username")?;
    validate_credential_field(&secret, "password")?;
    let mut store = session_store()
        .write()
        .map_err(|_| io::Error::other("credential store poisoned"))?;
    store.insert(key, SessionCredential::new(username, secret, persisted));
    Ok(())
}

pub fn remove_session_credential(key: &CredentialKey) {
    if let Ok(mut store) = session_store().write() {
        store.remove(key);
    }
}

pub fn clear_session_credentials() {
    if let Ok(mut store) = session_store().write() {
        store.clear();
    }
}

pub fn list_session_accounts() -> Vec<SavedAccountSummary> {
    let Ok(store) = session_store().read() else {
        return Vec::new();
    };
    store
        .iter()
        .map(|(key, cred)| SavedAccountSummary {
            key: key.clone(),
            username: cred.username.clone(),
            persisted: cred.persisted,
        })
        .collect()
}

pub fn session_account_count() -> usize {
    session_store().read().map(|s| s.len()).unwrap_or(0)
}

pub fn set_ssh_identity(path: Option<PathBuf>) {
    if let Ok(mut guard) = active_ssh_store().write() {
        *guard = path.filter(|p| !p.as_os_str().is_empty());
    }
}

pub fn active_ssh_identity() -> Option<PathBuf> {
    active_ssh_store().read().ok().and_then(|g| g.clone())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialHelperOption {
    pub value: &'static str,
    pub label_key: &'static str,
}

const ALLOWED_HELPERS: &[&str] = &[
    "osxkeychain",
    "manager",
    "libsecret",
    "store",
    "cache --timeout=28800",
];

pub fn configured_credential_helpers(cwd: Option<&Path>) -> Vec<String> {
    let dir = cwd.unwrap_or_else(|| Path::new("."));
    let args = [
        OsStr::new("config"),
        OsStr::new("--get-all"),
        OsStr::new("credential.helper"),
    ];
    match execute_credential_command(dir, &args, None, true) {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

pub fn available_credential_helpers() -> Vec<CredentialHelperOption> {
    let mut options = Vec::new();
    if cfg!(target_os = "macos") {
        options.push(CredentialHelperOption {
            value: "osxkeychain",
            label_key: "credentials_helper_osxkeychain",
        });
    } else if cfg!(target_os = "windows") {
        options.push(CredentialHelperOption {
            value: "manager",
            label_key: "credentials_helper_manager",
        });
    } else {
        if has_git_helper_binary("git-credential-libsecret") {
            options.push(CredentialHelperOption {
                value: "libsecret",
                label_key: "credentials_helper_libsecret",
            });
        }
        if has_git_helper_binary("git-credential-manager") {
            options.push(CredentialHelperOption {
                value: "manager",
                label_key: "credentials_helper_manager",
            });
        }
    }
    options.push(CredentialHelperOption {
        value: "store",
        label_key: "credentials_helper_store",
    });
    if !cfg!(target_os = "windows") {
        options.push(CredentialHelperOption {
            value: "cache --timeout=28800",
            label_key: "credentials_helper_cache",
        });
    }
    options
}

fn has_git_helper_binary(binary: &str) -> bool {
    if let Ok(exec_path) = run(Path::new("."), &[OsStr::new("--exec-path")]) {
        let dir = PathBuf::from(String::from_utf8_lossy(&exec_path).trim());
        if dir.join(binary).is_file() {
            return true;
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if dir.join(binary).is_file() {
                return true;
            }
        }
    }
    false
}

pub fn configure_global_credential_helper(
    cwd: Option<&Path>,
    helper: &str,
) -> Result<(), GitError> {
    if !ALLOWED_HELPERS.contains(&helper) {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "unsupported credential helper").into(),
        );
    }
    let dir = cwd.unwrap_or_else(|| Path::new("."));
    let args = [
        OsStr::new("config"),
        OsStr::new("--global"),
        OsStr::new("credential.helper"),
        OsStr::new(helper),
    ];
    execute_credential_command(dir, &args, None, false)?.checked()?;
    Ok(())
}

pub fn approve_git_credential(
    cwd: Option<&Path>,
    key: &CredentialKey,
    username: &str,
    secret: &str,
) -> Result<(), GitError> {
    validate_credential_field(username, "username")?;
    validate_credential_field(secret, "password")?;
    let dir = cwd.unwrap_or_else(|| Path::new("."));
    let mut payload = format!(
        "protocol={}\nhost={}\nusername={username}\npassword={secret}\n\n",
        key.protocol, key.host
    )
    .into_bytes();
    let args = [OsStr::new("credential"), OsStr::new("approve")];
    let result = execute_credential_command(dir, &args, Some(&payload), false);
    payload.fill(0);
    result?.checked()?;
    Ok(())
}

pub fn reject_git_credential(
    cwd: Option<&Path>,
    key: &CredentialKey,
    username: Option<&str>,
) -> Result<(), GitError> {
    let dir = cwd.unwrap_or_else(|| Path::new("."));
    let mut payload = format!("protocol={}\nhost={}\n", key.protocol, key.host);
    if let Some(user) = username.filter(|u| !u.is_empty() && !u.contains(['\0', '\r', '\n'])) {
        payload.push_str(&format!("username={user}\n"));
    }
    payload.push('\n');
    let args = [OsStr::new("credential"), OsStr::new("reject")];
    execute_credential_command(dir, &args, Some(payload.as_bytes()), false)?.checked()?;
    Ok(())
}

/// Ask Git's configured credential helper whether a username is already stored for `key`.
/// Any returned secret is immediately wiped and discarded; only the username is returned.
pub fn probe_git_credential_username(
    cwd: Option<&Path>,
    key: &CredentialKey,
) -> Result<Option<String>, GitError> {
    let dir = cwd.unwrap_or_else(|| Path::new("."));
    let payload = format!("protocol={}\nhost={}\n\n", key.protocol, key.host);
    let args = [
        OsStr::new("-c"),
        OsStr::new("credential.interactive=never"),
        OsStr::new("credential"),
        OsStr::new("fill"),
    ];
    let mut output = execute_credential_command(dir, &args, Some(payload.as_bytes()), true)?;
    let username = if output.status.success() {
        std::str::from_utf8(&output.stdout).ok().and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("username="))
                .filter(|u| !u.is_empty())
                .map(str::to_owned)
        })
    } else {
        None
    };
    output.stdout.fill(0);
    Ok(username)
}

/// Sign in to an HTTPS Git remote host. Always registers the credential in session memory,
/// and optionally writes it to Git's credential helper.
pub fn sign_in_https(
    cwd: Option<&Path>,
    key: CredentialKey,
    username: String,
    secret: String,
    storage: StorageMode,
    configure_helper: Option<&str>,
) -> Result<SavedAccountSummary, GitError> {
    validate_credential_field(&username, "username")?;
    validate_credential_field(&secret, "password")?;
    let persisted = match storage {
        StorageMode::SessionOnly => false,
        StorageMode::GitHelper => {
            if let Some(helper) = configure_helper {
                configure_global_credential_helper(cwd, helper)?;
            }
            approve_git_credential(cwd, &key, &username, &secret)?;
            true
        }
    };
    set_session_credential(key.clone(), username.clone(), secret, persisted)?;
    Ok(SavedAccountSummary {
        key,
        username,
        persisted,
    })
}

pub fn sign_out_https(
    cwd: Option<&Path>,
    key: &CredentialKey,
    username: Option<&str>,
    erase_helper: bool,
) -> Result<(), GitError> {
    remove_session_credential(key);
    if erase_helper {
        reject_git_credential(cwd, key, username)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// SSH identity discovery & generation
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshKeyInfo {
    pub name: String,
    pub private_path: PathBuf,
    pub public_path: PathBuf,
    pub key_type: String,
    pub comment: String,
    pub public_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshAgentStatus {
    Available(usize),
    NoIdentities,
    Unavailable,
}

pub fn ssh_directory() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".ssh"))
}

pub fn discover_ssh_keys() -> Vec<SshKeyInfo> {
    let Some(dir) = ssh_directory() else {
        return Vec::new();
    };
    discover_ssh_keys_in(&dir)
}

pub(crate) fn discover_ssh_keys_in(dir: &Path) -> Vec<SshKeyInfo> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    for entry in entries.flatten() {
        let public_path = entry.path();
        if public_path.extension() != Some(OsStr::new("pub")) || !public_path.is_file() {
            continue;
        }
        let Some(stem) = public_path.file_stem() else {
            continue;
        };
        let private_path = dir.join(stem);
        if !private_path.is_file() {
            continue;
        }
        let Ok(content) = fs::read_to_string(&public_path) else {
            continue;
        };
        let Some(line) = content.lines().map(str::trim).find(|l| !l.is_empty()) else {
            continue;
        };
        let mut parts = line.split_whitespace();
        let Some(key_type) = parts.next() else {
            continue;
        };
        let Some(_key_blob) = parts.next() else {
            continue;
        };
        let comment = parts.collect::<Vec<_>>().join(" ");
        keys.push(SshKeyInfo {
            name: stem.to_string_lossy().into_owned(),
            private_path,
            public_path,
            key_type: key_type.to_owned(),
            comment,
            public_key: line.to_owned(),
        });
    }
    keys.sort_by(|a, b| a.name.cmp(&b.name));
    keys
}

pub fn ssh_agent_status() -> SshAgentStatus {
    if cfg!(unix) && std::env::var_os("SSH_AUTH_SOCK").is_none() {
        return SshAgentStatus::Unavailable;
    }
    let output = Command::new("ssh-add")
        .arg("-l")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output();
    match output {
        Ok(out) if out.status.success() => {
            let count = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count();
            if count > 0 {
                SshAgentStatus::Available(count)
            } else {
                SshAgentStatus::NoIdentities
            }
        }
        Ok(out) if out.status.code() == Some(1) => SshAgentStatus::NoIdentities,
        _ => SshAgentStatus::Unavailable,
    }
}

pub fn default_ssh_comment(cwd: Option<&Path>) -> String {
    let dir = cwd.unwrap_or_else(|| Path::new("."));
    for key in ["user.email", "user.name"] {
        if let Ok(bytes) = run(dir, &[OsStr::new("config"), OsStr::new(key)]) {
            let value = String::from_utf8_lossy(&bytes).trim().to_owned();
            if !value.is_empty() {
                return value;
            }
        }
    }
    String::new()
}

pub fn generate_ed25519_ssh_key(name: &str, comment: &str) -> Result<SshKeyInfo, io::Error> {
    let dir = ssh_directory()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home directory unavailable"))?;
    generate_ed25519_ssh_key_in(&dir, name, comment)
}

pub(crate) fn generate_ed25519_ssh_key_in(
    dir: &Path,
    name: &str,
    comment: &str,
) -> Result<SshKeyInfo, io::Error> {
    let name = name.trim();
    if name.is_empty()
        || name.starts_with('.')
        || name.starts_with('-')
        || name.contains(['/', '\\', '\0', '\r', '\n', ' '])
        || name.ends_with(".pub")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid SSH key name",
        ));
    }
    if comment.contains(['\0', '\r', '\n']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid SSH key comment",
        ));
    }
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let private_path = dir.join(name);
    let public_path = dir.join(format!("{name}.pub"));
    if private_path.exists() || public_path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "SSH key already exists",
        ));
    }
    let output = Command::new("ssh-keygen")
        .args(["-t", "ed25519", "-C", comment.trim(), "-N", "", "-f"])
        .arg(&private_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(io::Error::other(if stderr.is_empty() {
            "ssh-keygen failed".to_owned()
        } else {
            stderr
        }));
    }
    discover_ssh_keys_in(dir)
        .into_iter()
        .find(|key| key.private_path == private_path)
        .ok_or_else(|| io::Error::other("generated SSH key could not be read"))
}

// ---------------------------------------------------------------------------
// Per-invocation loopback credential bridge & child helper process
// ---------------------------------------------------------------------------

pub(super) struct CredentialBridge {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for CredentialBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Unblock accept() immediately without polling.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn generate_token() -> String {
    let mut hasher = Sha256::new();
    if let Ok(mut file) = fs::File::open("/dev/urandom") {
        let mut buf = [0u8; 32];
        if file.read_exact(&mut buf).is_ok() {
            hasher.update(buf);
        }
    }
    for _ in 0..8 {
        let state = RandomState::new();
        let mut h = state.build_hasher();
        h.write_u64(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0),
        );
        hasher.update(h.finish().to_le_bytes());
    }
    hasher.update(std::process::id().to_le_bytes());
    let now = Instant::now();
    hasher.update(format!("{now:?}").as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn handle_bridge_client(mut stream: TcpStream, expected_token: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(cloned) => cloned,
        Err(_) => return,
    });
    let mut token = String::new();
    let mut protocol = String::new();
    let mut host = String::new();
    if reader.read_line(&mut token).unwrap_or(0) == 0
        || reader.read_line(&mut protocol).unwrap_or(0) == 0
        || reader.read_line(&mut host).unwrap_or(0) == 0
    {
        return;
    }
    if !constant_time_eq(token.trim_end().as_bytes(), expected_token.as_bytes()) {
        return;
    }
    let Ok(key) = CredentialKey::new(protocol.trim(), host.trim()) else {
        return;
    };
    let response = {
        let Ok(store) = session_store().read() else {
            return;
        };
        store.get(&key).and_then(|cred| {
            let secret = cred.secret_str()?;
            Some(format!("username={}\npassword={secret}\n\n", cred.username))
        })
    };
    if let Some(body) = response {
        let _ = stream.write_all(body.as_bytes());
        let _ = stream.flush();
        // Wipe temporary response bytes.
        let mut bytes = body.into_bytes();
        bytes.fill(0);
    }
}

impl CredentialBridge {
    fn start(token: String) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let handle = thread::Builder::new()
            .name("patchfolio-credential-bridge".to_owned())
            .spawn(move || {
                while let Ok((stream, _)) = listener.accept() {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    handle_bridge_client(stream, &token);
                }
            })?;
        Ok(Self {
            addr,
            stop,
            handle: Some(handle),
        })
    }
}

/// Attach active SSH identity and/or in-memory HTTPS session credential bridge to a Git `Write`
/// command. When neither is configured, the command is left untouched.
pub(super) fn prepare_command(
    command: &mut Command,
    mode: Mode<'_>,
) -> io::Result<Option<CredentialBridge>> {
    if !matches!(mode, Mode::Write) {
        return Ok(None);
    }

    if let Some(ssh_key) = active_ssh_identity()
        && !command
            .get_envs()
            .any(|(k, v)| k == "GIT_SSH_COMMAND" && v.is_some())
    {
        command.env(ENV_SSH_IDENTITY, ssh_key).env(
            "GIT_SSH_COMMAND",
            "ssh -i \"$PATCHFOLIO_SSH_IDENTITY\" -o IdentitiesOnly=yes",
        );
    }

    let keys: Vec<CredentialKey> = session_store()
        .read()
        .map(|store| store.keys().cloned().collect())
        .unwrap_or_default();
    if keys.is_empty() {
        return Ok(None);
    }
    let Some(exe) = helper_exe() else {
        return Ok(None);
    };
    let token = generate_token();
    let bridge = CredentialBridge::start(token.clone())?;

    let mut count = existing_config_count(command);
    let helper_value = format!("!\"${ENV_HELPER_EXE}\" {HELPER_FLAG}");
    for key in keys {
        let cfg_key = key.git_config_key();
        // Reset prior helpers only for this signed-in host, then register Patchfolio's bridge.
        command.env(format!("GIT_CONFIG_KEY_{count}"), &cfg_key);
        command.env(format!("GIT_CONFIG_VALUE_{count}"), "");
        count += 1;
        command.env(format!("GIT_CONFIG_KEY_{count}"), &cfg_key);
        command.env(format!("GIT_CONFIG_VALUE_{count}"), &helper_value);
        count += 1;
    }
    command
        .env("GIT_CONFIG_COUNT", count.to_string())
        .env(ENV_ADDR, bridge.addr.to_string())
        .env(ENV_TOKEN, token)
        .env(ENV_HELPER_EXE, exe);

    Ok(Some(bridge))
}

fn existing_config_count(command: &Command) -> usize {
    for (k, v) in command.get_envs() {
        if k == "GIT_CONFIG_COUNT" {
            return v
                .and_then(OsStr::to_str)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    std::env::var("GIT_CONFIG_COUNT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// Entry point invoked at the start of `main()` before initializing the GUI.
/// Returns `true` when invoked as Git's internal credential helper subprocess.
pub fn maybe_run_helper_process() -> bool {
    let mut args = std::env::args_os();
    let _exe = args.next();
    if args.next().as_deref() != Some(OsStr::new(HELPER_FLAG)) {
        return false;
    }
    let operation = args.next();
    if operation.as_deref() != Some(OsStr::new("get")) {
        return true;
    }
    let _ = run_helper_get(io::stdin().lock(), io::stdout().lock());
    true
}

fn run_helper_get(mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let Ok(addr_str) = std::env::var(ENV_ADDR) else {
        return Ok(());
    };
    let Ok(token) = std::env::var(ENV_TOKEN) else {
        return Ok(());
    };
    let Ok(addr) = addr_str.parse::<SocketAddr>() else {
        return Ok(());
    };

    let mut protocol = None;
    let mut host = None;
    let mut line = String::new();
    let mut total_bytes = 0usize;
    while total_bytes < 64 * 1024 {
        line.clear();
        let read = input.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        total_bytes += read;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            match k {
                "protocol" => protocol = Some(v.to_owned()),
                "host" => host = Some(v.to_owned()),
                _ => {}
            }
        }
    }
    let (Some(protocol), Some(host)) = (protocol, host) else {
        return Ok(());
    };
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    writeln!(stream, "{token}")?;
    writeln!(stream, "{protocol}")?;
    writeln!(stream, "{host}")?;
    stream.flush()?;
    let _ = stream.shutdown(std::net::Shutdown::Write);

    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    if !response.is_empty() {
        output.write_all(&response)?;
        output.flush()?;
    }
    response.fill(0);
    Ok(())
}

/// Detect whether a GitError represents an authentication/identity failure that can be
/// recovered by signing in or configuring SSH identity.
pub fn is_auth_failure(error: &GitError, target: Option<&CredentialTarget>) -> bool {
    let GitError::Exit { diagnostic, .. } = error else {
        return false;
    };
    let text = diagnostic.to_ascii_lowercase();
    if [
        "authentication failed",
        "could not read username",
        "could not read password",
        "401",
        "terminal prompts disabled",
        "host key verification failed",
    ]
    .iter()
    .any(|needle| text.contains(needle))
    {
        return true;
    }
    if target.is_some_and(|t| t.transport == TransportKind::Ssh)
        && (text.contains("permission denied")
            || text.contains("could not read from remote repository"))
    {
        return true;
    }
    false
}

/// Inspect a repository's remote URL and return its safe, credential-stripped target.
pub fn remote_target(cwd: &Path, remote: &OsStr, push: bool) -> Option<CredentialTarget> {
    let mut args = vec![OsStr::new("remote"), OsStr::new("get-url")];
    if push {
        args.push(OsStr::new("--push"));
    }
    args.extend([OsStr::new("--"), remote]);
    let raw = run(cwd, &args).ok()?;
    let line = std::str::from_utf8(&raw).ok()?.lines().next()?;
    CredentialTarget::parse(line)
}

/// Discover configured remote targets across one or more repository/worktree roots.
/// Reads local Git config only (offline), prioritizes `origin`, strips credentials,
/// and deduplicates by `(transport, protocol, host)`.
pub fn discover_remote_targets(roots: &[PathBuf]) -> Vec<CredentialTarget> {
    let mut targets: Vec<CredentialTarget> = Vec::new();
    let mut index_by_key: BTreeMap<(bool, String, String), usize> = BTreeMap::new();
    let args = [
        OsStr::new("config"),
        OsStr::new("--null"),
        OsStr::new("--get-regexp"),
        OsStr::new(r"^remote\..*\.(url|pushurl)$"),
    ];

    for root in roots {
        let Ok(output) = super::execute(root, &args, Mode::OfflineRead, |_| {}) else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let mut origin_first = Vec::new();
        let mut others = Vec::new();
        for record in output.stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
            let mut parts = record.splitn(2, |&b| b == b'\n');
            let key = parts.next().unwrap_or_default();
            let value = parts.next().unwrap_or_default();
            let Ok(value_str) = std::str::from_utf8(value) else {
                continue;
            };
            let Some(target) = CredentialTarget::parse(value_str) else {
                continue;
            };
            if key.starts_with(b"remote.origin.") {
                origin_first.push(target);
            } else {
                others.push(target);
            }
        }
        for target in origin_first.into_iter().chain(others) {
            let dedup = (
                target.transport == TransportKind::Ssh,
                target.protocol.clone(),
                target.host.clone(),
            );
            if let Some(&idx) = index_by_key.get(&dedup) {
                if targets[idx].username_hint.is_none() && target.username_hint.is_some() {
                    targets[idx].username_hint = target.username_hint;
                }
            } else {
                index_by_key.insert(dedup, targets.len());
                targets.push(target);
            }
        }
    }
    targets
}

/// Read Git's configured `credential.username` (including per-URL `credential.<url>.username`)
/// for an HTTP/HTTPS credential key.
pub fn configured_credential_username(cwd: Option<&Path>, key: &CredentialKey) -> Option<String> {
    let dir = cwd.unwrap_or_else(|| Path::new("."));
    let origin = key.display_origin();
    let args = [
        OsStr::new("config"),
        OsStr::new("--get-urlmatch"),
        OsStr::new("credential.username"),
        OsStr::new(&origin),
    ];
    let output = super::execute(dir, &args, Mode::OfflineRead, |_| {}).ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!value.is_empty()).then_some(value)
}

/// Fallback username from Git's `user.name` (when it has no whitespace) or `user.email`.
pub fn default_git_username(cwd: Option<&Path>) -> Option<String> {
    let dir = cwd.unwrap_or_else(|| Path::new("."));
    if let Ok(output) = super::execute(
        dir,
        &[OsStr::new("config"), OsStr::new("user.name")],
        Mode::OfflineRead,
        |_| {},
    ) && output.status.success()
    {
        let name = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !name.is_empty() && !name.chars().any(char::is_whitespace) {
            return Some(name);
        }
    }
    if let Ok(output) = super::execute(
        dir,
        &[OsStr::new("config"), OsStr::new("user.email")],
        Mode::OfflineRead,
        |_| {},
    ) && output.status.success()
    {
        let email = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !email.is_empty() && !email.chars().any(char::is_whitespace) {
            return Some(email);
        }
    }
    None
}

/// Resolve the best default username for an HTTPS remote target using project/Git config:
/// 1. Active Patchfolio session account for the host
/// 2. Username present in the remote URL
/// 3. Username stored in Git's credential helper (non-interactive, secret discarded)
/// 4. Git `credential.<url>.username` / `credential.username`
/// 5. Single-token `user.name` or `user.email`
pub fn resolve_default_username(cwd: Option<&Path>, target: &CredentialTarget) -> Option<String> {
    let key = target.http_key()?;
    if let Ok(store) = session_store().read()
        && let Some(existing) = store.get(&key)
    {
        return Some(existing.username.clone());
    }
    if let Some(hint) = target.username_hint.as_deref().filter(|u| !u.is_empty()) {
        return Some(hint.to_owned());
    }
    if let Ok(Some(saved)) = probe_git_credential_username(cwd, &key) {
        return Some(saved);
    }
    if let Some(configured) = configured_credential_username(cwd, &key) {
        return Some(configured);
    }
    default_git_username(cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_ssh_and_scp_remotes_without_retaining_passwords() {
        let https = CredentialTarget::parse("https://alice:topsecret@GitHub.COM:8443/org/repo.git")
            .unwrap();
        assert_eq!(https.transport, TransportKind::Http);
        assert_eq!(https.protocol, "https");
        assert_eq!(https.host, "github.com:8443");
        assert_eq!(https.username_hint.as_deref(), Some("alice"));
        assert!(!format!("{https:?}").contains("topsecret"));

        let scp = CredentialTarget::parse("git@gitlab.example.com:team/app.git").unwrap();
        assert_eq!(scp.transport, TransportKind::Ssh);
        assert_eq!(scp.protocol, "ssh");
        assert_eq!(scp.host, "gitlab.example.com");
        assert_eq!(scp.username_hint.as_deref(), Some("git"));

        let ssh_url = CredentialTarget::parse("ssh://deploy@git.corp:2222/repo.git").unwrap();
        assert_eq!(ssh_url.transport, TransportKind::Ssh);
        assert_eq!(ssh_url.host, "git.corp:2222");
        assert_eq!(ssh_url.username_hint.as_deref(), Some("deploy"));

        let bare = CredentialTarget::parse_http_input("git.company.com").unwrap();
        assert_eq!(bare.protocol, "https");
        assert_eq!(bare.host, "git.company.com");

        assert!(CredentialTarget::parse("/local/path/repo.git").is_none());
        assert!(CredentialTarget::parse("C:\\repos\\app").is_none());
        assert!(CredentialTarget::parse("ext::sh -c evil").is_none());
    }

    #[test]
    fn bridge_serves_matching_host_and_rejects_wrong_token_or_host() {
        let key = CredentialKey::new("https", "bridge-unit.example.test").unwrap();
        set_session_credential(
            key.clone(),
            "octocat".to_owned(),
            "tok_unit_secret".to_owned(),
            false,
        )
        .unwrap();

        let token = generate_token();
        let bridge = CredentialBridge::start(token.clone()).unwrap();

        // Matching token & host receives credential.
        let mut ok_stream = TcpStream::connect(bridge.addr).unwrap();
        writeln!(ok_stream, "{token}").unwrap();
        writeln!(ok_stream, "https").unwrap();
        writeln!(ok_stream, "bridge-unit.example.test").unwrap();
        ok_stream.flush().unwrap();
        let mut resp = String::new();
        ok_stream.read_to_string(&mut resp).unwrap();
        assert_eq!(resp, "username=octocat\npassword=tok_unit_secret\n\n");

        // Wrong token receives empty response.
        let mut bad_token = TcpStream::connect(bridge.addr).unwrap();
        writeln!(bad_token, "wrong-token").unwrap();
        writeln!(bad_token, "https").unwrap();
        writeln!(bad_token, "bridge-unit.example.test").unwrap();
        bad_token.flush().unwrap();
        let mut empty = String::new();
        bad_token.read_to_string(&mut empty).unwrap();
        assert!(empty.is_empty());

        // Different host receives empty response.
        let mut other_host = TcpStream::connect(bridge.addr).unwrap();
        writeln!(other_host, "{token}").unwrap();
        writeln!(other_host, "https").unwrap();
        writeln!(other_host, "other.example.test").unwrap();
        other_host.flush().unwrap();
        let mut empty2 = String::new();
        other_host.read_to_string(&mut empty2).unwrap();
        assert!(empty2.is_empty());

        remove_session_credential(&key);
    }

    #[test]
    fn ssh_key_generation_validates_names_and_discovers_generated_key() {
        let dir = tempfile::tempdir().unwrap();
        assert!(generate_ed25519_ssh_key_in(dir.path(), "../escape", "").is_err());
        assert!(generate_ed25519_ssh_key_in(dir.path(), "-bad", "").is_err());
        assert!(generate_ed25519_ssh_key_in(dir.path(), "key.pub", "").is_err());

        // Only run ssh-keygen when available on PATH.
        if Command::new("ssh-keygen")
            .arg("-V")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
        {
            let info =
                generate_ed25519_ssh_key_in(dir.path(), "id_ed25519_test", "qa@example.invalid")
                    .unwrap();
            assert_eq!(info.name, "id_ed25519_test");
            assert_eq!(info.key_type, "ssh-ed25519");
            assert_eq!(info.comment, "qa@example.invalid");
            assert!(info.public_key.starts_with("ssh-ed25519 "));
            assert!(
                generate_ed25519_ssh_key_in(dir.path(), "id_ed25519_test", "qa@example.invalid")
                    .is_err()
            );
            let found = discover_ssh_keys_in(dir.path());
            assert_eq!(found, vec![info]);
        }
    }

    #[test]
    fn discovers_project_remotes_and_resolves_configured_default_username() {
        let fixture = crate::git::support::GitFixture::new();
        fixture.git(
            &fixture.repo,
            [
                "remote",
                "add",
                "backup",
                "https://backup.example.test/team/repo.git",
            ],
        );
        fixture.git(
            &fixture.repo,
            [
                "remote",
                "add",
                "origin",
                "https://git.corp.example:8443/org/app.git",
            ],
        );
        fixture.git(
            &fixture.repo,
            [
                "config",
                "credential.https://git.corp.example:8443.username",
                "corp-dev",
            ],
        );
        fixture.git(&fixture.repo, ["config", "user.name", "Jane Doe"]);
        fixture.git(&fixture.repo, ["config", "user.email", "jane@example.test"]);

        let discovered = discover_remote_targets(std::slice::from_ref(&fixture.repo));
        assert_eq!(discovered.len(), 2);
        // `origin` is prioritized ahead of secondary remotes.
        assert_eq!(
            discovered[0].display_origin(),
            "https://git.corp.example:8443"
        );
        assert_eq!(
            discovered[1].display_origin(),
            "https://backup.example.test"
        );

        // Host with explicit credential.<url>.username picks that username.
        assert_eq!(
            resolve_default_username(Some(&fixture.repo), &discovered[0]).as_deref(),
            Some("corp-dev")
        );
        // Host without explicit credential.username skips multi-word user.name and uses user.email.
        assert_eq!(
            resolve_default_username(Some(&fixture.repo), &discovered[1]).as_deref(),
            Some("jane@example.test")
        );
    }
}
