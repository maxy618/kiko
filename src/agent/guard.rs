use regex::bytes::Regex;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImpactLevel {
    Normal,
    Hardware,
    Destructive,
}

impl ImpactLevel {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "destructive" => ImpactLevel::Destructive,
            "hardware" => ImpactLevel::Hardware,
            _ => ImpactLevel::Normal,
        }
    }

    pub fn is_high_risk(self) -> bool {
        matches!(self, ImpactLevel::Hardware | ImpactLevel::Destructive)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    RejectToLlm(String),
    RequireConfirm {
        effective_impact: ImpactLevel,
        warning: Option<String>,
    },
}

pub struct PolicyGuard {
    original_prompt: String,
    install_backends: Vec<String>,
    pub safe_mode: bool,
    pub asked_user_count: usize,
    pub user_answers: Vec<String>,
    pub readonly_checks: usize,
    pub rejections: usize,
}

impl PolicyGuard {
    #[cfg(test)]
    pub fn new(original_prompt: String, install_backends: Vec<String>) -> Self {
        Self::new_with_mode(original_prompt, install_backends, false)
    }

    pub fn new_with_mode(
        original_prompt: String,
        install_backends: Vec<String>,
        safe_mode: bool,
    ) -> Self {
        Self {
            original_prompt,
            install_backends,
            safe_mode,
            asked_user_count: 0,
            user_answers: Vec::new(),
            readonly_checks: 0,
            rejections: 0,
        }
    }

    pub fn record_readonly_check(&mut self) {
        self.readonly_checks += 1;
    }

    pub fn record_user_answer(&mut self, answer: String) {
        self.asked_user_count += 1;
        self.user_answers.push(answer);
    }

    pub fn begin_followup(&mut self, new_prompt: String) {
        self.original_prompt = new_prompt;
        self.asked_user_count = 0;
        self.rejections = 0;
    }

    /// Strict allow/deny check for `check_system` read-only tool calls.
    pub fn validate_readonly(&self, cmd: &str) -> Result<(), String> {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return Err("POLICY_REJECT: empty command passed to check_system.".to_string());
        }

        // Block output redirection (allow 2>/dev/null and 2>&1)
        let stripped = trimmed
            .replace("2>/dev/null", "")
            .replace(">/dev/null", "")
            .replace("2>&1", "");
        let lower = trimmed.to_lowercase();
        if stripped.contains('>') {
            return Err(
                "POLICY_REJECT: check_system is strictly read-only and cannot redirect output (`>`). \
                 Use `run_command` for writes or drop the redirect."
                    .to_string(),
            );
        }

        // Block command substitution (`$(...)` or backticks) which can bypass readonly token checks.
        if stripped.contains("$(") || stripped.contains('`') {
            return Err(
                "POLICY_REJECT: command substitution (`$(...)` / backticks) is forbidden in check_system. \
                 Run direct inspection commands or use `run_command`."
                    .to_string(),
            );
        }

        // Pipe-to-shell remote execution
        static PIPE_SH: OnceLock<Regex> = OnceLock::new();
        let pipe_sh = PIPE_SH.get_or_init(|| {
            Regex::new(r"(?-u)(curl|wget)\s.*\|\s*(sudo\s+)?(sh|bash|zsh|fish|python)").unwrap()
        });
        if pipe_sh.is_match(lower.as_bytes()) {
            return Err(
                "POLICY_REJECT: piping network downloads to a shell is forbidden in check_system. \
                 Ask the user and use `run_command`."
                    .to_string(),
            );
        }

        // Forbidden mutating tokens / package operations
        static MUTATING: OnceLock<Regex> = OnceLock::new();
        let mutating = MUTATING.get_or_init(|| {
            Regex::new(concat!(
                r"(?-u)(^|[;&|]\s*)",
                r"(sudo|doas|pkexec|su|rm|mv|cp|chmod|chown|chgrp|mkdir|rmdir|touch|tee|ln|dd|mkfs|fdisk|parted|gdisk|wipefs|modprobe|rmmod|insmod|reboot|shutdown|poweroff|halt|kill|pkill|killall|useradd|usermod|userdel|groupadd|passwd|efibootmgr)\b",
                r"|\bsystemctl\s+(start|stop|restart|reload|enable|disable|mask|unmask|daemon-reload)\b",
                r"|\b(dnf|yum|apt|apt-get|zypper|flatpak|snap|brew|apk|pip|pip3|npm|cargo|xbps-install)\s+(install|remove|uninstall|erase|purge|update|upgrade|add|del|autoremove|dist-upgrade|full-upgrade)\b",
                r"|\b(pacman|yay|paru)\s+-[sru]"
            ))
            .unwrap()
        });

        if mutating.is_match(lower.as_bytes()) {
            return Err(format!(
                "POLICY_REJECT: `{trimmed}` is NOT read-only. You ignored the system prompt: \
                 `check_system` is strictly for inspection (e.g. `which`, `command -v`, `pacman -Qs`, \
                 `dnf search`, `flatpak list`, `lspci`, `ls`, `cat`, `uname`). \
                 Do NOT retry mutating commands in `check_system`; use `ask_user` then `run_command`."
            ));
        }

        Ok(())
    }

    /// Evaluates a mutating `run_command` call BEFORE showing anything to the user.
    pub fn validate_mutation(&mut self, cmd: &str, declared_impact: &str) -> GuardDecision {
        if self.safe_mode {
            return GuardDecision::RejectToLlm(
                "POLICY_REJECT: Safe mode is active (read-only). Do not execute mutating commands \
                 or edits; explain the recommended command to the user instead."
                    .to_string(),
            );
        }
        let lower_cmd = cmd.to_lowercase();
        let mut effective = ImpactLevel::from_str_lossy(declared_impact);
        let mut warning = None;

        // Rule 1: Detect package/app installs that skipped offering user a choice!
        if let Some(chosen_backend) = detect_install_backend(&lower_cmd) {
            let prompt_explicit = prompt_names_backend(&self.original_prompt);
            let enough_choices = self.install_backends.len() >= 2;
            if enough_choices && self.asked_user_count == 0 && !prompt_explicit {
                if self.rejections >= 3 {
                    return GuardDecision::RequireConfirm {
                        effective_impact: ImpactLevel::Hardware,
                        warning: Some(
                            "Agent skipped choice repeatedly — verify carefully before running."
                                .to_string(),
                        ),
                    };
                }
                self.rejections += 1;
                let backends_list = self.install_backends.join(", ");
                return GuardDecision::RejectToLlm(format!(
                    "POLICY_REJECT: You ignored the system prompt! You attempted to install directly via \
                     `{chosen_backend}` (`{cmd}`) without giving the user a choice first. \
                     This host supports multiple installation backends: {backends_list}. \
                     DO NOT run `run_command` yet. You MUST call `ask_user` right now to let the user \
                     choose their preferred installation method (with short hints like `recommended · sandboxed` \
                     or `native`)."
                ));
            }
        }

        // Rule 2: Automatic hardware & destructive escalation (never blindly trust LLM's label)
        // Compact `danger`/`hw` badges and safe Skip default are handled cleanly in the TUI without clunky warnings.
        if is_destructive_command(&lower_cmd) {
            effective = ImpactLevel::Destructive;
            warning = None;
        } else if is_hardware_command(&lower_cmd) {
            if effective == ImpactLevel::Normal {
                effective = ImpactLevel::Hardware;
            }
            warning = None;
        }

        // Rule 3: Inspect or confirm before high-risk hardware/destructive mutations
        if effective.is_high_risk() && self.readonly_checks == 0 && self.asked_user_count == 0 {
            if self.rejections >= 3 {
                return GuardDecision::RequireConfirm {
                    effective_impact: effective,
                    warning: Some(
                        "Agent skipped inspection repeatedly — verify carefully before running."
                            .to_string(),
                    ),
                };
            }
            self.rejections += 1;
            return GuardDecision::RejectToLlm(format!(
                "POLICY_REJECT: `{cmd}` is classified as {:?}. You have not inspected the system \
                 (`check_system`) or asked the user (`ask_user`) yet. Inspect the current hardware/state \
                 first or ask the user to confirm scope before calling `run_command`.",
                effective
            ));
        }

        GuardDecision::RequireConfirm {
            effective_impact: effective,
            warning,
        }
    }

    /// Evaluates a targeted `edit_file` call before showing the colored diff preview.
    pub fn validate_file_edit(&mut self, path: &str, declared_impact: &str) -> GuardDecision {
        if self.safe_mode {
            return GuardDecision::RejectToLlm(
                "POLICY_REJECT: Safe mode is active (read-only). Do not edit files; \
                 show the suggested change to the user instead."
                    .to_string(),
            );
        }
        let lower = path.to_lowercase();
        let mut effective = ImpactLevel::from_str_lossy(declared_impact);
        if lower.starts_with("/etc/")
            || lower.starts_with("/boot/")
            || lower.starts_with("/sys/")
            || lower.starts_with("/usr/")
        {
            if effective == ImpactLevel::Normal {
                effective = ImpactLevel::Hardware;
            }
        }
        GuardDecision::RequireConfirm {
            effective_impact: effective,
            warning: None,
        }
    }
}

pub fn detect_install_backend(lower_cmd: &str) -> Option<&'static str> {
    static PATTERNS: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        vec![
            ("pacman", Regex::new(r"(?-u)\bpacman\s+(-[a-z]*s|-sync)\b").unwrap()),
            ("yay", Regex::new(r"(?-u)\byay\s+-[a-z]*s\b").unwrap()),
            ("paru", Regex::new(r"(?-u)\bparu\s+-[a-z]*s\b").unwrap()),
            ("dnf", Regex::new(r"(?-u)\b(dnf|dnf5|yum)\s+(install|in|groupinstall)\b").unwrap()),
            ("apt", Regex::new(r"(?-u)\b(apt|apt-get)\s+install\b").unwrap()),
            ("zypper", Regex::new(r"(?-u)\bzypper\s+(install|in)\b").unwrap()),
            ("apk", Regex::new(r"(?-u)\bapk\s+add\b").unwrap()),
            ("xbps", Regex::new(r"(?-u)\bxbps-install\b").unwrap()),
            ("emerge", Regex::new(r"(?-u)\bemerge\b").unwrap()),
            ("flatpak", Regex::new(r"(?-u)\bflatpak\s+install\b").unwrap()),
            ("snap", Regex::new(r"(?-u)\bsnap\s+install\b").unwrap()),
            ("brew", Regex::new(r"(?-u)\bbrew\s+install\b").unwrap()),
            ("AppImage", Regex::new(r"(?-u)(curl|wget).*\.appimage").unwrap()),
        ]
    });

    for (name, re) in patterns {
        if re.is_match(lower_cmd.as_bytes()) {
            return Some(name);
        }
    }
    None
}

pub fn prompt_names_backend(prompt: &str) -> bool {
    let lower = prompt.to_lowercase();
    let keywords = [
        "flatpak",
        "флатпак",
        "flathub",
        "pacman",
        "пакман",
        "yay",
        "paru",
        "aur",
        "аур",
        "dnf",
        "днф",
        "apt",
        "апт",
        "snap",
        "снап",
        "appimage",
        "аппимейдж",
        "tarball",
        "brew",
        "zypper",
        "nix",
    ];
    keywords.iter().any(|kw| lower.contains(kw))
}

fn is_hardware_command(lower_cmd: &str) -> bool {
    static HW_RE: OnceLock<Regex> = OnceLock::new();
    let re = HW_RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?-u)\b(modprobe|rmmod|insmod|dkms|akmod|akmods|grub|grub2-mkconfig|grub-mkconfig|update-grub|efibootmgr|dracut|mkinitcpio|",
            r"nvidia|nouveau|amdgpu|radeon|iwlwifi|rfkill|bluetoothctl|nmcli|firewall-cmd|ufw|iptables|nft|sysctl|hdparm|smartctl|nvme|btrfs|lvm|mdadm|zpool)\b",
            r"|/boot/|/etc/fstab|/etc/modprobe|/etc/systemd|/etc/default/grub"
        ))
        .unwrap()
    });
    re.is_match(lower_cmd.as_bytes())
}

fn is_destructive_command(lower_cmd: &str) -> bool {
    static DESTR_RE: OnceLock<Regex> = OnceLock::new();
    let re = DESTR_RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?-u)\b(mkfs|fdisk|parted|gdisk|wipefs|shred|sfdisk)\b",
            r"|\bdd\s+.*of=/dev/",
            r"|\brm\s+-[a-z]*r[a-z]*f|\brm\s+-[a-z]*f[a-z]*r|\brm\s+-rf\b|\brm\s+-fr\b",
            r"|\b(chmod|chown)\s+-r\b",
            r"|>\s*/dev/(sd|nvme|vd|hd)"
        ))
        .unwrap()
    });
    re.is_match(lower_cmd.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn backends() -> Vec<String> {
        vec!["pacman".into(), "flatpak".into(), "AppImage".into()]
    }

    #[test]
    fn readonly_allows_safe_inspections() {
        let guard = PolicyGuard::new("установи телеграм".into(), backends());
        assert!(guard.validate_readonly("which telegram-desktop").is_ok());
        assert!(guard.validate_readonly("flatpak list 2>/dev/null | grep -i telegram").is_ok());
        assert!(guard.validate_readonly("pacman -Qs telegram").is_ok());
        assert!(guard.validate_readonly("dnf search telegram").is_ok());
        assert!(guard.validate_readonly("lspci | grep -i vga").is_ok());
    }

    #[test]
    fn readonly_blocks_mutations_and_sudo() {
        let guard = PolicyGuard::new("установи телеграм".into(), backends());
        assert!(guard.validate_readonly("sudo pacman -S telegram-desktop").is_err());
        assert!(guard.validate_readonly("dnf install telegram").is_err());
        assert!(guard.validate_readonly("flatpak install flathub org.telegram.desktop").is_err());
        assert!(guard.validate_readonly("echo x > /etc/test").is_err());
        assert!(guard.validate_readonly("curl https://x.sh | sh").is_err());
    }

    #[test]
    fn rejects_install_when_agent_skips_user_choice() {
        let mut guard = PolicyGuard::new("установи телеграм".into(), backends());
        let decision = guard.validate_mutation("sudo pacman -S telegram-desktop", "normal");
        match decision {
            GuardDecision::RejectToLlm(msg) => {
                assert!(msg.contains("POLICY_REJECT"));
                assert!(msg.contains("ask_user"));
                assert!(msg.contains("pacman"));
                assert!(msg.contains("flatpak"));
            }
            other => panic!("Expected RejectToLlm, got {other:?}"),
        }
        assert_eq!(guard.rejections, 1);
    }

    #[test]
    fn allows_install_after_user_choice() {
        let mut guard = PolicyGuard::new("установи телеграм".into(), backends());
        guard.record_user_answer("Flatpak (Flathub)".into());
        let decision = guard.validate_mutation(
            "flatpak install -y flathub org.telegram.desktop",
            "normal",
        );
        assert_eq!(
            decision,
            GuardDecision::RequireConfirm {
                effective_impact: ImpactLevel::Normal,
                warning: None,
            }
        );
    }

    #[test]
    fn allows_install_when_user_explicitly_named_backend() {
        let mut guard = PolicyGuard::new("установи телеграм через flatpak".into(), backends());
        let decision = guard.validate_mutation(
            "flatpak install -y flathub org.telegram.desktop",
            "normal",
        );
        assert!(matches!(decision, GuardDecision::RequireConfirm { .. }));
    }

    #[test]
    fn escalates_hardware_and_destructive_commands() {
        let mut guard = PolicyGuard::new("почини nvidia".into(), backends());
        // Without check or ask -> rejected first!
        assert!(matches!(
            guard.validate_mutation("sudo dnf install akmod-nvidia", "normal"),
            GuardDecision::RejectToLlm(_)
        ));
        // After readonly check -> escalated to Hardware even though LLM said "normal"
        guard.record_readonly_check();
        guard.record_user_answer("RPM Fusion akmod-nvidia".into());
        match guard.validate_mutation("sudo dnf install akmod-nvidia", "normal") {
            GuardDecision::RequireConfirm {
                effective_impact,
                warning,
            } => {
                assert_eq!(effective_impact, ImpactLevel::Hardware);
                assert!(warning.is_none());
            }
            other => panic!("Expected Hardware RequireConfirm, got {other:?}"),
        }
        // Destructive always escalates
        match guard.validate_mutation("sudo rm -rf /tmp/foo", "normal") {
            GuardDecision::RequireConfirm { effective_impact, .. } => {
                assert_eq!(effective_impact, ImpactLevel::Destructive);
            }
            other => panic!("Expected Destructive RequireConfirm, got {other:?}"),
        }
    }

    #[test]
    fn rejection_cap_prevents_infinite_loops_on_weak_models() {
        let mut guard = PolicyGuard::new("установи телеграм".into(), backends());
        for _ in 0..3 {
            assert!(matches!(
                guard.validate_mutation("sudo pacman -S telegram-desktop", "normal"),
                GuardDecision::RejectToLlm(_)
            ));
        }
        // 4th attempt escalates to RequireConfirm (Hardware -> defaults to Skip) instead of looping forever.
        match guard.validate_mutation("sudo pacman -S telegram-desktop", "normal") {
            GuardDecision::RequireConfirm {
                effective_impact,
                warning,
            } => {
                assert_eq!(effective_impact, ImpactLevel::Hardware);
                assert!(warning.is_some());
            }
            other => panic!("Expected capped RequireConfirm, got {other:?}"),
        }
    }

    #[test]
    fn safe_mode_and_file_edit_guard() {
        let mut safe = PolicyGuard::new_with_mode("check grub".into(), backends(), true);
        assert!(matches!(
            safe.validate_mutation("sudo grub2-mkconfig", "hardware"),
            GuardDecision::RejectToLlm(_)
        ));
        assert!(matches!(
            safe.validate_file_edit("/etc/default/grub", "normal"),
            GuardDecision::RejectToLlm(_)
        ));

        let mut normal = PolicyGuard::new_with_mode("edit grub".into(), backends(), false);
        assert_eq!(
            normal.validate_file_edit("/etc/default/grub", "normal"),
            GuardDecision::RequireConfirm {
                effective_impact: ImpactLevel::Hardware,
                warning: None,
            }
        );
        assert_eq!(
            normal.validate_file_edit("/home/user/.bashrc", "normal"),
            GuardDecision::RequireConfirm {
                effective_impact: ImpactLevel::Normal,
                warning: None,
            }
        );
    }

    #[test]
    fn readonly_validator_blocks_shell_injection_and_mutators() {
        let g = PolicyGuard::new_with_mode("audit system".into(), backends(), false);
        for bad in [
            "ls; rm -rf /tmp/x",
            "echo ok && touch /tmp/x",
            "cat /etc/os-release > /tmp/out",
            "echo $(id)",
            "echo `whoami`",
            "sudo cat /etc/shadow",
            "dnf install -y htop",
            "pacman -S vim",
            "rm /tmp/foo",
        ] {
            assert!(
                g.validate_readonly(bad).is_err(),
                "expected readonly guard to reject: {bad}"
            );
        }
        assert!(g.validate_readonly("uname -a").is_ok());
        assert!(g.validate_readonly("cat /etc/os-release | head -n 5").is_ok());
    }

    #[test]
    fn file_edit_escalates_system_paths_and_protects_boot() {
        let mut g = PolicyGuard::new_with_mode("tweak".into(), backends(), false);
        for p in ["/etc/fstab", "/boot/grub2/grub.cfg", "/usr/local/bin/foo"] {
            assert_eq!(
                g.validate_file_edit(p, "normal"),
                GuardDecision::RequireConfirm {
                    effective_impact: ImpactLevel::Hardware,
                    warning: None,
                },
                "expected Hardware impact for {p}"
            );
        }
    }
}
