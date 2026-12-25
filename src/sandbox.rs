//! Workspace and capability sandbox enforcement backed by `kiko_protocol::SandboxPolicy`.
//!
//! Used by `kiko-server` (and future Android/iOS embedded builds) to jail file
//! reads/writes/patches and restrict shell commands to an isolated directory.

use anyhow::{anyhow, Result};
use kiko_protocol::SandboxPolicy;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone)]
pub struct SandboxEnforcer {
    policy: SandboxPolicy,
    canonical_root: Option<PathBuf>,
}

impl Default for SandboxEnforcer {
    fn default() -> Self {
        Self::new(SandboxPolicy::Host)
    }
}

impl SandboxEnforcer {
    pub fn new(policy: SandboxPolicy) -> Self {
        let canonical_root = match &policy {
            SandboxPolicy::Host => None,
            SandboxPolicy::WorkspaceJail { root, .. } => {
                let p = PathBuf::from(root);
                let _ = fs::create_dir_all(&p);
                Some(fs::canonicalize(&p).unwrap_or(p))
            }
            SandboxPolicy::ReadOnly { root } => {
                let p = PathBuf::from(root);
                Some(fs::canonicalize(&p).unwrap_or(p))
            }
        };
        Self {
            policy,
            canonical_root,
        }
    }

    pub fn policy(&self) -> &SandboxPolicy {
        &self.policy
    }

    pub fn root(&self) -> Option<&Path> {
        self.canonical_root.as_deref()
    }

    pub fn allow_network(&self) -> bool {
        match &self.policy {
            SandboxPolicy::Host | SandboxPolicy::ReadOnly { .. } => true,
            SandboxPolicy::WorkspaceJail { allow_network, .. } => *allow_network,
        }
    }

    pub fn allow_shell(&self) -> bool {
        match &self.policy {
            SandboxPolicy::Host => true,
            SandboxPolicy::WorkspaceJail { allow_shell, .. } => *allow_shell,
            SandboxPolicy::ReadOnly { .. } => false,
        }
    }

    /// Resolve a user/tool path against `cwd`, enforcing jail containment and write rules.
    pub fn resolve_path(&self, cwd: &Path, input: &str, write: bool) -> Result<PathBuf> {
        let raw = Path::new(input);
        let candidate = if raw.is_absolute() {
            raw.to_path_buf()
        } else if let Some(rest) = input.strip_prefix("~/") {
            match &self.canonical_root {
                Some(root) => root.join(rest),
                None => dirs::home_dir()
                    .map(|h| h.join(rest))
                    .unwrap_or_else(|| PathBuf::from(input)),
            }
        } else {
            cwd.join(raw)
        };

        let Some(root) = &self.canonical_root else {
            return Ok(candidate);
        };

        if write && matches!(self.policy, SandboxPolicy::ReadOnly { .. }) {
            return Err(anyhow!(
                "Sandbox denied write to '{}' (policy: read_only)",
                input
            ));
        }

        let resolved = canonicalize_preserving_missing(&candidate)?;
        if !resolved.starts_with(root) {
            return Err(anyhow!(
                "Sandbox denied path '{}' outside workspace root '{}'",
                input,
                root.display()
            ));
        }
        Ok(resolved)
    }

    /// Verify a shell command is permitted under the active sandbox policy.
    pub fn check_shell(&self, cmd: &str) -> Result<()> {
        match &self.policy {
            SandboxPolicy::Host => Ok(()),
            SandboxPolicy::ReadOnly { .. } => {
                Err(anyhow!("Sandbox denied shell execution (policy: read_only)"))
            }
            SandboxPolicy::WorkspaceJail { allow_shell, .. } => {
                if !allow_shell {
                    return Err(anyhow!(
                        "Sandbox denied shell execution (allow_shell=false)"
                    ));
                }
                let lower = cmd.to_ascii_lowercase();
                for blocked in [
                    "sudo ",
                    "sudo\t",
                    "su ",
                    "su -",
                    "mount ",
                    "umount ",
                    "rm -rf /",
                    "rm -fr /",
                    "mkfs",
                    "dd if=",
                    "chmod -r 777 /",
                ] {
                    if lower.contains(blocked) || lower.trim() == "sudo" || lower.trim() == "su" {
                        return Err(anyhow!(
                            "Sandbox blocked privileged or destructive command pattern: '{}'",
                            blocked.trim()
                        ));
                    }
                }
                Ok(())
            }
        }
    }

    /// Effective working directory constrained inside the sandbox root when jailed.
    pub fn effective_cwd(&self, requested: &Path) -> PathBuf {
        let Some(root) = &self.canonical_root else {
            return requested.to_path_buf();
        };
        if let Ok(canon) = fs::canonicalize(requested) {
            if canon.starts_with(root) {
                return canon;
            }
        }
        root.clone()
    }
}

/// Resolves `path` component-by-component following symlinks (including dangling
/// symlinks!) up to 32 hops so dangling symlinks cannot escape the sandbox root.
pub(crate) fn canonicalize_preserving_missing(path: &Path) -> Result<PathBuf> {
    const MAX_HOPS: usize = 32;
    let mut pending: std::collections::VecDeque<std::ffi::OsString> = path
        .components()
        .map(|c| c.as_os_str().to_os_string())
        .collect();
    let mut resolved = PathBuf::new();
    let mut hops = 0usize;

    while let Some(seg) = pending.pop_front() {
        let comp = Path::new(&seg)
            .components()
            .next()
            .unwrap_or(Component::CurDir);
        match comp {
            Component::CurDir => {}
            Component::RootDir => {
                resolved.clear();
                resolved.push(Component::RootDir);
            }
            Component::Prefix(p) => {
                resolved.push(p.as_os_str());
            }
            Component::ParentDir => {
                if resolved.components().count() > 1 {
                    resolved.pop();
                } else if resolved.as_os_str().is_empty() {
                    resolved.push(Component::RootDir);
                }
            }
            Component::Normal(name) => {
                let next = resolved.join(name);
                match fs::symlink_metadata(&next) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_HOPS {
                            return Err(anyhow!(
                                "Symlink recursion limit exceeded for '{}'",
                                path.display()
                            ));
                        }
                        let target = fs::read_link(&next)?;
                        if target.is_absolute() {
                            resolved.clear();
                            resolved.push(Component::RootDir);
                        }
                        let owned: Vec<std::ffi::OsString> = target
                            .components()
                            .map(|c| c.as_os_str().to_os_string())
                            .collect();
                        for tc in owned.into_iter().rev() {
                            pending.push_front(tc);
                        }
                    }
                    _ => {
                        resolved = next;
                    }
                }
            }
        }
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(tag: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("kiko_sb_{tag}_{ns}"));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn jail_blocks_traversal_and_symlink_escape() {
        let root = tmp_dir("root");
        let outside = tmp_dir("outside");
        let secret = outside.join("secret.txt");
        fs::write(&secret, "top-secret").unwrap();
        let link = root.join("escape");
        symlink(&secret, &link).unwrap();

        let sb = SandboxEnforcer::new(SandboxPolicy::WorkspaceJail {
            root: root.to_string_lossy().into(),
            allow_shell: false,
            allow_network: true,
        });

        // Allowed inside root
        assert!(sb.resolve_path(&root, "ok.txt", true).is_ok());
        assert!(sb.resolve_path(&root, "sub/new_file.rs", true).is_ok());

        // Blocked traversal (including through nonexistent intermediate dirs)
        assert!(sb.resolve_path(&root, "../outside/secret.txt", false).is_err());
        assert!(sb.resolve_path(&root, "nonexistent/../../etc/evil", false).is_err());
        assert!(sb.resolve_path(&root, "/etc/passwd", false).is_err());

        // Blocked symlink escape
        assert!(sb.resolve_path(&root, "escape", false).is_err());

        // Blocked shell when allow_shell=false
        assert!(sb.check_shell("ls").is_err());

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn readonly_denies_writes_and_shell_and_jail_blocks_sudo() {
        let root = tmp_dir("ro");
        let ro = SandboxEnforcer::new(SandboxPolicy::ReadOnly {
            root: root.to_string_lossy().into(),
        });
        assert!(ro.resolve_path(&root, "a.txt", false).is_ok());
        assert!(ro.resolve_path(&root, "a.txt", true).is_err());
        assert!(ro.check_shell("echo hi").is_err());

        let jail_sh = SandboxEnforcer::new(SandboxPolicy::WorkspaceJail {
            root: root.to_string_lossy().into(),
            allow_shell: true,
            allow_network: false,
        });
        assert!(jail_sh.check_shell("python3 app.py").is_ok());
        assert!(jail_sh.check_shell("sudo rm -rf foo").is_err());
        assert!(jail_sh.check_shell("rm -rf /").is_err());
        assert!(!jail_sh.allow_network());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dangling_symlink_cannot_escape_jail() {
        let root = tmp_dir("dangling");
        let escape_link = root.join("link_out");
        let _ = symlink("/etc/nonexistent_kiko_escape_target", &escape_link);
        let jail = SandboxEnforcer::new(SandboxPolicy::WorkspaceJail {
            root: root.to_string_lossy().to_string(),
            allow_shell: false,
            allow_network: false,
        });
        assert!(jail.resolve_path(&root, "link_out", true).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
