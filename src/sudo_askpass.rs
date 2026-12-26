//! Process-wide `SUDO_ASKPASS` bridge for headless daemon and piped commands.
//!
//! Fedora/RHEL default to `timestamp_type=tty`; when `kiko-server` runs detached
//! via `setsid()` with no controlling TTY, `sudo` falls back to `ppid` caching.
//! A command run inside `sh -c "sudo dnf ... | tail"` forks `sudo` under `sh`,
//! missing the `ppid` ticket cached on the daemon. This bridge keeps the verified
//! password in memory (zeroized on drop/expiry/clear) with a 5-minute sliding TTL,
//! serves it only over a `0600` Unix socket inside a `0700` dir after peer-UID
//! verification, and prepends a tiny `sudo` shim to `PATH` so nested/piped `sudo`
//! invocations pass `-A` transparently.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SLIDING_TTL: Duration = Duration::from_secs(300);

static SEQ: AtomicU64 = AtomicU64::new(0);
static BRIDGE: OnceLock<Mutex<Option<ActiveBridge>>> = OnceLock::new();

fn bridge_slot() -> &'static Mutex<Option<ActiveBridge>> {
    BRIDGE.get_or_init(|| Mutex::new(None))
}

struct ZeroizingString(String);

impl ZeroizingString {
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl Drop for ZeroizingString {
    fn drop(&mut self) {
        // SAFETY: overwriting UTF-8 buffer with NUL bytes preserves validity.
        unsafe {
            for b in self.0.as_bytes_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        self.0.clear();
    }
}

struct SecretState {
    password: ZeroizingString,
    last_used: Instant,
    ttl: Duration,
}

impl SecretState {
    fn take_if_valid(&mut self) -> Option<String> {
        if self.last_used.elapsed() <= self.ttl {
            self.last_used = Instant::now();
            Some(self.password.as_str().to_string())
        } else {
            None
        }
    }
}

struct ActiveBridge {
    shim_dir: PathBuf,
    askpass_path: PathBuf,
    secret: std::sync::Arc<Mutex<Option<SecretState>>>,
    listener_task: tokio::task::AbortHandle,
}

impl ActiveBridge {
    fn is_valid_and_touch(&self) -> bool {
        let Ok(mut guard) = self.secret.lock() else {
            return false;
        };
        if let Some(ref mut st) = *guard {
            if st.last_used.elapsed() <= st.ttl {
                st.last_used = Instant::now();
                return true;
            }
            *guard = None;
        }
        false
    }
}

impl Drop for ActiveBridge {
    fn drop(&mut self) {
        self.listener_task.abort();
        if let Ok(mut guard) = self.secret.lock() {
            *guard = None;
        }
        let _ = fs::remove_dir_all(&self.shim_dir);
    }
}

/// Fast synchronous entrypoint invoked before `#[tokio::main]` and CLI parsing.
/// Handles `<self> __sudo-askpass <unix-socket-path>`.
pub fn maybe_run_from_args() -> Option<i32> {
    let mut args = std::env::args_os();
    let _exe = args.next()?;
    let cmd = args.next()?;
    if cmd != "__sudo-askpass" {
        return None;
    }
    let Some(sock) = args.next() else {
        return Some(1);
    };
    #[cfg(unix)]
    {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;
        let Ok(mut stream) = UnixStream::connect(Path::new(&sock)) else {
            return Some(1);
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let mut buf = Vec::with_capacity(128);
        if stream.read_to_end(&mut buf).is_err() || buf.is_empty() {
            for b in &mut buf {
                unsafe { std::ptr::write_volatile(b, 0) };
            }
            return Some(1);
        }
        let ok = std::io::stdout()
            .write_all(&buf)
            .and_then(|_| std::io::stdout().flush())
            .is_ok();
        for b in &mut buf {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        Some(if ok { 0 } else { 1 })
    }
    #[cfg(not(unix))]
    {
        let _ = sock;
        Some(1)
    }
}

fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn find_real_sudo(exclude_dir: &Path) -> PathBuf {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir == exclude_dir {
                continue;
            }
            let cand = dir.join("sudo");
            if cand.is_file() {
                return cand;
            }
        }
    }
    PathBuf::from("/usr/bin/sudo")
}

fn create_private_dir() -> Result<PathBuf> {
    let base = dirs::runtime_dir()
        .map(|d| d.join("kiko"))
        .unwrap_or_else(std::env::temp_dir);
    let _ = fs::create_dir_all(&base);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = base.join(format!("sudo_{}_{}", std::process::id(), id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).with_context(|| format!("Failed creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

#[cfg(unix)]
fn write_exec_script(path: &Path, body: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Returns true if a verified sudo credential is currently active (and extends its sliding TTL).
pub fn has_active_credential() -> bool {
    let Ok(mut slot) = bridge_slot().lock() else {
        return false;
    };
    let valid = slot
        .as_ref()
        .is_some_and(ActiveBridge::is_valid_and_touch);
    if !valid && slot.is_some() {
        *slot = None;
    }
    valid
}

/// Stores a verified sudo password in the process-wide in-memory askpass bridge.
pub fn store_verified_password(password: String) -> Result<()> {
    store_verified_password_with_ttl(password, SLIDING_TTL)
}

#[cfg(unix)]
fn create_bridge(password: String, ttl: Duration) -> Result<ActiveBridge> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use tokio::io::AsyncWriteExt;
    use tokio::net::UnixListener;

    let shim_dir = create_private_dir()?;
    let expected_uid = fs::metadata(&shim_dir)?.uid();
    let sock_path = shim_dir.join("ask.sock");
    let askpass_path = shim_dir.join("askpass");
    let sudo_shim_path = shim_dir.join("sudo");
    let real_sudo = find_real_sudo(&shim_dir);
    let exe = std::env::current_exe().context("Could not determine current executable")?;

    let listener = UnixListener::bind(&sock_path)
        .with_context(|| format!("Failed binding {}", sock_path.display()))?;
    fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600))?;

    let askpass_body = format!(
        "#!/bin/sh\nexec {} __sudo-askpass {}\n",
        sh_single_quote(&exe.to_string_lossy()),
        sh_single_quote(&sock_path.to_string_lossy()),
    );
    write_exec_script(&askpass_path, &askpass_body)?;

    let real_q = sh_single_quote(&real_sudo.to_string_lossy());
    let shim_body = format!(
        "#!/bin/sh\n\
         for a in \"$@\"; do\n\
           case \"$a\" in\n\
             -n|-S|-A|-k|-K|-h|-V|--non-interactive|--stdin|--askpass|--reset-timestamp|--remove-timestamp|--help|--version)\n\
               exec {real_q} \"$@\"\n\
               ;;\n\
             --)\n\
               break\n\
               ;;\n\
           esac\n\
         done\n\
         exec {real_q} -A \"$@\"\n"
    );
    write_exec_script(&sudo_shim_path, &shim_body)?;

    let secret = std::sync::Arc::new(Mutex::new(Some(SecretState {
        password: ZeroizingString(password),
        last_used: Instant::now(),
        ttl,
    })));
    let secret_bg = std::sync::Arc::clone(&secret);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let peer_ok = stream
                .peer_cred()
                .map(|c| c.uid() == expected_uid)
                .unwrap_or(false);
            if !peer_ok {
                continue;
            }
            let maybe_pw = secret_bg
                .lock()
                .ok()
                .and_then(|mut g| g.as_mut().and_then(SecretState::take_if_valid));
            if let Some(mut pw) = maybe_pw {
                let mut out = pw.clone();
                out.push('\n');
                let _ = stream.write_all(out.as_bytes()).await;
                let _ = stream.shutdown().await;
                unsafe {
                    for b in out.as_bytes_mut() {
                        std::ptr::write_volatile(b, 0);
                    }
                    for b in pw.as_bytes_mut() {
                        std::ptr::write_volatile(b, 0);
                    }
                }
            }
        }
    });

    Ok(ActiveBridge {
        shim_dir,
        askpass_path,
        secret,
        listener_task: task.abort_handle(),
    })
}

fn store_verified_password_with_ttl(password: String, ttl: Duration) -> Result<()> {
    #[cfg(not(unix))]
    {
        let _ = (password, ttl);
        return Ok(());
    }
    #[cfg(unix)]
    {
        let mut slot = bridge_slot()
            .lock()
            .map_err(|_| anyhow::anyhow!("sudo bridge lock poisoned"))?;

        if let Some(ref b) = *slot {
            if let Ok(mut sec) = b.secret.lock() {
                *sec = Some(SecretState {
                    password: ZeroizingString(password),
                    last_used: Instant::now(),
                    ttl,
                });
                return Ok(());
            }
        }

        *slot = Some(create_bridge(password, ttl)?);
        Ok(())
    }
}

fn active_env_pair() -> Option<(PathBuf, PathBuf)> {
    let mut slot = bridge_slot().lock().ok()?;
    let b = slot.as_ref()?;
    if b.is_valid_and_touch() {
        Some((b.shim_dir.clone(), b.askpass_path.clone()))
    } else {
        *slot = None;
        None
    }
}

fn prepend_path(shim_dir: &Path) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![shim_dir.to_path_buf()];
    paths.extend(std::env::split_paths(&existing).filter(|p| p != shim_dir));
    std::env::join_paths(paths).unwrap_or_else(|_| shim_dir.as_os_str().to_os_string())
}

pub fn apply_env_tokio(cmd: &mut tokio::process::Command) {
    if let Some((shim_dir, askpass)) = active_env_pair() {
        cmd.env("SUDO_ASKPASS", askpass);
        cmd.env("PATH", prepend_path(&shim_dir));
    }
}

pub fn apply_env_std(cmd: &mut std::process::Command) {
    if let Some((shim_dir, askpass)) = active_env_pair() {
        cmd.env("SUDO_ASKPASS", askpass);
        cmd.env("PATH", prepend_path(&shim_dir));
    }
}

/// Returns a `std::process::Command` for `sudo` wired to the active askpass shim when available.
pub fn sudo_std_command() -> std::process::Command {
    let mut cmd = std::process::Command::new("sudo");
    apply_env_std(&mut cmd);
    cmd
}

/// Zeroizes any cached sudo password, stops the socket listener, and removes the shim directory.
pub fn clear() {
    if let Ok(mut slot) = bridge_slot().lock() {
        *slot = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn single_quote_escapes_embedded_quotes() {
        assert_eq!(sh_single_quote("/tmp/a'b c"), "'/tmp/a'\"'\"'b c'");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uds_askpass_serves_secret_enforces_perms_ttl_and_clears() {
        use tokio::io::AsyncReadExt;
        use tokio::net::UnixStream;

        let bridge = create_bridge("s3cr3t!".to_string(), Duration::from_secs(60)).unwrap();
        assert!(bridge.is_valid_and_touch());

        let shim_dir = bridge.shim_dir.clone();
        let askpass = bridge.askpass_path.clone();
        let sock = shim_dir.join("ask.sock");
        let dir_mode = fs::metadata(&shim_dir).unwrap().permissions().mode() & 0o777;
        let sock_mode = fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        let ask_mode = fs::metadata(&askpass).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(sock_mode, 0o600);
        assert_eq!(ask_mode, 0o700);

        let mut s = UnixStream::connect(&sock).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert_eq!(out, "s3cr3t!\n");

        // Now verify sliding TTL expiry stops serving secret.
        {
            let mut sec = bridge.secret.lock().unwrap();
            *sec = Some(SecretState {
                password: ZeroizingString("temp".to_string()),
                last_used: Instant::now(),
                ttl: Duration::from_millis(60),
            });
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        let mut s2 = UnixStream::connect(&sock).await.unwrap();
        let mut out2 = String::new();
        s2.read_to_string(&mut out2).await.unwrap();
        assert!(out2.is_empty());
        assert!(!bridge.is_valid_and_touch());

        drop(bridge);
        assert!(!shim_dir.exists());
    }
}
