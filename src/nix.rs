use crate::metadata::load_metadata;
use crate::models::{
    BloatItem, BootEntry, BootMenuReport, CacheEntry, DeleteItem, DeleteRequest, DeleteResult,
    EstimateReclaimResponse, FailedUnit, FlakeInputInfo, FlakeReport, GcRequest, GcResult,
    GcRootInfo, Generation, GenerationDetail, GenerationDiff, NixCacheReport, NixConfigHealth,
    PackageItem, ProfileInfo, ProfileKind, SpecialisationDetail, StorageSummary, StoreStats,
    SubstituterStatus, SubsystemChange, SwitchRequest, SwitchResult, SystemHealth,
    WhyDependsResult,
};
use chrono::{DateTime, Local, Utc};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const SYSTEM_PROFILE_PATH: &str = "/nix/var/nix/profiles/system";
const PKEXEC_ENV_PREFIX: &str = "export PATH=\"/run/current-system/sw/bin:/run/wrappers/bin:$PATH\"; ";

fn pkexec_bin() -> &'static str {
    if Path::new("/run/wrappers/bin/pkexec").exists() {
        "/run/wrappers/bin/pkexec"
    } else {
        "pkexec"
    }
}

pub fn user_profile_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let xdg = PathBuf::from(&home).join(".local/state/nix/profiles/profile");
    if xdg.exists() || xdg.parent().map(|p| p.exists()).unwrap_or(false) {
        return xdg;
    }
    let user = std::env::var("USER").unwrap_or_else(|_| "root".to_string());
    PathBuf::from(format!("/nix/var/nix/profiles/per-user/{}/profile", user))
}

pub fn home_manager_profile_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let xdg = PathBuf::from(&home).join(".local/state/nix/profiles/home-manager");
    if xdg.exists() || xdg.parent().map(|p| p.exists()).unwrap_or(false) {
        return xdg;
    }
    let user = std::env::var("USER").unwrap_or_else(|_| "root".to_string());
    PathBuf::from(format!("/nix/var/nix/profiles/per-user/{}/home-manager", user))
}

pub fn profile_path_for(kind: ProfileKind) -> PathBuf {
    match kind {
        ProfileKind::System => PathBuf::from(SYSTEM_PROFILE_PATH),
        ProfileKind::User => user_profile_path(),
        ProfileKind::HomeManager => home_manager_profile_path(),
    }
}

pub fn get_fs_stats(path: &str) -> Option<StoreStats> {
    if !Path::new(path).exists() {
        return None;
    }
    let out = Command::new("df")
        .args(["-B1", "--output=source,size,used,avail,pcent", path])
        .output()
        .ok()?;

    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(line) = text.lines().nth(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 5 {
                let total = cols[1].parse::<u64>().unwrap_or(0);
                let used = cols[2].parse::<u64>().unwrap_or(0);
                let avail = cols[3].parse::<u64>().unwrap_or(0);
                let pct = cols[4].trim_end_matches('%').parse::<f32>().unwrap_or(0.0);
                return Some(StoreStats {
                    store_path: path.to_string(),
                    filesystem: cols[0].to_string(),
                    total_bytes: total,
                    used_bytes: used,
                    available_bytes: avail,
                    used_percent: pct,
                });
            }
        }
    }
    None
}

pub fn get_store_stats() -> StoreStats {
    get_fs_stats("/nix/store").unwrap_or(StoreStats {
        store_path: "/nix/store".to_string(),
        filesystem: "unknown".to_string(),
        total_bytes: 0,
        used_bytes: 0,
        available_bytes: 0,
        used_percent: 0.0,
    })
}

pub fn get_boot_stats() -> Option<StoreStats> {
    get_fs_stats("/boot")
}

fn parse_gen_number(filename: &str, prefix: &str) -> Option<u64> {
    let rest = filename.strip_prefix(prefix)?;
    let num_str = rest.strip_suffix("-link")?;
    num_str.parse::<u64>().ok()
}

fn extract_kernel_version(kernel_target: &str) -> Option<String> {
    // e.g. /nix/store/...-linux-6.18.57/bzImage -> 6.18.57
    for part in kernel_target.split('/') {
        if let Some(idx) = part.find("-linux-") {
            let ver = &part[idx + 7..];
            if !ver.is_empty() {
                return Some(ver.to_string());
            }
        }
    }
    None
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn count_dir_entries(path: &Path) -> usize {
    fs::read_dir(path)
        .map(|rd| rd.filter_map(|e| e.ok()).count())
        .unwrap_or(0)
}

pub fn scan_profile(kind: ProfileKind) -> (ProfileInfo, Vec<Generation>) {
    let profile_path = profile_path_for(kind);
    let prefix = match kind {
        ProfileKind::System => "system-",
        ProfileKind::User => "profile-",
        ProfileKind::HomeManager => "home-manager-",
    };
    let display_name = match kind {
        ProfileKind::System => "NixOS System",
        ProfileKind::User => "User Profile",
        ProfileKind::HomeManager => "Home Manager",
    };

    let dir = match profile_path.parent() {
        Some(p) if p.exists() => p,
        _ => {
            return (
                ProfileInfo {
                    kind,
                    name: display_name.to_string(),
                    path: profile_path.to_string_lossy().to_string(),
                    exists: false,
                    requires_root: kind == ProfileKind::System,
                    generation_count: 0,
                    current_generation: None,
                    booted_generation: None,
                },
                Vec::new(),
            );
        }
    };

    let current_link_num = fs::read_link(&profile_path)
        .ok()
        .and_then(|t| t.file_name().map(|n| n.to_string_lossy().to_string()))
        .and_then(|name| parse_gen_number(&name, prefix));

    let current_system_store = if kind == ProfileKind::System {
        fs::read_link("/run/current-system")
            .ok()
            .map(|p| p.to_string_lossy().to_string())
    } else {
        None
    };

    let booted_system_store = if kind == ProfileKind::System {
        fs::read_link("/run/booted-system")
            .ok()
            .map(|p| p.to_string_lossy().to_string())
    } else {
        None
    };

    let mut raw_entries: Vec<(u64, PathBuf, String, i64)> = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            if let Some(num) = parse_gen_number(&fname, prefix) {
                let link_path = entry.path();
                let store_path = fs::read_link(&link_path)
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                let created_ts = fs::symlink_metadata(&link_path)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|st| st.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                raw_entries.push((num, link_path, store_path, created_ts));
            }
        }
    }

    raw_entries.sort_by(|a, b| b.0.cmp(&a.0));
    let max_num = raw_entries.first().map(|e| e.0);

    let now_ts = Utc::now().timestamp();
    let mut current_gen = current_link_num;
    let mut booted_gen = None;
    let mut generations = Vec::with_capacity(raw_entries.len());

    for (num, link_path, store_path, created_ts) in raw_entries {
        let is_current = current_link_num == Some(num)
            || current_system_store.as_deref() == Some(store_path.as_str());
        if is_current && current_gen.is_none() {
            current_gen = Some(num);
        }
        let is_booted = booted_system_store.as_deref() == Some(store_path.as_str());
        if is_booted {
            booted_gen = Some(num);
        }
        let is_latest = max_num == Some(num);

        let dt = DateTime::<Utc>::from_timestamp(created_ts, 0)
            .map(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let age_days = ((now_ts - created_ts).max(0)) / 86_400;

        let mut nixos_version = None;
        let mut label = None;
        let mut kernel_version = None;
        let mut system_arch = None;
        let mut specialisations = Vec::new();
        let bin_count;

        if kind == ProfileKind::System {
            let gen_dir = Path::new(&store_path);
            nixos_version = read_trimmed(&gen_dir.join("nixos-version"));
            system_arch = read_trimmed(&gen_dir.join("system"));

            if let Ok(kernel_target) = fs::read_link(gen_dir.join("kernel")) {
                kernel_version = extract_kernel_version(&kernel_target.to_string_lossy());
            }

            if let Some(boot_raw) = read_trimmed(&gen_dir.join("boot.json")) {
                if let Ok(v) = serde_json::from_str::<Value>(&boot_raw) {
                    if let Some(l) = v
                        .pointer("/org.nixos.bootspec.v1/label")
                        .and_then(|x| x.as_str())
                    {
                        label = Some(l.to_string());
                    }
                    if let Some(specs) = v
                        .pointer("/org.nixos.specialisation.v1")
                        .and_then(|x| x.as_object())
                    {
                        specialisations = specs.keys().cloned().collect();
                        specialisations.sort();
                    }
                }
            }
            bin_count = count_dir_entries(&gen_dir.join("sw/bin"));
        } else {
            bin_count = count_dir_entries(&Path::new(&store_path).join("bin"));
        }

        let protected = is_current || is_booted;
        let closure_bytes = None;

        generations.push(Generation {
            id: format!("{}:{}", kind.as_str(), num),
            profile: kind,
            profile_path: profile_path.to_string_lossy().to_string(),
            number: num,
            link_path: link_path.to_string_lossy().to_string(),
            store_path,
            created_at: dt,
            created_ts,
            age_days,
            is_current,
            is_booted,
            is_latest,
            pinned: false,
            note: None,
            protected,
            nixos_version,
            label,
            kernel_version,
            system_arch,
            closure_bytes,
            unique_bytes: 0,
            shared_bytes: 0,
            delta_from_prev_bytes: None,
            bin_count,
            specialisations,
        });
    }

    let info = ProfileInfo {
        kind,
        name: display_name.to_string(),
        path: profile_path.to_string_lossy().to_string(),
        exists: !generations.is_empty() || profile_path.exists(),
        requires_root: kind == ProfileKind::System,
        generation_count: generations.len(),
        current_generation: current_gen,
        booted_generation: booted_gen,
    };

    (info, generations)
}

#[derive(Debug, Clone, Default)]
pub struct StorageGraph {
    /// Map of store_path -> NAR size in bytes
    pub path_sizes: HashMap<String, u64>,
    /// Map of generation_id -> Vec of store_path strings in its closure
    pub gen_closures: HashMap<String, Vec<String>>,
    /// Map of store_path -> how many generations reference it
    pub ref_counts: HashMap<String, usize>,
    /// Set of protected generation IDs
    pub protected_ids: HashSet<String>,
}

impl StorageGraph {
    pub fn estimate_reclaim(&self, selected_ids: &HashSet<String>) -> EstimateReclaimResponse {
        // Count how many times each path is referenced by selected (non-protected) generations
        let mut selected_counts: HashMap<&str, usize> = HashMap::new();
        for id in selected_ids {
            if self.protected_ids.contains(id) {
                continue;
            }
            if let Some(paths) = self.gen_closures.get(id) {
                for p in paths {
                    *selected_counts.entry(p.as_str()).or_insert(0) += 1;
                }
            }
        }

        let mut reclaimable_bytes = 0u64;
        let mut freed: Vec<PackageItem> = Vec::new();
        for (path, sel_cnt) in selected_counts {
            let total_cnt = self.ref_counts.get(path).copied().unwrap_or(0);
            if total_cnt > 0 && sel_cnt >= total_cnt {
                let sz = self.path_sizes.get(path).copied().unwrap_or(0);
                reclaimable_bytes += sz;
                freed.push(PackageItem {
                    name: strip_store_name(path),
                    store_path: path.to_string(),
                    size_bytes: Some(sz),
                });
            }
        }

        freed.sort_by(|a, b| b.size_bytes.unwrap_or(0).cmp(&a.size_bytes.unwrap_or(0)));
        let reclaimable_paths = freed.len();
        freed.truncate(20);

        EstimateReclaimResponse {
            reclaimable_bytes,
            reclaimable_paths,
            top_freed_paths: freed,
        }
    }

    pub fn unique_paths_for(&self, gen_id: &str) -> Vec<PackageItem> {
        let mut out = Vec::new();
        if let Some(paths) = self.gen_closures.get(gen_id) {
            for p in paths {
                if self.ref_counts.get(p).copied().unwrap_or(0) == 1 {
                    let sz = self.path_sizes.get(p).copied().unwrap_or(0);
                    out.push(PackageItem {
                        name: strip_store_name(p),
                        store_path: p.clone(),
                        size_bytes: Some(sz),
                    });
                }
            }
        }
        out.sort_by(|a, b| b.size_bytes.unwrap_or(0).cmp(&a.size_bytes.unwrap_or(0)));
        out
    }

    pub fn top_bloat_items(&self, limit: usize) -> Vec<BloatItem> {
        let mut protected_paths: HashSet<&str> = HashSet::new();
        for pid in &self.protected_ids {
            if let Some(paths) = self.gen_closures.get(pid) {
                for p in paths {
                    protected_paths.insert(p.as_str());
                }
            }
        }
        let mut items: Vec<BloatItem> = self
            .path_sizes
            .iter()
            .map(|(path, sz)| BloatItem {
                name: strip_store_name(path),
                store_path: path.clone(),
                size_bytes: *sz,
                ref_count: self.ref_counts.get(path).copied().unwrap_or(0),
                in_protected: protected_paths.contains(path.as_str()),
            })
            .collect();
        items.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
        items.truncate(limit);
        items
    }
}

fn batch_nar_sizes(all_paths: &[String]) -> HashMap<String, u64> {
    if all_paths.is_empty() {
        return HashMap::new();
    }
    let chunks: Vec<&[String]> = all_paths.chunks(500).collect();
    let partials: Vec<HashMap<String, u64>> = std::thread::scope(|s| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| {
                s.spawn(move || {
                    let mut local = HashMap::with_capacity(chunk.len());
                    let out = Command::new("nix")
                        .args(["--extra-experimental-features", "nix-command", "path-info", "-s"])
                        .args(chunk)
                        .output();
                    if let Ok(output) = out {
                        if output.status.success() {
                            let stdout = String::from_utf8_lossy(&output.stdout);
                            for line in stdout.lines() {
                                let mut parts = line.split_whitespace();
                                if let (Some(path), Some(size_str)) = (parts.next(), parts.next()) {
                                    if let Ok(bytes) = size_str.parse::<u64>() {
                                        local.insert(path.to_string(), bytes);
                                    }
                                }
                            }
                        }
                    }
                    local
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    let mut map = HashMap::with_capacity(all_paths.len());
    for part in partials {
        map.extend(part);
    }
    map
}

fn query_closure_paths(store_path: &str) -> Vec<String> {
    let out = Command::new("nix-store")
        .args(["-qR", store_path])
        .output();
    if let Ok(output) = out {
        if output.status.success() {
            return String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
        }
    }
    Vec::new()
}

fn compute_storage_analytics(generations: &mut [Generation]) -> (StorageSummary, StorageGraph) {
    // Query closures in parallel once per unique generation store_path
    let unique_store_paths: Vec<String> = generations
        .iter()
        .filter(|g| !g.store_path.is_empty())
        .map(|g| g.store_path.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let closure_pairs: Vec<(String, Vec<String>)> = std::thread::scope(|s| {
        let handles: Vec<_> = unique_store_paths
            .iter()
            .map(|sp| {
                s.spawn(move || (sp.clone(), query_closure_paths(sp)))
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let closure_by_store: HashMap<String, Vec<String>> = closure_pairs.into_iter().collect();

    let mut graph = StorageGraph::default();
    let mut protected_paths: HashSet<String> = HashSet::new();

    for g in generations.iter() {
        if g.protected {
            graph.protected_ids.insert(g.id.clone());
        }
        let paths = closure_by_store
            .get(&g.store_path)
            .cloned()
            .unwrap_or_default();
        for p in &paths {
            *graph.ref_counts.entry(p.clone()).or_insert(0) += 1;
            if g.protected {
                protected_paths.insert(p.clone());
            }
        }
        graph.gen_closures.insert(g.id.clone(), paths);
    }

    let all_unique_paths: Vec<String> = graph.ref_counts.keys().cloned().collect();
    graph.path_sizes = batch_nar_sizes(&all_unique_paths);

    // Populate per-generation unique_bytes, shared_bytes, and fallback closure_bytes
    for g in generations.iter_mut() {
        let mut unique = 0u64;
        let mut total = 0u64;
        if let Some(paths) = graph.gen_closures.get(&g.id) {
            for p in paths {
                let sz = graph.path_sizes.get(p).copied().unwrap_or(0);
                total += sz;
                if graph.ref_counts.get(p).copied().unwrap_or(0) == 1 {
                    unique += sz;
                }
            }
        }
        let closure = g.closure_bytes.unwrap_or(total);
        g.closure_bytes = Some(closure);
        g.unique_bytes = unique;
        g.shared_bytes = closure.saturating_sub(unique);
    }

    // Compute delta_from_prev_bytes within each profile (generations are sorted newest-first per profile)
    for kind in [ProfileKind::System, ProfileKind::User, ProfileKind::HomeManager] {
        let indices: Vec<usize> = generations
            .iter()
            .enumerate()
            .filter(|(_, g)| g.profile == kind)
            .map(|(i, _)| i)
            .collect();
        for w in indices.windows(2) {
            let cur_idx = w[0];
            let prev_idx = w[1];
            if let (Some(c), Some(p)) = (
                generations[cur_idx].closure_bytes,
                generations[prev_idx].closure_bytes,
            ) {
                generations[cur_idx].delta_from_prev_bytes = Some(c as i64 - p as i64);
            }
        }
    }

    let mut total_generations_bytes = 0u64;
    let mut protected_base_bytes = 0u64;
    let mut reclaimable_paths = 0usize;

    for path in graph.ref_counts.keys() {
        let sz = graph.path_sizes.get(path).copied().unwrap_or(0);
        total_generations_bytes += sz;
        if protected_paths.contains(path) {
            protected_base_bytes += sz;
        } else {
            reclaimable_paths += 1;
        }
    }

    let summary = StorageSummary {
        total_generations_bytes,
        protected_base_bytes,
        reclaimable_total_bytes: total_generations_bytes.saturating_sub(protected_base_bytes),
        total_unique_paths: graph.ref_counts.len(),
        reclaimable_paths,
    };

    (summary, graph)
}

pub fn scan_all_profiles() -> (
    Vec<ProfileInfo>,
    Vec<Generation>,
    StoreStats,
    Option<StoreStats>,
    StorageSummary,
    StorageGraph,
) {
    let meta = load_metadata();
    let (sys_info, sys_gens) = scan_profile(ProfileKind::System);
    let (usr_info, usr_gens) = scan_profile(ProfileKind::User);
    let (hm_info, hm_gens) = scan_profile(ProfileKind::HomeManager);
    let mut profiles = vec![sys_info, usr_info];
    let mut all = Vec::with_capacity(sys_gens.len() + usr_gens.len() + hm_gens.len());
    all.extend(sys_gens);
    all.extend(usr_gens);
    if hm_info.exists || !hm_gens.is_empty() {
        profiles.push(hm_info);
        all.extend(hm_gens);
    }
    for g in &mut all {
        if meta.pinned.contains(&g.id) {
            g.pinned = true;
            g.protected = true;
        }
        if let Some(note) = meta.notes.get(&g.id) {
            if !note.trim().is_empty() {
                g.note = Some(note.clone());
            }
        }
    }
    let (summary, graph) = compute_storage_analytics(&mut all);
    let stats = get_store_stats();
    let boot = get_boot_stats();
    (profiles, all, stats, boot, summary, graph)
}

pub fn list_gc_roots() -> Vec<GcRootInfo> {
    let out = Command::new("nix-store")
        .args(["--gc", "--print-roots"])
        .output();
    let Ok(output) = out else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let home = std::env::var("HOME").unwrap_or_default();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut raw_roots: Vec<GcRootInfo> = Vec::new();

    for line in stdout.lines() {
        let Some((left, right)) = line.split_once(" -> ") else {
            continue;
        };
        let link = left.trim().trim_matches('"').to_string();
        let store = right.trim().to_string();
        if link.is_empty() || link == "{censored}" || !store.starts_with("/nix/store/") {
            continue;
        }

        let fname = Path::new(&link)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        let is_profile = link.starts_with("/nix/var/nix/profiles/")
            || link.contains("/.local/state/nix/profiles/")
            || link.starts_with("/run/current-system")
            || link.starts_with("/run/booted-system");

        let category = if is_profile {
            "profile"
        } else if link.contains("/.direnv/") {
            "direnv"
        } else if fname == "result" || fname.starts_with("result-") {
            "result"
        } else if link.contains("/gcroots/") || link.contains("/.gcroots/") {
            "gcroot"
        } else {
            "other"
        };

        // Only allow unlinking symlinks inside $HOME that are not profiles
        let in_home = !home.is_empty() && link.starts_with(&home);
        let is_symlink = fs::symlink_metadata(&link)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        let removable = in_home
            && is_symlink
            && !is_profile
            && matches!(category, "result" | "direnv" | "gcroot");

        raw_roots.push(GcRootInfo {
            link_path: link,
            store_name: strip_store_name(&store),
            store_path: store,
            category: category.to_string(),
            closure_bytes: None,
            removable,
        });
    }

    // Batch-query closure sizes for all non-profile roots
    let store_paths: Vec<String> = raw_roots
        .iter()
        .filter(|r| r.category != "profile")
        .map(|r| r.store_path.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    if !store_paths.is_empty() {
        let mut sizes: HashMap<String, u64> = HashMap::new();
        for chunk in store_paths.chunks(100) {
            if let Ok(o) = Command::new("nix")
                .args(["--extra-experimental-features", "nix-command", "path-info", "-S"])
                .args(chunk)
                .output()
            {
                if o.status.success() {
                    for l in String::from_utf8_lossy(&o.stdout).lines() {
                        let mut parts = l.split_whitespace();
                        if let (Some(p), Some(s)) = (parts.next(), parts.next()) {
                            if let Ok(b) = s.parse::<u64>() {
                                sizes.insert(p.to_string(), b);
                            }
                        }
                    }
                }
            }
        }
        for r in &mut raw_roots {
            if let Some(sz) = sizes.get(&r.store_path) {
                r.closure_bytes = Some(*sz);
            }
        }
    }

    // Sort non-profile roots first, largest closure first
    raw_roots.sort_by(|a, b| {
        let a_prof = a.category == "profile";
        let b_prof = b.category == "profile";
        a_prof
            .cmp(&b_prof)
            .then_with(|| b.closure_bytes.unwrap_or(0).cmp(&a.closure_bytes.unwrap_or(0)))
            .then_with(|| a.link_path.cmp(&b.link_path))
    });
    raw_roots
}

pub fn remove_gc_root(link_path: &str) -> Result<(), String> {
    let home = std::env::var("HOME").unwrap_or_default();
    if home.is_empty() || !link_path.starts_with(&home) {
        return Err("Refusing to remove GC root outside your home directory.".to_string());
    }
    if link_path.contains("/.local/state/nix/profiles/") {
        return Err("Refusing to remove a Nix profile link directly.".to_string());
    }
    let meta = fs::symlink_metadata(link_path).map_err(|e| format!("Not found: {}", e))?;
    if !meta.file_type().is_symlink() {
        return Err("Target is not a symlink; refusing to remove.".to_string());
    }
    fs::remove_file(link_path).map_err(|e| format!("Failed to unlink: {}", e))
}

pub fn run_dry_activate() -> GcResult {
    let cmd_str = format!("{}nixos-rebuild dry-activate", PKEXEC_ENV_PREFIX);
    match Command::new(pkexec_bin())
        .args(["/bin/sh", "-c", &cmd_str])
        .output()
    {
        Ok(out) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .trim()
            .to_string();
            GcResult {
                ok: out.status.success(),
                output: if combined.is_empty() {
                    if out.status.success() {
                        "Dry-activate succeeded with no pending changes.".to_string()
                    } else {
                        "Dry-activate cancelled or failed.".to_string()
                    }
                } else {
                    combined
                },
            }
        }
        Err(e) => GcResult {
            ok: false,
            output: format!("Failed to launch pkexec: {}", e),
        },
    }
}

pub fn inspect_boot_menu() -> BootMenuReport {
    let script = format!(
        "{}echo '===LOADER==='; cat /boot/loader/loader.conf 2>/dev/null || true; for f in /boot/loader/entries/*.conf; do [ -f \"$f\" ] || continue; echo \"===ENTRY===$(basename \"$f\")\"; cat \"$f\"; done",
        PKEXEC_ENV_PREFIX
    );

    let out = match Command::new(pkexec_bin())
        .args(["/bin/sh", "-c", &script])
        .output()
    {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).to_string(),
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            return BootMenuReport {
                ok: false,
                loader_timeout: None,
                default_entry: None,
                entries: vec![],
                error: Some(if err.is_empty() {
                    "Authentication cancelled or /boot/loader not found.".to_string()
                } else {
                    err
                }),
            };
        }
        Err(e) => {
            return BootMenuReport {
                ok: false,
                loader_timeout: None,
                default_entry: None,
                entries: vec![],
                error: Some(format!("Failed to launch pkexec: {}", e)),
            };
        }
    };

    let mut loader_timeout = None;
    let mut default_entry = None;
    let mut entries: Vec<BootEntry> = Vec::new();
    let mut mode = "";
    let mut cur_entry: Option<BootEntry> = None;

    for line in out.lines() {
        let trimmed = line.trim();
        if trimmed == "===LOADER===" {
            mode = "loader";
            continue;
        }
        if let Some(fname) = trimmed.strip_prefix("===ENTRY===") {
            if let Some(e) = cur_entry.take() {
                entries.push(e);
            }
            mode = "entry";
            cur_entry = Some(BootEntry {
                filename: fname.to_string(),
                title: fname.to_string(),
                version: None,
                linux: None,
                is_default: false,
            });
            continue;
        }
        if mode == "loader" {
            if let Some(val) = trimmed.strip_prefix("timeout ") {
                loader_timeout = Some(val.trim().to_string());
            } else if let Some(val) = trimmed.strip_prefix("default ") {
                default_entry = Some(val.trim().to_string());
            }
        } else if mode == "entry" {
            if let Some(e) = cur_entry.as_mut() {
                if let Some(val) = trimmed.strip_prefix("title ") {
                    e.title = val.trim().to_string();
                } else if let Some(val) = trimmed.strip_prefix("version ") {
                    e.version = Some(val.trim().to_string());
                } else if let Some(val) = trimmed.strip_prefix("linux ") {
                    e.linux = Some(val.trim().to_string());
                }
            }
        }
    }
    if let Some(e) = cur_entry.take() {
        entries.push(e);
    }

    if let Some(ref def) = default_entry {
        for e in &mut entries {
            if e.filename == *def || e.filename.trim_end_matches(".conf") == def.trim_end_matches(".conf") {
                e.is_default = true;
            }
        }
    }
    entries.sort_by(|a, b| b.filename.cmp(&a.filename));

    BootMenuReport {
        ok: true,
        loader_timeout,
        default_entry,
        entries,
        error: None,
    }
}

pub fn set_boot_oneshot(entry: &str) -> GcResult {
    if entry.is_empty()
        || !entry.ends_with(".conf")
        || !entry
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return GcResult {
            ok: false,
            output: "Invalid systemd-boot entry filename.".to_string(),
        };
    }

    let script = format!(
        "{}bootctl set-oneshot {}",
        PKEXEC_ENV_PREFIX, entry
    );
    match Command::new(pkexec_bin())
        .args(["/bin/sh", "-c", &script])
        .output()
    {
        Ok(out) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .trim()
            .to_string();
            GcResult {
                ok: out.status.success(),
                output: if combined.is_empty() {
                    if out.status.success() {
                        format!(
                            "One-shot boot entry set to '{}'. Your next reboot will boot this entry once, then automatically return to your default.",
                            entry
                        )
                    } else {
                        "Setting boot-once entry was cancelled or failed.".to_string()
                    }
                } else {
                    combined
                },
            }
        }
        Err(e) => GcResult {
            ok: false,
            output: format!("Failed to launch pkexec: {}", e),
        },
    }
}

pub fn inspect_nix_config_health() -> NixConfigHealth {
    let mut raw_subs: Vec<String> = Vec::new();
    let mut trusted_users: Vec<String> = Vec::new();
    let mut max_jobs = "unknown".to_string();
    let mut cores = "unknown".to_string();
    let mut auto_optimise_store = false;

    if let Ok(o) = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command", "config", "show"])
        .output()
    {
        if o.status.success() {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                if let Some((k, v)) = line.split_once(" = ") {
                    match k.trim() {
                        "substituters" => {
                            raw_subs = v.split_whitespace().map(|s| s.to_string()).collect();
                        }
                        "trusted-users" => {
                            trusted_users = v.split_whitespace().map(|s| s.to_string()).collect();
                        }
                        "max-jobs" => max_jobs = v.trim().to_string(),
                        "cores" => cores = v.trim().to_string(),
                        "auto-optimise-store" => auto_optimise_store = v.trim() == "true",
                        _ => {}
                    }
                }
            }
        }
    }

    let current_user = std::env::var("USER").unwrap_or_default();
    let user_groups = Command::new("id")
        .arg("-Gn")
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .map(|s| format!("@{}", s))
                .collect::<HashSet<String>>()
        })
        .unwrap_or_default();

    let current_user_trusted = trusted_users
        .iter()
        .any(|t| t == "*" || t == &current_user || user_groups.contains(t));

    // Probe each substituter's /nix-cache-info in parallel
    let substituters: Vec<SubstituterStatus> = std::thread::scope(|s| {
        let handles: Vec<_> = raw_subs
            .iter()
            .map(|url| {
                s.spawn(move || {
                    let probe_url = format!("{}/nix-cache-info", url.trim_end_matches('/'));
                    let t0 = std::time::Instant::now();
                    let out = Command::new("curl")
                        .args(["-sS", "-o", "/dev/null", "-w", "%{http_code}", "--max-time", "4", &probe_url])
                        .output();
                    let latency_ms = t0.elapsed().as_millis() as u64;
                    let code = out
                        .ok()
                        .filter(|o| o.status.success())
                        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u16>().ok());
                    let ok = matches!(code, Some(200..=399));
                    SubstituterStatus {
                        url: url.clone(),
                        ok,
                        status_code: code,
                        latency_ms,
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    NixConfigHealth {
        substituters,
        trusted_users,
        current_user,
        current_user_trusted,
        max_jobs,
        cores,
        auto_optimise_store,
    }
}

pub fn verify_nix_store(deep_repair: bool) -> GcResult {
    let out = if deep_repair {
        let script = format!(
            "{}nix-store --verify --check-contents --repair",
            PKEXEC_ENV_PREFIX
        );
        Command::new(pkexec_bin())
            .args(["/bin/sh", "-c", &script])
            .output()
    } else {
        Command::new("nix-store").arg("--verify").output()
    };

    match out {
        Ok(o) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            )
            .trim()
            .to_string();
            GcResult {
                ok: o.status.success(),
                output: if combined.is_empty() {
                    if o.status.success() {
                        "Nix store verification passed with zero errors.".to_string()
                    } else {
                        "Store verification cancelled or failed.".to_string()
                    }
                } else {
                    combined
                },
            }
        }
        Err(e) => GcResult {
            ok: false,
            output: format!("Failed to run nix-store --verify: {}", e),
        },
    }
}

pub fn run_optimise() -> GcResult {
    let cmd_str = format!("{}nix-store --optimise", PKEXEC_ENV_PREFIX);
    match Command::new(pkexec_bin())
        .args(["/bin/sh", "-c", &cmd_str])
        .output()
    {
        Ok(out) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .trim()
            .to_string();
            GcResult {
                ok: out.status.success(),
                output: if combined.is_empty() {
                    if out.status.success() {
                        "Store optimisation completed (hardlinked identical files).".to_string()
                    } else {
                        "Store optimisation cancelled or failed.".to_string()
                    }
                } else {
                    combined
                },
            }
        }
        Err(e) => GcResult {
            ok: false,
            output: format!("Failed to launch pkexec: {}", e),
        },
    }
}

fn list_binaries(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            out.push(entry.file_name().to_string_lossy().to_string());
        }
    }
    out.sort();
    out
}

fn strip_store_name(store_path: &str) -> String {
    let base = store_path.rsplit('/').next().unwrap_or(store_path);
    if base.len() > 33 && base.as_bytes()[32] == b'-' {
        base[33..].to_string()
    } else {
        base.to_string()
    }
}

fn list_store_references(target: &Path) -> Vec<PackageItem> {
    if !target.exists() {
        return Vec::new();
    }
    let out = Command::new("nix-store")
        .args(["-q", "--references"])
        .arg(target)
        .output();

    let mut items = Vec::new();
    if let Ok(output) = out {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            for line in text.lines() {
                let p = line.trim();
                if !p.is_empty() {
                    items.push(PackageItem {
                        name: strip_store_name(p),
                        store_path: p.to_string(),
                        size_bytes: None,
                    });
                }
            }
        }
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    items
}

pub fn get_generation_detail(gen: &Generation, graph: Option<&StorageGraph>) -> GenerationDetail {
    let gen_dir = Path::new(&gen.store_path);
    let mut kernel_path = None;
    let mut initrd_path = None;
    let mut kernel_params = Vec::new();
    let mut specialisations_detail = Vec::new();
    let mut boot_json_raw = None;
    let unique_paths = graph
        .map(|g| g.unique_paths_for(&gen.id))
        .unwrap_or_default();

    if gen.profile == ProfileKind::System {
        kernel_path = fs::read_link(gen_dir.join("kernel"))
            .ok()
            .map(|p| p.to_string_lossy().to_string());
        initrd_path = fs::read_link(gen_dir.join("initrd"))
            .ok()
            .map(|p| p.to_string_lossy().to_string());

        if let Some(params_raw) = read_trimmed(&gen_dir.join("kernel-params")) {
            kernel_params = params_raw.split_whitespace().map(|s| s.to_string()).collect();
        }

        if let Some(boot_raw) = read_trimmed(&gen_dir.join("boot.json")) {
            if let Ok(v) = serde_json::from_str::<Value>(&boot_raw) {
                if let Some(specs) = v
                    .pointer("/org.nixos.specialisation.v1")
                    .and_then(|x| x.as_object())
                {
                    for (name, val) in specs {
                        let b = val.get("org.nixos.bootspec.v1");
                        specialisations_detail.push(SpecialisationDetail {
                            name: name.clone(),
                            label: b
                                .and_then(|x| x.get("label"))
                                .and_then(|x| x.as_str())
                                .map(|s| s.to_string()),
                            kernel: b
                                .and_then(|x| x.get("kernel"))
                                .and_then(|x| x.as_str())
                                .and_then(extract_kernel_version),
                            toplevel: b
                                .and_then(|x| x.get("toplevel"))
                                .and_then(|x| x.as_str())
                                .map(|s| s.to_string()),
                        });
                    }
                    specialisations_detail.sort_by(|a, b| a.name.cmp(&b.name));
                }
            }
            boot_json_raw = Some(boot_raw);
        }

        let binaries = list_binaries(&gen_dir.join("sw/bin"));
        let store_packages = list_store_references(&gen_dir.join("sw"));

        GenerationDetail {
            generation: gen.clone(),
            kernel_path,
            initrd_path,
            kernel_params,
            specialisations_detail,
            binaries,
            store_packages,
            unique_paths,
            boot_json_raw,
        }
    } else {
        let binaries = list_binaries(&gen_dir.join("bin"));
        let store_packages = list_store_references(gen_dir);
        GenerationDetail {
            generation: gen.clone(),
            kernel_path,
            initrd_path,
            kernel_params,
            specialisations_detail,
            binaries,
            store_packages,
            unique_paths,
            boot_json_raw,
        }
    }
}

fn extract_subsystem_versions(gen: &Generation, packages: &[PackageItem]) -> HashMap<&'static str, String> {
    let mut map: HashMap<&'static str, String> = HashMap::new();
    if let Some(k) = &gen.kernel_version {
        map.insert("Linux Kernel", k.clone());
    }
    let targets: &[(&str, &str)] = &[
        ("systemd-", "systemd"),
        ("mesa-", "Mesa"),
        ("pipewire-", "PipeWire"),
        ("nvidia-x11-", "NVIDIA"),
        ("gnome-shell-", "GNOME Shell"),
        ("plasma-workspace-", "KDE Plasma"),
        ("openssl-", "OpenSSL"),
        ("glibc-", "glibc"),
    ];
    for pkg in packages {
        for (prefix, label) in targets {
            if !map.contains_key(label) && pkg.name.starts_with(prefix) {
                let ver = pkg.name.trim_start_matches(prefix);
                let clean = ver.split('-').next().unwrap_or(ver).to_string();
                if !clean.is_empty() {
                    map.insert(label, clean);
                }
            }
        }
    }
    map
}

pub fn diff_generations(from_gen: &Generation, to_gen: &Generation) -> GenerationDiff {
    let from_d = get_generation_detail(from_gen, None);
    let to_d = get_generation_detail(to_gen, None);

    let from_subs = extract_subsystem_versions(from_gen, &from_d.store_packages);
    let to_subs = extract_subsystem_versions(to_gen, &to_d.store_packages);
    let mut subsystem_changes = Vec::new();
    for key in [
        "Linux Kernel",
        "systemd",
        "Mesa",
        "PipeWire",
        "NVIDIA",
        "GNOME Shell",
        "KDE Plasma",
        "OpenSSL",
        "glibc",
    ] {
        let a = from_subs.get(key).cloned();
        let b = to_subs.get(key).cloned();
        if a != b && (a.is_some() || b.is_some()) {
            subsystem_changes.push(SubsystemChange {
                name: key.to_string(),
                from_version: a,
                to_version: b,
            });
        }
    }

    let from_bins: BTreeSet<String> = from_d.binaries.into_iter().collect();
    let to_bins: BTreeSet<String> = to_d.binaries.into_iter().collect();

    let added_binaries: Vec<String> = to_bins.difference(&from_bins).cloned().collect();
    let removed_binaries: Vec<String> = from_bins.difference(&to_bins).cloned().collect();

    let from_pkgs: BTreeSet<String> = from_d.store_packages.into_iter().map(|p| p.name).collect();
    let to_pkgs: BTreeSet<String> = to_d.store_packages.into_iter().map(|p| p.name).collect();

    let added_packages: Vec<String> = to_pkgs.difference(&from_pkgs).cloned().collect();
    let removed_packages: Vec<String> = from_pkgs.difference(&to_pkgs).cloned().collect();

    let from_kp: BTreeSet<String> = from_d.kernel_params.into_iter().collect();
    let to_kp: BTreeSet<String> = to_d.kernel_params.into_iter().collect();

    let added_kernel_params: Vec<String> = to_kp.difference(&from_kp).cloned().collect();
    let removed_kernel_params: Vec<String> = from_kp.difference(&to_kp).cloned().collect();

    let closure_delta_bytes = match (from_gen.closure_bytes, to_gen.closure_bytes) {
        (Some(a), Some(b)) => Some(b as i64 - a as i64),
        _ => None,
    };

    GenerationDiff {
        profile: from_gen.profile,
        from_number: from_gen.number,
        to_number: to_gen.number,
        from_version: from_gen.nixos_version.clone(),
        to_version: to_gen.nixos_version.clone(),
        from_kernel: from_gen.kernel_version.clone(),
        to_kernel: to_gen.kernel_version.clone(),
        from_closure_bytes: from_gen.closure_bytes,
        to_closure_bytes: to_gen.closure_bytes,
        closure_delta_bytes,
        subsystem_changes,
        added_binaries,
        removed_binaries,
        added_packages,
        removed_packages,
        added_kernel_params,
        removed_kernel_params,
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub fn why_depends(gen_store: &str, pkg_store: &str) -> WhyDependsResult {
    let out = Command::new("nix")
        .args([
            "--extra-experimental-features",
            "nix-command",
            "why-depends",
            gen_store,
            pkg_store,
        ])
        .output();

    let lines = match out {
        Ok(o) if o.status.success() => {
            let clean = strip_ansi(&String::from_utf8_lossy(&o.stdout));
            clean
                .lines()
                .map(|l| l.to_string())
                .filter(|l| !l.trim().is_empty())
                .collect()
        }
        Ok(o) => {
            let err = strip_ansi(&String::from_utf8_lossy(&o.stderr));
            vec![if err.trim().is_empty() {
                "No direct dependency chain found.".to_string()
            } else {
                err.trim().to_string()
            }]
        }
        Err(e) => vec![format!("Failed to run nix why-depends: {}", e)],
    };

    WhyDependsResult {
        gen_store_path: gen_store.to_string(),
        pkg_store_path: pkg_store.to_string(),
        lines,
    }
}

fn parse_failed_units(scope: &str, args: &[&str]) -> Vec<FailedUnit> {
    let mut out = Vec::new();
    let Ok(res) = Command::new("systemctl").args(args).output() else {
        return out;
    };
    let stdout = String::from_utf8_lossy(&res.stdout);
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() >= 4 {
            out.push(FailedUnit {
                unit: cols[0].to_string(),
                scope: scope.to_string(),
                active: cols[2].to_string(),
                sub: cols[3].to_string(),
                description: if cols.len() > 4 {
                    cols[4..].join(" ")
                } else {
                    String::new()
                },
            });
        }
    }
    out
}

pub fn get_system_health() -> SystemHealth {
    let mut failed_units = parse_failed_units(
        "system",
        &["--failed", "--plain", "--no-legend", "--no-pager"],
    );
    failed_units.extend(parse_failed_units(
        "user",
        &["--user", "--failed", "--plain", "--no-legend", "--no-pager"],
    ));

    let boot_errors = Command::new("journalctl")
        .args(["-b", "-p", "err", "-n", "35", "--no-pager", "--output=short-iso"])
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

    let boot_time = Command::new("systemd-analyze")
        .arg("time")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .map(|s| s.trim().to_string())
        });

    SystemHealth {
        failed_units,
        boot_errors,
        boot_time,
    }
}

pub fn restart_unit(unit: &str, scope: &str) -> GcResult {
    // Basic safety validation on unit name
    if unit.is_empty()
        || !unit
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | ':'))
    {
        return GcResult {
            ok: false,
            output: "Invalid systemd unit name.".to_string(),
        };
    }

    let out = if scope == "user" {
        Command::new("systemctl")
            .args(["--user", "restart", unit])
            .output()
    } else {
        let script = format!("{}systemctl restart {}", PKEXEC_ENV_PREFIX, unit);
        Command::new(pkexec_bin())
            .args(["/bin/sh", "-c", &script])
            .output()
    };

    match out {
        Ok(o) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            )
            .trim()
            .to_string();
            GcResult {
                ok: o.status.success(),
                output: if combined.is_empty() {
                    if o.status.success() {
                        format!("Restarted {} ({})", unit, scope)
                    } else {
                        "Restart cancelled or failed.".to_string()
                    }
                } else {
                    combined
                },
            }
        }
        Err(e) => GcResult {
            ok: false,
            output: format!("Failed to restart unit: {}", e),
        },
    }
}

pub fn inspect_flakes(custom_path: Option<&str>) -> FlakeReport {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = custom_path {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            let pb = PathBuf::from(trimmed);
            if pb.file_name().and_then(|n| n.to_str()) == Some("flake.lock") {
                candidates.push(pb);
            } else {
                candidates.push(pb.join("flake.lock"));
            }
        }
    }
    candidates.push(PathBuf::from("/etc/nixos/flake.lock"));
    if !home.is_empty() {
        let proj = PathBuf::from(&home).join("Projects");
        if let Ok(rd) = fs::read_dir(&proj) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.to_lowercase().contains("nixos") {
                    candidates.push(e.path().join("flake.lock"));
                }
            }
        }
    }

    let searched_paths: Vec<String> = candidates
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();

    let found_lock = candidates.into_iter().find(|p| p.is_file());
    let mut inputs = Vec::new();

    if let Some(ref lock_p) = found_lock {
        if let Ok(raw) = fs::read_to_string(lock_p) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                let now_ts = Utc::now().timestamp();
                if let Some(nodes) = v.get("nodes").and_then(|x| x.as_object()) {
                    for (name, node) in nodes {
                        if name == "root" {
                            continue;
                        }
                        let locked = node.get("locked");
                        let source = if let Some(l) = locked {
                            let ltype = l.get("type").and_then(|x| x.as_str()).unwrap_or("");
                            if let (Some(owner), Some(repo)) = (
                                l.get("owner").and_then(|x| x.as_str()),
                                l.get("repo").and_then(|x| x.as_str()),
                            ) {
                                format!("{}:{}/{}", ltype, owner, repo)
                            } else if let Some(url) = l.get("url").and_then(|x| x.as_str()) {
                                url.to_string()
                            } else {
                                ltype.to_string()
                            }
                        } else {
                            "unknown".to_string()
                        };

                        let rev = locked
                            .and_then(|l| l.get("rev"))
                            .and_then(|x| x.as_str())
                            .map(|r| r.chars().take(10).collect::<String>());

                        let ts = locked
                            .and_then(|l| l.get("lastModified"))
                            .and_then(|x| x.as_i64());

                        let last_modified = ts.and_then(|t| {
                            DateTime::<Utc>::from_timestamp(t, 0)
                                .map(|d| d.with_timezone(&Local).format("%Y-%m-%d").to_string())
                        });
                        let age_days = ts.map(|t| ((now_ts - t).max(0)) / 86_400);

                        inputs.push(FlakeInputInfo {
                            name: name.clone(),
                            source,
                            rev,
                            last_modified,
                            age_days,
                        });
                    }
                    inputs.sort_by(|a, b| a.name.cmp(&b.name));
                }
            }
        }
    }

    let mut nixos_modules = Vec::new();
    if let Ok(rd) = fs::read_dir("/etc/nixos") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.ends_with(".nix") {
                nixos_modules.push(format!("/etc/nixos/{}", n));
            }
        }
    }
    nixos_modules.sort();

    let mut channels = Vec::new();
    if let Ok(o) = Command::new("nix-channel").arg("--list").output() {
        if o.status.success() {
            for l in String::from_utf8_lossy(&o.stdout).lines() {
                let t = l.trim();
                if !t.is_empty() {
                    channels.push(format!("user: {}", t));
                }
            }
        }
    }
    if let Ok(raw) = fs::read_to_string("/nix/var/nix/profiles/per-user/root/channels/manifest.nix") {
        let _ = raw; // channels dir exists
    }
    if let Ok(rd) = fs::read_dir("/nix/var/nix/profiles/per-user/root/channels") {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n != "manifest.nix" {
                channels.push(format!("system channel: {}", n));
            }
        }
    }

    FlakeReport {
        searched_paths,
        lock_path: found_lock.map(|p| p.to_string_lossy().to_string()),
        inputs,
        nixos_modules,
        channels,
    }
}

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return meta.len();
    }
    if meta.is_file() {
        return meta.len();
    }
    let mut sum = 0u64;
    if let Ok(rd) = fs::read_dir(path) {
        for entry in rd.flatten() {
            sum += dir_size_bytes(&entry.path());
        }
    }
    sum
}

pub fn inspect_nix_cache() -> NixCacheReport {
    let base = std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home).join(".cache")
        });
    let cache_dir = base.join("nix");
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;

    if let Ok(rd) = fs::read_dir(&cache_dir) {
        for e in rd.flatten() {
            let p = e.path();
            let sz = dir_size_bytes(&p);
            total_bytes += sz;
            entries.push(CacheEntry {
                name: e.file_name().to_string_lossy().to_string(),
                path: p.to_string_lossy().to_string(),
                size_bytes: sz,
            });
        }
    }
    entries.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
    NixCacheReport {
        cache_dir: cache_dir.to_string_lossy().to_string(),
        total_bytes,
        entries,
    }
}

pub fn clear_nix_cache() -> Result<u64, String> {
    let report = inspect_nix_cache();
    let dir = PathBuf::from(&report.cache_dir);
    if !dir.exists() {
        return Ok(0);
    }
    let freed = report.total_bytes;
    let rd = fs::read_dir(&dir).map_err(|e| format!("Failed to read cache dir: {}", e))?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let _ = fs::remove_dir_all(&p);
        } else {
            let _ = fs::remove_file(&p);
        }
    }
    Ok(freed)
}

pub fn maybe_notify_low_space() {
    let store = get_store_stats();
    let boot = get_boot_stats();
    let mut alerts = Vec::new();
    if let Some(b) = boot {
        if b.used_percent >= 80.0 {
            alerts.push(format!("/boot is {:.0}% full", b.used_percent));
        }
    }
    if store.used_percent >= 90.0 {
        alerts.push(format!("/nix/store is {:.0}% full", store.used_percent));
    }
    if !alerts.is_empty() {
        let msg = format!(
            "{}. Open NixCtrl to review and clean old generations.",
            alerts.join(" and ")
        );
        let _ = Command::new("notify-send")
            .args(["-a", "NixCtrl", "NixCtrl Storage Alert", &msg])
            .output();
    }
}

pub fn delete_generations(req: &DeleteRequest, existing: &[Generation]) -> DeleteResult {
    let mut deleted = Vec::new();
    let mut skipped_protected = Vec::new();
    let mut errors = Vec::new();
    let mut sys_nums = BTreeSet::new();
    let mut usr_nums = BTreeSet::new();
    let mut hm_nums = BTreeSet::new();

    let lookup: HashMap<(ProfileKind, u64), &Generation> = existing
        .iter()
        .map(|g| ((g.profile, g.number), g))
        .collect();

    for item in &req.items {
        let Some(g) = lookup.get(&(item.profile, item.number)) else {
            errors.push(format!(
                "Generation {} #{} not found",
                item.profile.as_str(),
                item.number
            ));
            continue;
        };
        if g.protected {
            skipped_protected.push(item.clone());
            continue;
        }
        match item.profile {
            ProfileKind::System => {
                sys_nums.insert(item.number);
            }
            ProfileKind::User => {
                usr_nums.insert(item.number);
            }
            ProfileKind::HomeManager => {
                hm_nums.insert(item.number);
            }
        }
    }

    let mut boot_updated = false;
    let mut gc_output = None;

    // Delete user & home-manager profile generations without root
    for (kind, nums, path) in [
        (ProfileKind::User, usr_nums, user_profile_path()),
        (ProfileKind::HomeManager, hm_nums, home_manager_profile_path()),
    ] {
        if nums.is_empty() {
            continue;
        }
        let mut cmd = Command::new("nix-env");
        cmd.arg("-p").arg(&path).arg("--delete-generations");
        for n in &nums {
            cmd.arg(n.to_string());
        }
        match cmd.output() {
            Ok(out) if out.status.success() => {
                for n in &nums {
                    deleted.push(DeleteItem {
                        profile: kind,
                        number: *n,
                    });
                }
            }
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                errors.push(format!("{} profile delete failed: {}", kind.as_str(), err));
            }
            Err(e) => errors.push(format!("Failed to run nix-env: {}", e)),
        }
    }

    // Delete system generations with pkexec (single prompt for delete + optional boot update + optional GC)
    if !sys_nums.is_empty() {
        let nums_str: Vec<String> = sys_nums.iter().map(|n| n.to_string()).collect();
        let mut script = format!(
            "{}nix-env -p {} --delete-generations {}",
            PKEXEC_ENV_PREFIX,
            SYSTEM_PROFILE_PATH,
            nums_str.join(" ")
        );
        if req.update_boot {
            script.push_str(" && /nix/var/nix/profiles/system/bin/switch-to-configuration boot");
        }
        if req.run_gc {
            script.push_str(" && nix-collect-garbage");
        }

        match Command::new(pkexec_bin()).args(["/bin/sh", "-c", &script]).output() {
            Ok(out) if out.status.success() => {
                for n in &sys_nums {
                    deleted.push(DeleteItem {
                        profile: ProfileKind::System,
                        number: *n,
                    });
                }
                if req.update_boot {
                    boot_updated = true;
                }
                if req.run_gc {
                    let combined = format!(
                        "{}\n{}",
                        String::from_utf8_lossy(&out.stdout),
                        String::from_utf8_lossy(&out.stderr)
                    );
                    gc_output = Some(combined.trim().to_string());
                }
            }
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                errors.push(if err.is_empty() {
                    "System generation deletion cancelled or failed".to_string()
                } else {
                    format!("System delete failed: {}", err)
                });
            }
            Err(e) => errors.push(format!("Failed to launch pkexec: {}", e)),
        }
    } else if req.run_gc && !deleted.is_empty() && errors.is_empty() {
        // User-only delete + GC
        let res = run_gc(&GcRequest {
            delete_older_than_days: None,
            human_confirmed: true,
        });
        gc_output = Some(res.output);
        if !res.ok {
            errors.push("Garbage collection failed".to_string());
        }
    }

    DeleteResult {
        deleted,
        skipped_protected,
        errors,
        gc_output,
        boot_updated,
    }
}

pub fn run_gc(req: &GcRequest) -> GcResult {
    let cmd_str = if let Some(days) = req.delete_older_than_days {
        format!(
            "{}nix-collect-garbage --delete-older-than {}d",
            PKEXEC_ENV_PREFIX, days
        )
    } else {
        format!("{}nix-collect-garbage", PKEXEC_ENV_PREFIX)
    };

    match Command::new(pkexec_bin()).args(["/bin/sh", "-c", &cmd_str]).output() {
        Ok(out) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .trim()
            .to_string();
            GcResult {
                ok: out.status.success(),
                output: if combined.is_empty() {
                    if out.status.success() {
                        "Garbage collection completed.".to_string()
                    } else {
                        "Garbage collection cancelled or failed.".to_string()
                    }
                } else {
                    combined
                },
            }
        }
        Err(e) => GcResult {
            ok: false,
            output: format!("Failed to launch pkexec: {}", e),
        },
    }
}

pub fn switch_generation(req: &SwitchRequest) -> SwitchResult {
    let mode = if req.mode == "switch" { "switch" } else { "boot" };
    let link = format!("{}-{}-link", SYSTEM_PROFILE_PATH, req.number);
    if !Path::new(&link).exists() {
        return SwitchResult {
            ok: false,
            output: format!("Generation link {} does not exist.", link),
        };
    }

    let script = format!(
        "{}nix-env -p {} --switch-generation {} && {}/bin/switch-to-configuration {}",
        PKEXEC_ENV_PREFIX, SYSTEM_PROFILE_PATH, req.number, SYSTEM_PROFILE_PATH, mode
    );

    match Command::new(pkexec_bin()).args(["/bin/sh", "-c", &script]).output() {
        Ok(out) => {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
            .trim()
            .to_string();
            SwitchResult {
                ok: out.status.success(),
                output: if combined.is_empty() {
                    if out.status.success() {
                        format!("Switched system generation to #{} ({})", req.number, mode)
                    } else {
                        "Switch cancelled or failed.".to_string()
                    }
                } else {
                    combined
                },
            }
        }
        Err(e) => SwitchResult {
            ok: false,
            output: format!("Failed to launch pkexec: {}", e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_gen_number() {
        assert_eq!(parse_gen_number("system-17-link", "system-"), Some(17));
        assert_eq!(parse_gen_number("profile-3-link", "profile-"), Some(3));
        assert_eq!(parse_gen_number("system", "system-"), None);
        assert_eq!(parse_gen_number("system-abc-link", "system-"), None);
    }

    #[test]
    fn test_extract_kernel_version() {
        assert_eq!(
            extract_kernel_version("/nix/store/ipabfanvi3crlh1zf18ss5fzh6lk1glg-linux-6.18.57/bzImage"),
            Some("6.18.57".to_string())
        );
        assert_eq!(extract_kernel_version("/nix/store/something-else/bzImage"), None);
    }

    #[test]
    fn test_strip_store_name() {
        assert_eq!(
            strip_store_name("/nix/store/42sb41c4r141bqz5rq5l5nhlf6nqr8d0-dupescout-0.1.0"),
            "dupescout-0.1.0"
        );
        assert_eq!(strip_store_name("plain-name"), "plain-name");
    }

    #[test]
    fn test_delete_skips_protected_and_unknown() {
        let protected_gen = Generation {
            id: "system:17".into(),
            profile: ProfileKind::System,
            profile_path: SYSTEM_PROFILE_PATH.into(),
            number: 17,
            link_path: "/nix/var/nix/profiles/system-17-link".into(),
            store_path: "/nix/store/dummy".into(),
            created_at: "2026-12-09 21:25".into(),
            created_ts: 0,
            age_days: 0,
            is_current: true,
            is_booted: true,
            is_latest: true,
            pinned: false,
            note: None,
            protected: true,
            nixos_version: None,
            label: None,
            kernel_version: None,
            system_arch: None,
            closure_bytes: None,
            unique_bytes: 0,
            shared_bytes: 0,
            delta_from_prev_bytes: None,
            bin_count: 0,
            specialisations: vec![],
        };
        let req = DeleteRequest {
            items: vec![
                DeleteItem { profile: ProfileKind::System, number: 17 },
                DeleteItem { profile: ProfileKind::System, number: 999 },
            ],
            run_gc: false,
            update_boot: false,
            human_confirmed: true,
        };
        let res = delete_generations(&req, &[protected_gen]);
        assert!(res.deleted.is_empty());
        assert_eq!(res.skipped_protected.len(), 1);
        assert_eq!(res.skipped_protected[0].number, 17);
        assert_eq!(res.errors.len(), 1);
    }
}
