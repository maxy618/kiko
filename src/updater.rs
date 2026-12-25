use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

const REPO: &str = "maxy618/kiko";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub version: String,
    pub asset_name: String,
    pub tarball_url: String,
    pub sha_url: Option<String>,
}

#[derive(Default)]
pub struct UpdateProgress {
    pub downloaded: AtomicU64,
    pub total: AtomicU64,
}

impl UpdateProgress {
    pub fn snapshot(&self) -> (u64, u64, u8) {
        let dl = self.downloaded.load(Ordering::Relaxed);
        let tot = self.total.load(Ordering::Relaxed);
        let pct = if tot > 0 {
            ((dl.saturating_mul(100)) / tot).min(100) as u8
        } else {
            0
        };
        (dl, tot, pct)
    }
}

pub fn is_disabled() -> bool {
    matches!(
        std::env::var("KIKO_NO_AUTO_UPDATE")
            .unwrap_or_default()
            .trim()
            .to_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

pub fn can_self_update() -> bool {
    let Ok(target) = std::env::current_exe() else {
        return false;
    };
    let resolved = fs::canonicalize(&target).unwrap_or(target);
    if is_dev_build_path(&resolved) {
        return false;
    }
    resolved.parent().is_some_and(dir_is_writable)
}

fn resolve_writable_exe() -> Result<PathBuf> {
    let raw_target = std::env::current_exe().context("Could not determine kiko binary path")?;
    let target = fs::canonicalize(&raw_target).unwrap_or(raw_target);
    if is_dev_build_path(&target) {
        return Err(anyhow!(
            "Running from a cargo target directory ({}).",
            target.display()
        ));
    }
    let exe_dir = target
        .parent()
        .ok_or_else(|| anyhow!("Invalid binary directory: {}", target.display()))?;
    if !dir_is_writable(exe_dir) {
        return Err(anyhow!(
            "Directory {} is not writable; update kiko with your package manager or install.sh.",
            exe_dir.display()
        ));
    }
    Ok(target)
}

/// Checks for a newer GitHub release via `releases/latest` redirect header,
/// falling back to the GitHub REST API if needed.
pub async fn check_latest_release() -> Result<Option<ReleaseInfo>> {
    #[cfg(debug_assertions)]
    if let Ok(fake) = std::env::var("KIKO_FAKE_UPDATE_VERSION") {
        let trimmed = fake.trim();
        if !trimmed.is_empty() && is_newer(trimmed, CURRENT_VERSION) {
            let v = trimmed.trim_start_matches(['v', 'V']).to_string();
            let asset_name = asset_name_for_arch(std::env::consts::ARCH)
                .unwrap_or("kiko-x86_64-unknown-linux-musl.tar.gz")
                .to_string();
            return Ok(Some(ReleaseInfo {
                version: v,
                tarball_url: format!("https://github.com/{REPO}/releases/latest/download/{asset_name}"),
                sha_url: Some(format!("https://github.com/{REPO}/releases/latest/download/{asset_name}.sha256")),
                asset_name,
            }));
        }
    }

    let Some(asset_name) = asset_name_for_arch(std::env::consts::ARCH) else {
        return Ok(None);
    };

    // Fast path: redirect header on github.com/.../releases/latest (no API rate limit)
    if let Ok(no_redir) = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(4))
        .user_agent(format!("kiko/{CURRENT_VERSION}"))
        .build()
    {
        let web_url = format!("https://github.com/{REPO}/releases/latest");
        if let Ok(resp) = no_redir.get(&web_url).send().await {
            if resp.status().is_redirection() {
                if let Some(loc) = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                {
                    if let Some(tag) = parse_tag_from_location(loc) {
                        if !is_newer(&tag, CURRENT_VERSION) {
                            return Ok(None);
                        }
                        let v = tag.trim_start_matches(['v', 'V']).to_string();
                        return Ok(Some(ReleaseInfo {
                            version: v,
                            tarball_url: format!(
                                "https://github.com/{REPO}/releases/download/{tag}/{asset_name}"
                            ),
                            sha_url: Some(format!(
                                "https://github.com/{REPO}/releases/download/{tag}/{asset_name}.sha256"
                            )),
                            asset_name: asset_name.to_string(),
                        }));
                    }
                }
            }
        }
    }

    // Fallback: GitHub REST API
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(8))
        .user_agent(format!("kiko/{CURRENT_VERSION}"))
        .build()
        .context("Failed creating HTTP client")?;
    let api_url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = client.get(&api_url).send().await.context("Release check failed")?;
    if resp.status().as_u16() == 404 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(anyhow!("GitHub API returned HTTP {}", resp.status()));
    }
    let release: Value = resp.json().await.context("Invalid GitHub release JSON")?;
    let tag = release
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if tag.is_empty() || !is_newer(tag, CURRENT_VERSION) {
        return Ok(None);
    }

    let assets = release
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("Release has no assets"))?;
    let Some(tarball_url) = assets
        .iter()
        .find(|a| a.get("name").and_then(|n| n.as_str()) == Some(asset_name))
        .and_then(|a| a.get("browser_download_url"))
        .and_then(|u| u.as_str())
        .map(String::from)
    else {
        return Ok(None);
    };
    let sha_name = format!("{asset_name}.sha256");
    let sha_url = assets
        .iter()
        .find(|a| a.get("name").and_then(|n| n.as_str()) == Some(sha_name.as_str()))
        .and_then(|a| a.get("browser_download_url"))
        .and_then(|u| u.as_str())
        .map(String::from);

    Ok(Some(ReleaseInfo {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        asset_name: asset_name.to_string(),
        tarball_url,
        sha_url,
    }))
}

/// Streams, verifies SHA-256, smoke-tests, and atomically replaces the running `kiko` binary.
pub async fn download_and_apply_update(
    release: &ReleaseInfo,
    progress: Arc<UpdateProgress>,
) -> Result<String> {
    let target = resolve_writable_exe()?;
    let exe_dir = target
        .parent()
        .context("Executable has no parent directory")?
        .to_path_buf();

    let client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(300))
        .tcp_keepalive(Duration::from_secs(15))
        .pool_max_idle_per_host(0)
        .user_agent(format!("kiko/{CURRENT_VERSION}"))
        .build()
        .context("Failed creating HTTP client")?;

    let pid = std::process::id();
    let work_dir = exe_dir.join(format!(".kiko.tmp.{pid}"));
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir).context("Failed creating temp update dir")?;

    let extracted = match download_extract_verify(&client, &work_dir, release, &progress).await {
        Ok(p) => p,
        Err(e) => {
            let _ = fs::remove_dir_all(&work_dir);
            return Err(e);
        }
    };

    let staged_path = exe_dir.join(format!(".kiko.update.{pid}"));
    let _ = fs::remove_file(&staged_path);
    if let Err(e) = fs::rename(&extracted, &staged_path) {
        let _ = fs::remove_dir_all(&work_dir);
        return Err(e.into());
    }
    let _ = fs::remove_dir_all(&work_dir);

    // Atomic replacement: unlink+rename fallback avoids ETXTBSY on Linux filesystems
    if let Err(first_err) = fs::rename(&staged_path, &target) {
        let old_bak = exe_dir.join(format!(".kiko.old.{pid}"));
        let _ = fs::remove_file(&old_bak);
        if fs::rename(&target, &old_bak).is_ok() {
            match fs::rename(&staged_path, &target) {
                Ok(()) => {
                    let _ = fs::remove_file(&old_bak);
                }
                Err(e) => {
                    let _ = fs::rename(&old_bak, &target);
                    let _ = fs::remove_file(&staged_path);
                    return Err(e.into());
                }
            }
        } else {
            let _ = fs::remove_file(&staged_path);
            return Err(first_err.into());
        }
    }

    Ok(format!("updated kiko v{CURRENT_VERSION} -> v{}", release.version))
}

async fn download_extract_verify(
    client: &Client,
    work_dir: &Path,
    release: &ReleaseInfo,
    progress: &Arc<UpdateProgress>,
) -> Result<PathBuf> {
    use std::io::Write;
    let tar_path = work_dir.join(&release.asset_name);

    let mut resp = client
        .get(&release.tarball_url)
        .send()
        .await
        .context("Failed downloading release archive")?
        .error_for_status()
        .context("Release archive download returned error status")?;

    let total = resp.content_length().unwrap_or(0);
    progress.downloaded.store(0, Ordering::Relaxed);
    progress.total.store(total, Ordering::Relaxed);

    let mut file = fs::File::create(&tar_path).context("Failed creating temp archive")?;
    let mut written = 0u64;
    while let Some(chunk) = resp.chunk().await.context("Download stream error")? {
        file.write_all(&chunk).context("Disk write failed")?;
        written = written.saturating_add(chunk.len() as u64);
        progress.downloaded.store(written, Ordering::Relaxed);
    }
    file.flush().ok();

    if let Some(ref s_url) = release.sha_url {
        let sr = client
            .get(s_url)
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .context("Failed downloading release SHA-256 checksum")?;
        if !sr.status().is_success() {
            return Err(anyhow!("Checksum endpoint returned HTTP {}", sr.status()));
        }
        let sha_text = sr.text().await.context("Failed reading release checksum")?;
        let expected = sha_text
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(anyhow!("Invalid SHA-256 checksum format for {}", release.asset_name));
        }
        let actual = compute_sha256(&tar_path)?;
        if actual != expected {
            return Err(anyhow!("Checksum mismatch for {}", release.asset_name));
        }
    } else {
        return Err(anyhow!(
            "Release {} is missing its SHA-256 checksum asset; refusing unverified update",
            release.version
        ));
    }

    let status = Command::new("tar")
        .arg("-xzf")
        .arg(&tar_path)
        .arg("-C")
        .arg(work_dir)
        .status()
        .context("Failed running tar to extract update")?;
    if !status.success() {
        return Err(anyhow!("tar exited with {status}"));
    }

    let bin_path = work_dir.join("kiko");
    if !bin_path.is_file() {
        return Err(anyhow!("Extracted archive did not contain `kiko` binary"));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&bin_path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&bin_path, perms)?;
    }

    let smoke = Command::new(&bin_path)
        .arg("--version")
        .output()
        .context("Smoke test failed to start downloaded binary")?;
    let stdout = String::from_utf8_lossy(&smoke.stdout);
    if !smoke.status.success() || !stdout.to_lowercase().contains("kiko") {
        return Err(anyhow!("Downloaded binary failed --version smoke test"));
    }

    Ok(bin_path)
}

/// Manual `kiko update` command.
pub async fn run_manual_update() -> Result<()> {
    if let Err(err) = resolve_writable_exe() {
        let msg = err.to_string();
        if msg.contains("cargo target directory") {
            println!("{msg} Skipping self-update.");
            return Ok(());
        }
        return Err(err);
    }

    println!("Checking github.com/{REPO} for updates (current: v{CURRENT_VERSION})...");
    match check_latest_release().await? {
        Some(release) => {
            println!("Downloading kiko v{}...", release.version);
            let progress = Arc::new(UpdateProgress::default());
            let msg = download_and_apply_update(&release, progress).await?;
            println!("{msg}");
        }
        None => {
            println!("kiko v{CURRENT_VERSION} is already up to date.");
        }
    }
    Ok(())
}

fn parse_tag_from_location(loc: &str) -> Option<String> {
    let (_, tail) = loc.split_once("/releases/tag/")?;
    let tag = tail.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

fn compute_sha256(path: &Path) -> Result<String> {
    let out = Command::new("sha256sum")
        .arg(path)
        .output()
        .context("sha256sum command failed")?;
    if !out.status.success() {
        return Err(anyhow!("sha256sum returned non-zero status"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase())
}

fn asset_name_for_arch(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" => Some("kiko-x86_64-unknown-linux-musl.tar.gz"),
        "aarch64" => Some("kiko-aarch64-unknown-linux-musl.tar.gz"),
        _ => None,
    }
}

fn parse_semver_full(s: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let trimmed = s.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next()?;
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
        _ => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch, pre))
}

#[allow(dead_code)]
fn parse_semver(s: &str) -> Option<(u64, u64, u64)> {
    let (ma, mi, pa, _) = parse_semver_full(s)?;
    Some((ma, mi, pa))
}

pub fn is_newer(remote: &str, local: &str) -> bool {
    match (parse_semver_full(remote), parse_semver_full(local)) {
        (Some((rma, rmi, rpa, rpre)), Some((lma, lmi, lpa, lpre))) => {
            if (rma, rmi, rpa) != (lma, lmi, lpa) {
                return (rma, rmi, rpa) > (lma, lmi, lpa);
            }
            match (rpre, lpre) {
                (None, Some(_)) => true,
                (Some(_), None) => false,
                (Some(rp), Some(lp)) => rp > lp,
                (None, None) => false,
            }
        }
        _ => false,
    }
}

fn is_dev_build_path(exe: &Path) -> bool {
    let s = exe.to_string_lossy();
    s.contains("/target/debug/") || s.contains("/target/release/")
}

fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".kiko.wprobe.{}", std::process::id()));
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer("v0.1.1", "0.1.0"));
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("invalid", "0.1.0"));
    }

    #[test]
    fn parses_tag_from_redirect_location() {
        assert_eq!(
            parse_tag_from_location("https://github.com/maxy618/kiko/releases/tag/v1.0.0").as_deref(),
            Some("v1.0.0")
        );
        assert_eq!(
            parse_tag_from_location("https://github.com/maxy618/kiko/releases/tag/v1.2.3?ref=x").as_deref(),
            Some("v1.2.3")
        );
        assert_eq!(parse_tag_from_location("https://github.com/maxy618/kiko/releases"), None);
    }

    #[test]
    fn asset_name_matches_arch() {
        assert_eq!(
            asset_name_for_arch("x86_64"),
            Some("kiko-x86_64-unknown-linux-musl.tar.gz")
        );
        assert_eq!(
            asset_name_for_arch("aarch64"),
            Some("kiko-aarch64-unknown-linux-musl.tar.gz")
        );
        assert_eq!(asset_name_for_arch("riscv64"), None);
    }

    #[test]
    fn semver_prerelease_and_short_version_edge_cases() {
        assert!(is_newer("V2.0.0", "1.9.9"));
        assert!(is_newer("1.1", "1.0.9"));
        assert!(!is_newer("1.0.0-rc1", "1.0.0"));
        assert!(!is_newer("", "1.0.0"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(is_newer("2.3.0", "2.3.0-rc1"));
        assert!(!is_newer("2.3.0-rc1", "2.3.0"));
        assert_eq!(parse_semver("v1.2.3+build.4"), Some((1, 2, 3)));
    }
}
