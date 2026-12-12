use crate::models::{
    DeleteItem, DeleteRequest, DeleteResult, Generation, ProfileKind, TimerHistoryReport,
};
use crate::nix::{delete_generations, StorageGraph};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfilePolicy {
    pub enabled: bool,
    pub keep_last: Option<usize>,
    pub max_age_days: Option<u32>,
}

impl Default for ProfilePolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            keep_last: Some(5),
            max_age_days: Some(30),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationPolicy {
    pub system: ProfilePolicy,
    pub user: ProfilePolicy,
    pub run_gc: bool,
    pub update_boot: bool,
    /// "daily" | "weekly" | "monthly"
    pub schedule: String,
    pub user_timer_enabled: bool,
}

impl Default for AutomationPolicy {
    fn default() -> Self {
        Self {
            system: ProfilePolicy {
                enabled: true,
                keep_last: Some(5),
                max_age_days: Some(30),
            },
            user: ProfilePolicy {
                enabled: true,
                keep_last: Some(10),
                max_age_days: Some(14),
            },
            run_gc: true,
            update_boot: true,
            schedule: "weekly".to_string(),
            user_timer_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyPreviewItem {
    pub id: String,
    pub profile: ProfileKind,
    pub number: u64,
    pub created_at: String,
    pub age_days: i64,
    pub unique_bytes: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedAutomation {
    pub unit: String,
    pub active: bool,
    pub enabled: String,
    pub schedule: Option<String>,
    pub command_summary: Option<String>,
    pub parsed_max_age_days: Option<u32>,
    pub parsed_keep_last: Option<usize>,
    pub conflicts: bool,
    pub disable_nix_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyPreview {
    pub policy: AutomationPolicy,
    pub matches: Vec<PolicyPreviewItem>,
    pub reclaimable_bytes: u64,
    pub reclaimable_paths: usize,
    pub user_timer_status: String,
    pub detected_automations: Vec<DetectedAutomation>,
    pub nixos_config_snippet: String,
}

pub fn policy_file_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home).join(".config")
        });
    base.join("nixctrl").join("policy.json")
}

pub fn load_policy() -> AutomationPolicy {
    let path = policy_file_path();
    if path.exists() {
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(p) = serde_json::from_str::<AutomationPolicy>(&raw) {
                return p;
            }
        }
    }
    AutomationPolicy::default()
}

pub fn save_policy(policy: &AutomationPolicy) -> anyhow::Result<()> {
    let path = policy_file_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(policy)?;
    fs::write(&path, json)?;
    Ok(())
}

pub fn evaluate_policy(
    policy: &AutomationPolicy,
    generations: &[Generation],
    graph: &StorageGraph,
    profile_filter: Option<ProfileKind>,
) -> PolicyPreview {
    let mut matches = Vec::new();
    let mut matched_ids: HashSet<String> = HashSet::new();

    for kind in [ProfileKind::System, ProfileKind::User, ProfileKind::HomeManager] {
        if let Some(f) = profile_filter {
            if f != kind {
                continue;
            }
        }
        let rule = match kind {
            ProfileKind::System => &policy.system,
            ProfileKind::User | ProfileKind::HomeManager => &policy.user,
        };
        if !rule.enabled {
            continue;
        }

        let mut gens: Vec<&Generation> = generations.iter().filter(|g| g.profile == kind).collect();
        // Sort newest first
        gens.sort_by(|a, b| b.number.cmp(&a.number));

        let keep_last = rule.keep_last.map(|k| k.max(1));

        for (rank, g) in gens.iter().enumerate() {
            if g.protected {
                continue;
            }
            // Non-conflicting safety-floor semantics (matches `nh clean`):
            // - If keep_last (K) is set, the newest K generations (rank < K) are ALWAYS kept,
            //   even if they exceed max_age_days.
            // - If both keep_last (K) and max_age_days (D) are set, a generation is only pruned
            //   when it is BOTH beyond the newest K AND older than D days.
            let should_delete_reason = match (keep_last, rule.max_age_days) {
                (Some(k), Some(days)) => {
                    if rank >= k && g.age_days >= days as i64 {
                        Some(format!("beyond newest {} & older than {}d", k, days))
                    } else {
                        None
                    }
                }
                (Some(k), None) => {
                    if rank >= k {
                        Some(format!("beyond newest {}", k))
                    } else {
                        None
                    }
                }
                (None, Some(days)) => {
                    if g.age_days >= days as i64 {
                        Some(format!("older than {}d", days))
                    } else {
                        None
                    }
                }
                (None, None) => None,
            };

            if let Some(reason) = should_delete_reason {
                matched_ids.insert(g.id.clone());
                matches.push(PolicyPreviewItem {
                    id: g.id.clone(),
                    profile: g.profile,
                    number: g.number,
                    created_at: g.created_at.clone(),
                    age_days: g.age_days,
                    unique_bytes: g.unique_bytes,
                    reason,
                });
            }
        }
    }

    let est = graph.estimate_reclaim(&matched_ids);
    let user_timer_status = check_user_timer_status();
    let detected_automations = detect_system_automations();
    let nixos_config_snippet = build_nixos_snippet(policy);

    PolicyPreview {
        policy: policy.clone(),
        matches,
        reclaimable_bytes: est.reclaimable_bytes,
        reclaimable_paths: est.reclaimable_paths,
        user_timer_status,
        detected_automations,
        nixos_config_snippet,
    }
}

fn parse_days_flag(text: &str) -> Option<u32> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    for (i, tok) in tokens.iter().enumerate() {
        if (*tok == "--delete-older-than" || *tok == "--keep-since") && i + 1 < tokens.len() {
            let val = tokens[i + 1].trim_end_matches('d');
            if let Ok(d) = val.parse::<u32>() {
                return Some(d);
            }
        }
    }
    None
}

fn parse_keep_flag(text: &str) -> Option<usize> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    for (i, tok) in tokens.iter().enumerate() {
        if (*tok == "--keep" || *tok == "-K") && i + 1 < tokens.len() {
            if let Ok(k) = tokens[i + 1].parse::<usize>() {
                return Some(k);
            }
        }
    }
    None
}

pub fn detect_system_automations() -> Vec<DetectedAutomation> {
    let specs: &[(&str, &str, bool, &str)] = &[
        ("nix-gc.timer", "nix-gc.service", true, "nix.gc.automatic = false;"),
        ("nh-clean.timer", "nh-clean.service", true, "programs.nh.clean.enable = false;"),
        ("nix-optimise.timer", "nix-optimise.service", false, "nix.optimise.automatic = false;"),
        ("nixos-upgrade.timer", "nixos-upgrade.service", false, "system.autoUpgrade.enable = false;"),
    ];

    let mut out = Vec::new();
    for (timer_unit, svc_unit, conflicts, hint) in specs {
        let active = Command::new("systemctl")
            .args(["is-active", timer_unit])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "active")
            .unwrap_or(false);
        let enabled = Command::new("systemctl")
            .args(["is-enabled", timer_unit])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|_| "not-found".to_string());

        if !active && enabled == "not-found" {
            continue;
        }

        let mut schedule = None;
        if let Ok(o) = Command::new("systemctl").args(["cat", timer_unit, "--no-pager"]).output() {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                if let Some(rest) = line.trim().strip_prefix("OnCalendar=") {
                    schedule = Some(rest.trim().to_string());
                    break;
                }
            }
        }

        let mut command_summary = None;
        let mut parsed_max_age_days = None;
        let mut parsed_keep_last = None;
        if let Ok(o) = Command::new("systemctl").args(["cat", svc_unit, "--no-pager"]).output() {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                if let Some(exec_val) = line.trim().strip_prefix("ExecStart=") {
                    let exec_path = exec_val.split_whitespace().next().unwrap_or("");
                    let content = if exec_path.starts_with("/nix/store/") {
                        fs::read_to_string(exec_path).unwrap_or_else(|_| exec_val.to_string())
                    } else {
                        exec_val.to_string()
                    };
                    parsed_max_age_days = parse_days_flag(&content);
                    parsed_keep_last = parse_keep_flag(&content);
                    let exec_line = content
                        .lines()
                        .find(|l| l.trim().starts_with("exec ") || l.contains("nix-collect-garbage") || l.contains("nh "))
                        .unwrap_or(exec_val)
                        .trim()
                        .to_string();
                    command_summary = Some(exec_line);
                    break;
                }
            }
        }

        out.push(DetectedAutomation {
            unit: (*timer_unit).to_string(),
            active,
            enabled,
            schedule,
            command_summary,
            parsed_max_age_days,
            parsed_keep_last,
            conflicts: *conflicts && active,
            disable_nix_hint: (*hint).to_string(),
        });
    }
    out
}

pub fn import_from_detected(
    detected: &[DetectedAutomation],
    current: &AutomationPolicy,
) -> (AutomationPolicy, String) {
    let mut next = current.clone();
    let mut notes = Vec::new();
    for d in detected {
        if d.unit == "nix-gc.timer" || d.unit == "nh-clean.timer" {
            if let Some(sched) = &d.schedule {
                let low = sched.to_lowercase();
                if low.contains("daily") {
                    next.schedule = "daily".to_string();
                } else if low.contains("monthly") {
                    next.schedule = "monthly".to_string();
                } else {
                    next.schedule = "weekly".to_string();
                }
            }
            next.system.enabled = true;
            next.system.max_age_days = d.parsed_max_age_days;
            next.system.keep_last = d.parsed_keep_last;
            next.run_gc = true;
            notes.push(format!(
                "{}: schedule={}, max_age={}, keep_last={}, run_gc=true",
                d.unit,
                next.schedule,
                d.parsed_max_age_days
                    .map(|v| format!("{}d", v))
                    .unwrap_or_else(|| "none".into()),
                d.parsed_keep_last
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "none".into()),
            ));
        }
    }
    let summary = if notes.is_empty() {
        "No NixOS cleanup timers found to import.".to_string()
    } else {
        format!("Imported {}", notes.join(" · "))
    };
    (next, summary)
}

pub fn disable_system_timer(unit: &str) -> Result<String, String> {
    let allowed = [
        "nix-gc.timer",
        "nh-clean.timer",
        "nix-optimise.timer",
        "nixos-upgrade.timer",
    ];
    if !allowed.contains(&unit) {
        return Err(format!("Refusing to modify unsupported unit '{}'", unit));
    }
    let pkexec = if std::path::Path::new("/run/wrappers/bin/pkexec").exists() {
        "/run/wrappers/bin/pkexec"
    } else {
        "pkexec"
    };
    let script = format!(
        "export PATH=\"/run/current-system/sw/bin:/run/wrappers/bin:$PATH\"; systemctl stop {} && systemctl mask --runtime {}",
        unit, unit
    );
    match Command::new(pkexec).args(["/bin/sh", "-c", &script]).output() {
        Ok(o) if o.status.success() => Ok(format!(
            "Stopped and runtime-masked {} for this boot (using /run/systemd/system since NixOS /etc/systemd/system is read-only).\n\nTo disable it permanently across reboots and nixos-rebuild switch, add the option shown in NixCtrl to /etc/nixos/configuration.nix.",
            unit
        )),
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            Err(if err.is_empty() {
                "Operation cancelled or failed.".to_string()
            } else {
                err
            })
        }
        Err(e) => Err(format!("Failed to launch pkexec: {}", e)),
    }
}

pub fn build_nixos_snippet(policy: &AutomationPolicy) -> String {
    let dates = match policy.schedule.as_str() {
        "daily" => "daily",
        "monthly" => "monthly",
        _ => "weekly",
    };
    let mut gc_opts = String::new();
    if let Some(days) = policy.system.max_age_days {
        gc_opts = format!("--delete-older-than {}d", days);
    } else if let Some(k) = policy.system.keep_last {
        gc_opts = format!("--delete-older-than {}d", (k * 7).max(7));
    }

    let keep_comment = policy
        .system
        .keep_last
        .map(|k| format!("  # Or keep last {} generations via nixctrl\n", k))
        .unwrap_or_default();

    format!(
        "# Add to your NixOS configuration.nix\n{{\n  nix.gc = {{\n    automatic = true;\n    dates = \"{}\";\n    options = \"{}\";\n  }};\n{}\n  # Optional: auto-optimise hardlinks in /nix/store\n  nix.settings.auto-optimise-store = true;\n}}",
        dates, gc_opts, keep_comment
    )
}

fn systemd_user_dir() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home).join(".config")
        });
    base.join("systemd/user")
}

pub fn check_user_timer_status() -> String {
    let out = Command::new("systemctl")
        .args(["--user", "is-active", "nixctrl-cleanup.timer"])
        .output();
    match out {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                "inactive".to_string()
            } else {
                s
            }
        }
        Err(_) => "unavailable".to_string(),
    }
}

pub fn sync_user_timer(policy: &AutomationPolicy) -> String {
    let dir = systemd_user_dir();
    if let Err(e) = fs::create_dir_all(&dir) {
        return format!("Failed to create systemd user dir: {}", e);
    }

    let service_path = dir.join("nixctrl-cleanup.service");
    let timer_path = dir.join("nixctrl-cleanup.timer");

    let exe = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "nixctrl".to_string());

    let on_calendar = match policy.schedule.as_str() {
        "daily" => "daily",
        "monthly" => "monthly",
        _ => "weekly",
    };

    let service_unit = format!(
        "[Unit]\nDescription=NixCtrl automated user profile generation cleanup\n\n[Service]\nType=oneshot\nExecStart={} cleanup --profile user --apply\n",
        exe
    );
    let timer_unit = format!(
        "[Unit]\nDescription=Schedule NixCtrl user profile cleanup ({})\n\n[Timer]\nOnCalendar={}\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n",
        on_calendar, on_calendar
    );

    if policy.user_timer_enabled {
        if let Err(e) = fs::write(&service_path, service_unit) {
            return format!("Failed to write service unit: {}", e);
        }
        if let Err(e) = fs::write(&timer_path, timer_unit) {
            return format!("Failed to write timer unit: {}", e);
        }
        let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).output();
        match Command::new("systemctl")
            .args(["--user", "enable", "--now", "nixctrl-cleanup.timer"])
            .output()
        {
            Ok(o) if o.status.success() => format!("User timer active ({})", on_calendar),
            Ok(o) => format!(
                "Timer enable failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            Err(e) => format!("Failed to run systemctl: {}", e),
        }
    } else {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "nixctrl-cleanup.timer"])
            .output();
        "User timer disabled".to_string()
    }
}

pub fn get_timer_history() -> TimerHistoryReport {
    let mut timers_summary = Vec::new();
    for args in [
        vec!["list-timers", "--all", "--no-pager", "nix-gc.timer", "nh-clean.timer"],
        vec!["--user", "list-timers", "--all", "--no-pager", "nixctrl-cleanup.timer"],
    ] {
        if let Ok(o) = Command::new("systemctl").args(&args).output() {
            for l in String::from_utf8_lossy(&o.stdout).lines() {
                let t = l.trim();
                if t.contains(".timer") {
                    timers_summary.push(t.to_string());
                }
            }
        }
    }

    let system_gc_logs = Command::new("journalctl")
        .args(["-u", "nix-gc.service", "-n", "18", "--no-pager", "--output=short-iso"])
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.to_string())
                .filter(|l| !l.trim().is_empty() && !l.starts_with("-- "))
                .collect()
        })
        .unwrap_or_default();

    let user_timer_logs = Command::new("journalctl")
        .args(["--user", "-u", "nixctrl-cleanup.service", "-n", "18", "--no-pager", "--output=short-iso"])
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(|l| l.to_string())
                .filter(|l| !l.trim().is_empty() && !l.starts_with("-- "))
                .collect()
        })
        .unwrap_or_default();

    TimerHistoryReport {
        timers_summary,
        system_gc_logs,
        user_timer_logs,
    }
}

pub fn run_policy_cleanup(
    policy: &AutomationPolicy,
    generations: &[Generation],
    graph: &StorageGraph,
    profile_filter: Option<ProfileKind>,
) -> DeleteResult {
    let preview = evaluate_policy(policy, generations, graph, profile_filter);
    let items: Vec<DeleteItem> = preview
        .matches
        .iter()
        .map(|m| DeleteItem {
            profile: m.profile,
            number: m.number,
        })
        .collect();

    if items.is_empty() {
        return DeleteResult {
            deleted: Vec::new(),
            skipped_protected: Vec::new(),
            errors: Vec::new(),
            gc_output: Some("No generations matched the retention policy.".to_string()),
            boot_updated: false,
        };
    }

    let is_background_user = matches!(
        profile_filter,
        Some(ProfileKind::User) | Some(ProfileKind::HomeManager)
    );

    if is_background_user {
        // Never invoke pkexec from a headless systemd --user timer
        let req = DeleteRequest {
            items,
            run_gc: false,
            update_boot: false,
            human_confirmed: true,
        };
        let mut res = delete_generations(&req, generations);
        if policy.run_gc && !res.deleted.is_empty() && res.errors.is_empty() {
            let sys_gc_active = preview.detected_automations.iter().any(|d| d.conflicts);
            if sys_gc_active {
                res.gc_output = Some(
                    "Skipped background GC because an active NixOS system GC timer (nix-gc.timer / nh-clean.timer) already handles store collection."
                        .to_string(),
                );
            } else {
                // Run rootless nix-collect-garbage via nix-daemon (no pkexec)
                match Command::new("nix-collect-garbage").output() {
                    Ok(out) => {
                        let combined = format!(
                            "{}\n{}",
                            String::from_utf8_lossy(&out.stdout),
                            String::from_utf8_lossy(&out.stderr)
                        )
                        .trim()
                        .to_string();
                        res.gc_output = Some(if combined.is_empty() {
                            "Rootless garbage collection completed.".to_string()
                        } else {
                            combined
                        });
                        if !out.status.success() {
                            res.errors.push("Rootless garbage collection failed.".to_string());
                        }
                    }
                    Err(e) => res
                        .errors
                        .push(format!("Failed to run nix-collect-garbage: {}", e)),
                }
            }
        }
        return res;
    }

    let req = DeleteRequest {
        items,
        run_gc: policy.run_gc,
        update_boot: policy.update_boot,
        human_confirmed: true,
    };
    delete_generations(&req, generations)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_gen(num: u64, age_days: i64, protected: bool) -> Generation {
        Generation {
            id: format!("system:{}", num),
            profile: ProfileKind::System,
            profile_path: "/nix/var/nix/profiles/system".into(),
            number: num,
            link_path: format!("/nix/var/nix/profiles/system-{}-link", num),
            store_path: format!("/nix/store/dummy-{}", num),
            created_at: "2026-10-01 00:00".into(),
            created_ts: 0,
            age_days,
            is_current: protected,
            is_booted: protected,
            is_latest: false,
            pinned: false,
            note: None,
            protected,
            nixos_version: None,
            label: None,
            kernel_version: None,
            system_arch: None,
            closure_bytes: Some(100),
            unique_bytes: 10,
            shared_bytes: 90,
            delta_from_prev_bytes: None,
            bin_count: 1,
            specialisations: vec![],
        }
    }

    #[test]
    fn test_keep_last_is_preserved_even_past_max_age_days() {
        // 5 generations that are all 60 days old; keep_last=5, max_age_days=30 -> 0 deleted!
        let gens = vec![
            mk_gen(15, 60, true),
            mk_gen(14, 60, false),
            mk_gen(13, 60, false),
            mk_gen(12, 60, false),
            mk_gen(11, 60, false),
        ];
        let pol = AutomationPolicy {
            system: ProfilePolicy {
                enabled: true,
                keep_last: Some(5),
                max_age_days: Some(30),
            },
            ..AutomationPolicy::default()
        };
        let preview = evaluate_policy(&pol, &gens, &StorageGraph::default(), Some(ProfileKind::System));
        assert!(preview.matches.is_empty(), "Newest 5 must always be kept even past 30d");
    }

    #[test]
    fn test_both_keep_last_and_max_age_only_deletes_old_excess() {
        // 7 generations: #17..#13 are newest 5; #12 is 10d old (keep); #11 is 45d old (delete)
        let gens = vec![
            mk_gen(17, 1, true),
            mk_gen(16, 2, false),
            mk_gen(15, 3, false),
            mk_gen(14, 4, false),
            mk_gen(13, 5, false),
            mk_gen(12, 10, false),
            mk_gen(11, 45, false),
        ];
        let pol = AutomationPolicy {
            system: ProfilePolicy {
                enabled: true,
                keep_last: Some(5),
                max_age_days: Some(30),
            },
            ..AutomationPolicy::default()
        };
        let preview = evaluate_policy(&pol, &gens, &StorageGraph::default(), Some(ProfileKind::System));
        assert_eq!(preview.matches.len(), 1);
        assert_eq!(preview.matches[0].number, 11);
    }
}
