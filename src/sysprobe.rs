use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemProfile {
    pub distro_name: String,
    pub distro_id: String,
    pub distro_version: String,
    pub distro_id_like: Vec<String>,
    pub kernel: String,
    pub arch: String,
    pub cpu_brand: String,
    pub cpu_cores: usize,
    pub total_ram_gb: f64,
    pub available_ram_gb: f64,
    pub gpus: Vec<String>,
    pub shell: String,
    pub desktop: String,
    pub session_type: String,
    pub user: String,
    pub is_root: bool,
    pub has_sudo: bool,
    pub package_managers: Vec<String>,
    pub lang_hint: String,
}

const ALL_PACKAGE_MANAGERS: &[&str] = &[
    "apt",
    "dnf",
    "pacman",
    "yay",
    "paru",
    "zypper",
    "apk",
    "nix",
    "xbps-install",
    "emerge",
    "flatpak",
    "snap",
    "brew",
    "cargo",
    "pipx",
];

const USER_INSTALL_BACKENDS: &[&str] = &[
    "dnf",
    "apt",
    "pacman",
    "yay",
    "paru",
    "zypper",
    "apk",
    "nix",
    "xbps-install",
    "emerge",
    "flatpak",
    "snap",
    "brew",
];

impl SystemProfile {
    /// Fast (<20ms typical) Linux system & hardware probe.
    pub fn probe() -> Self {
        let os_release = parse_os_release(
            &fs::read_to_string("/etc/os-release").unwrap_or_default(),
        );

        let distro_name = os_release
            .get("PRETTY_NAME")
            .or_else(|| os_release.get("NAME"))
            .cloned()
            .unwrap_or_else(|| "Linux".to_string());
        let distro_id = os_release
            .get("ID")
            .map(|s| s.to_lowercase())
            .unwrap_or_else(|| "linux".to_string());
        let distro_version = os_release
            .get("VERSION_ID")
            .cloned()
            .unwrap_or_default();
        let distro_id_like = os_release
            .get("ID_LIKE")
            .map(|s| s.split_whitespace().map(|p| p.to_lowercase()).collect())
            .unwrap_or_default();

        let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "unknown".to_string());
        let arch = env::consts::ARCH.to_string();

        // Pure Linux /proc + stdlib probe — zero extra crates, instant startup.
        let cpu_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let cpu_brand = probe_cpu_brand();

        let (total_mem_bytes, available_mem_bytes) =
            parse_proc_meminfo(&fs::read_to_string("/proc/meminfo").unwrap_or_default());
        let total_ram_gb = bytes_to_gb(total_mem_bytes);
        let available_ram_gb = bytes_to_gb(available_mem_bytes);

        let gpus = probe_gpus();

        let shell = env::var("SHELL")
            .map(|s| {
                Path::new(&s)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&s)
                    .to_string()
            })
            .unwrap_or_else(|_| "sh".to_string());

        let desktop = env::var("XDG_CURRENT_DESKTOP")
            .or_else(|_| env::var("DESKTOP_SESSION"))
            .unwrap_or_else(|_| "headless/tty".to_string());
        let session_type = env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "tty".to_string());

        let user = env::var("USER")
            .or_else(|_| env::var("LOGNAME"))
            .unwrap_or_else(|_| "user".to_string());
        let is_root = user == "root" || is_effective_root();
        let has_sudo = is_root || command_exists("sudo") || command_exists("doas");

        let package_managers = ALL_PACKAGE_MANAGERS
            .iter()
            .filter(|pm| command_exists(pm))
            .map(|pm| (*pm).to_string())
            .collect();

        let lang_hint = env::var("LC_ALL")
            .or_else(|_| env::var("LANG"))
            .unwrap_or_else(|_| "en_US.UTF-8".to_string());

        Self {
            distro_name,
            distro_id,
            distro_version,
            distro_id_like,
            kernel,
            arch,
            cpu_brand,
            cpu_cores,
            total_ram_gb,
            available_ram_gb,
            gpus,
            shell,
            desktop,
            session_type,
            user,
            is_root,
            has_sudo,
            package_managers,
            lang_hint,
        }
    }

    /// Short distro tag for the TUI header pill, e.g. "fedora 45".
    pub fn short_distro(&self) -> String {
        if self.distro_version.is_empty() {
            self.distro_id.clone()
        } else {
            format!("{} {}", self.distro_id, self.distro_version)
        }
    }

    /// User-facing app installation backends available on this host.
    pub fn install_backends(&self) -> Vec<String> {
        let mut backends: Vec<String> = self
            .package_managers
            .iter()
            .filter(|pm| USER_INSTALL_BACKENDS.contains(&pm.as_str()))
            .cloned()
            .collect();
        if !backends.iter().any(|b| b.eq_ignore_ascii_case("appimage")) {
            backends.push("AppImage".to_string());
        }
        backends
    }

    /// Compact structured block injected into the LLM system prompt.
    pub fn to_prompt_block(&self) -> String {
        let id_like = if self.distro_id_like.is_empty() {
            "none".to_string()
        } else {
            self.distro_id_like.join(", ")
        };
        let gpus = if self.gpus.is_empty() {
            "unknown / headless".to_string()
        } else {
            self.gpus.join(" | ")
        };
        let pms = if self.package_managers.is_empty() {
            "none detected".to_string()
        } else {
            self.package_managers.join(", ")
        };
        let backends = self.install_backends().join(", ");

        format!(
            "Distro: {} (id={}, version={}, like={})\n\
             Kernel: {} ({})\n\
             CPU: {} ({} cores)\n\
             RAM: {:.1} GB total ({:.1} GB available)\n\
             GPU: {}\n\
             Desktop: {} ({})\n\
             Shell: {}\n\
             User: {} (root={}, sudo_available={})\n\
             Package managers in PATH: {}\n\
             App install backends: {}\n\
             Locale: {}",
            self.distro_name,
            self.distro_id,
            if self.distro_version.is_empty() {
                "rolling"
            } else {
                &self.distro_version
            },
            id_like,
            self.kernel,
            self.arch,
            self.cpu_brand,
            self.cpu_cores,
            self.total_ram_gb,
            self.available_ram_gb,
            gpus,
            self.desktop,
            self.session_type,
            self.shell,
            self.user,
            self.is_root,
            self.has_sudo,
            pms,
            backends,
            self.lang_hint
        )
    }

    /// Crisp formatted view for `kiko info`.
    pub fn pretty_summary(&self) -> String {
        let gpus = if self.gpus.is_empty() {
            "none detected".to_string()
        } else {
            self.gpus.join("\n             ")
        };
        format!(
            "Distro     : {} ({})\n\
             Kernel     : {} [{}]\n\
             CPU        : {} ({} cores)\n\
             Memory     : {:.1} / {:.1} GiB available\n\
             GPU        : {}\n\
             Desktop    : {} ({})\n\
             Shell      : {}\n\
             User       : {} (sudo: {})\n\
             Packages   : {}\n\
             Backends   : {}\n\
             Locale     : {}",
            self.distro_name,
            self.short_distro(),
            self.kernel,
            self.arch,
            self.cpu_brand,
            self.cpu_cores,
            self.available_ram_gb,
            self.total_ram_gb,
            gpus,
            self.desktop,
            self.session_type,
            self.shell,
            self.user,
            if self.has_sudo { "yes" } else { "no" },
            if self.package_managers.is_empty() {
                "none".to_string()
            } else {
                self.package_managers.join(", ")
            },
            self.install_backends().join(", "),
            self.lang_hint
        )
    }
}

pub fn parse_os_release(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            map.insert(k.trim().to_string(), val);
        }
    }
    map
}

fn parse_proc_meminfo(content: &str) -> (u64, u64) {
    let mut total_kb: u64 = 0;
    let mut avail_kb: Option<u64> = None;
    let mut free_kb: u64 = 0;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = parse_meminfo_kb(rest);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = Some(parse_meminfo_kb(rest));
        } else if let Some(rest) = line.strip_prefix("MemFree:") {
            free_kb = parse_meminfo_kb(rest);
        }
    }
    let avail = avail_kb.unwrap_or(free_kb);
    (total_kb.saturating_mul(1024), avail.saturating_mul(1024))
}

fn parse_meminfo_kb(rest: &str) -> u64 {
    rest.split_whitespace()
        .next()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}

fn bytes_to_gb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0 * 1024.0)
}

fn probe_cpu_brand() -> String {
    if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") {
        for line in cpuinfo.lines() {
            if let Some((_, val)) = line.split_once(':') {
                let key = line.split(':').next().unwrap_or("").trim();
                if key == "model name" || key == "Hardware" || key == "Processor" {
                    let brand = val.trim();
                    if !brand.is_empty() {
                        return brand.to_string();
                    }
                }
            }
        }
    }
    "Unknown CPU".to_string()
}

fn probe_gpus() -> Vec<String> {
    // Fast direct sysfs read (~2ms) — avoids `lspci` which can take ~1.6s waking hybrid GPUs.
    let mut gpus = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return gpus;
    };

    let mut card_names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("card") && !name.contains('-') {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    card_names.sort();

    for name in card_names {
        let dev_dir = Path::new("/sys/class/drm").join(&name).join("device");
        let vendor_hex = fs::read_to_string(dev_dir.join("vendor"))
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let vendor_label = match vendor_hex.as_str() {
            "0x10de" => "NVIDIA GPU".to_string(),
            "0x1002" => "AMD GPU".to_string(),
            "0x8086" => "Intel GPU".to_string(),
            "0x1af4" => "VirtIO GPU".to_string(),
            "" => continue,
            other => format!("GPU ({other})"),
        };

        let mut driver = None;
        let mut pci_id = None;
        if let Ok(uevent) = fs::read_to_string(dev_dir.join("uevent")) {
            for line in uevent.lines() {
                if let Some(val) = line.strip_prefix("DRIVER=") {
                    let v = val.trim();
                    if !v.is_empty() {
                        driver = Some(v.to_string());
                    }
                } else if let Some(val) = line.strip_prefix("PCI_ID=") {
                    let v = val.trim();
                    if !v.is_empty() {
                        pci_id = Some(v.to_string());
                    }
                }
            }
        }

        let formatted = match (driver, pci_id) {
            (Some(d), Some(id)) => format!("{vendor_label} [driver: {d}, pci: {id}]"),
            (Some(d), None) => format!("{vendor_label} [driver: {d}]"),
            (None, Some(id)) => format!("{vendor_label} [pci: {id}]"),
            (None, None) => vendor_label,
        };

        if !gpus.contains(&formatted) {
            gpus.push(formatted);
        }
    }

    gpus
}

pub fn command_exists(name: &str) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = candidate.metadata() {
                    if meta.permissions().mode() & 0o111 != 0 {
                        return true;
                    }
                }
            }
            #[cfg(not(unix))]
            {
                return true;
            }
        }
    }
    false
}

fn is_effective_root() -> bool {
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                let euid = rest.split_whitespace().nth(1).unwrap_or("");
                return euid == "0";
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fedora_os_release() {
        let sample = r#"
NAME="Fedora Linux"
VERSION="45 (Workstation Edition)"
ID=fedora
VERSION_ID=45
PRETTY_NAME="Fedora Linux 45 (Workstation Edition)"
"#;
        let map = parse_os_release(sample);
        assert_eq!(map.get("ID").map(String::as_str), Some("fedora"));
        assert_eq!(map.get("VERSION_ID").map(String::as_str), Some("45"));
        assert_eq!(
            map.get("PRETTY_NAME").map(String::as_str),
            Some("Fedora Linux 45 (Workstation Edition)")
        );
    }

    #[test]
    fn parses_ubuntu_id_like() {
        let sample = "ID=ubuntu\nID_LIKE=debian\nVERSION_ID=\"24.04\"\n";
        let map = parse_os_release(sample);
        assert_eq!(map.get("ID_LIKE").map(String::as_str), Some("debian"));
        assert_eq!(map.get("VERSION_ID").map(String::as_str), Some("24.04"));
    }

    #[test]
    fn parses_proc_meminfo() {
        let sample = "\
MemTotal:       16384000 kB
MemFree:         2048000 kB
MemAvailable:    8192000 kB
";
        let (total, avail) = parse_proc_meminfo(sample);
        assert_eq!(total, 16_384_000 * 1024);
        assert_eq!(avail, 8_192_000 * 1024);

        let no_avail = "MemTotal:       8192000 kB\nMemFree:        4096000 kB\n";
        let (total2, avail2) = parse_proc_meminfo(no_avail);
        assert_eq!(total2, 8_192_000 * 1024);
        assert_eq!(avail2, 4_096_000 * 1024);
    }

    #[test]
    fn profile_probe_returns_sane_values() {
        let p = SystemProfile::probe();
        assert!(!p.distro_id.is_empty());
        assert!(p.cpu_cores >= 1);
        assert!(p.total_ram_gb > 0.0);
        let block = p.to_prompt_block();
        assert!(block.contains("Distro:"));
        assert!(block.contains("App install backends:"));
    }

    #[test]
    fn parses_arch_debian_nixos_and_meminfo_edges() {
        let arch = parse_os_release("# comment\nNAME=\"Arch Linux\"\nID=arch\nBUILD_ID=rolling\n");
        assert_eq!(arch.get("ID").map(String::as_str), Some("arch"));
        let nix = parse_os_release("ID=nixos\nVERSION_ID=\"24.11\"\nPRETTY_NAME='NixOS 24.11'\n");
        assert_eq!(nix.get("PRETTY_NAME").map(String::as_str), Some("NixOS 24.11"));
        assert_eq!(parse_proc_meminfo("garbage"), (0, 0));
    }
}
