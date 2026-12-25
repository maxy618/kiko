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
            SandboxPolicy::WorkspaceJail { root, .. } | SandboxPolicy::ReadOnly { root } => {
                let p = PathBuf::from(root);
                let _ = fs::create_dir_all(&p);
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

/// Canonicalizes the longest existing ancestor of `path` and appends normalized
/// remaining components (rejecting `..` escapes above the existing prefix).
fn canonicalize_preserving_missing(path: &Path) -> Result<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name().map(|s| s.to_os_string()) else {
            break;
        };
        let parent = match existing.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => break,
        };
        tail.push(name);
        existing = parent;
    }
    let mut base = if existing.exists() {
        fs::canonicalize(&existing)?
    } else {
        existing
    };
    let rel_from_existing = path.strip_prefix(&base).ok();
    if let Some(rel) = rel_from_existing {
        let mut out = base;
        for c in rel.components() {
            match c {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(seg) => out.push(seg),
                Component::RootDir => out = PathBuf::from("/"),
                Component::Prefix(_) => {}
            }
        }
        return Ok(out);
    }

    tail.reverse();
    for seg in tail {
        base.push(seg);
    }
    let mut lex = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                lex.pop();
            }
            Component::Normal(seg) => lex.push(seg),
            Component::RootDir => lex.push("/"),
            Component::Prefix(p) => lex.push(p.as_os_str()),
        }
    }
    if lex.exists() {
        return Ok(fs::canonicalize(&lex)?);
    }
    Ok(if base.as_os_str().is_empty() { lex } else { base })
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

        // Blocked traversal
        assert!(sb.resolve_path(&root, "../outside/secret.txt", false).is_err());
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
}
