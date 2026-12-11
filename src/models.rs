use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum ProfileKind {
    System,
    User,
    HomeManager,
}

impl ProfileKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProfileKind::System => "system",
            ProfileKind::User => "user",
            ProfileKind::HomeManager => "home-manager",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub kind: ProfileKind,
    pub name: String,
    pub path: String,
    pub exists: bool,
    pub requires_root: bool,
    pub generation_count: usize,
    pub current_generation: Option<u64>,
    pub booted_generation: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreStats {
    pub store_path: String,
    pub filesystem: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
    pub used_percent: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StorageSummary {
    /// Exact deduplicated size of all store paths referenced by all generations
    pub total_generations_bytes: u64,
    /// Store paths referenced by protected (current/booted) generations
    pub protected_base_bytes: u64,
    /// Exact bytes reclaimable if all non-protected generations are deleted + GC'd
    pub reclaimable_total_bytes: u64,
    /// Total unique store paths across all generations
    pub total_unique_paths: usize,
    /// Paths only referenced by non-protected generations
    pub reclaimable_paths: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Generation {
    pub id: String,
    pub profile: ProfileKind,
    pub profile_path: String,
    pub number: u64,
    pub link_path: String,
    pub store_path: String,
    pub created_at: String,
    pub created_ts: i64,
    pub age_days: i64,
    pub is_current: bool,
    pub is_booted: bool,
    pub is_latest: bool,
    pub pinned: bool,
    pub note: Option<String>,
    pub protected: bool,
    pub nixos_version: Option<String>,
    pub label: Option<String>,
    pub kernel_version: Option<String>,
    pub system_arch: Option<String>,
    pub closure_bytes: Option<u64>,
    /// Bytes referenced ONLY by this generation (freed if deleting just this one)
    pub unique_bytes: u64,
    /// Bytes shared with at least one other generation
    pub shared_bytes: u64,
    /// Closure size delta compared to the previous generation in the same profile
    pub delta_from_prev_bytes: Option<i64>,
    pub bin_count: usize,
    pub specialisations: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageItem {
    pub name: String,
    pub store_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecialisationDetail {
    pub name: String,
    pub label: Option<String>,
    pub kernel: Option<String>,
    pub toplevel: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationDetail {
    pub generation: Generation,
    pub kernel_path: Option<String>,
    pub initrd_path: Option<String>,
    pub kernel_params: Vec<String>,
    pub specialisations_detail: Vec<SpecialisationDetail>,
    pub binaries: Vec<String>,
    pub store_packages: Vec<PackageItem>,
    pub unique_paths: Vec<PackageItem>,
    pub boot_json_raw: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubsystemChange {
    pub name: String,
    pub from_version: Option<String>,
    pub to_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationDiff {
    pub profile: ProfileKind,
    pub from_number: u64,
    pub to_number: u64,
    pub from_version: Option<String>,
    pub to_version: Option<String>,
    pub from_kernel: Option<String>,
    pub to_kernel: Option<String>,
    pub from_closure_bytes: Option<u64>,
    pub to_closure_bytes: Option<u64>,
    pub closure_delta_bytes: Option<i64>,
    pub subsystem_changes: Vec<SubsystemChange>,
    pub added_binaries: Vec<String>,
    pub removed_binaries: Vec<String>,
    pub added_packages: Vec<String>,
    pub removed_packages: Vec<String>,
    pub added_kernel_params: Vec<String>,
    pub removed_kernel_params: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EstimateReclaimRequest {
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EstimateReclaimResponse {
    pub reclaimable_bytes: u64,
    pub reclaimable_paths: usize,
    pub top_freed_paths: Vec<PackageItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteItem {
    pub profile: ProfileKind,
    pub number: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteRequest {
    pub items: Vec<DeleteItem>,
    pub run_gc: bool,
    pub update_boot: bool,
    pub human_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteResult {
    pub deleted: Vec<DeleteItem>,
    pub skipped_protected: Vec<DeleteItem>,
    pub errors: Vec<String>,
    pub gc_output: Option<String>,
    pub boot_updated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcRequest {
    pub delete_older_than_days: Option<u32>,
    pub human_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcResult {
    pub ok: bool,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwitchRequest {
    pub number: u64,
    pub mode: String, // "boot" | "switch"
    pub human_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwitchResult {
    pub ok: bool,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateMetaRequest {
    pub id: String,
    pub pinned: Option<bool>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GcRootInfo {
    pub link_path: String,
    pub store_path: String,
    pub store_name: String,
    pub category: String, // "result" | "direnv" | "gcroot" | "profile" | "other"
    pub closure_bytes: Option<u64>,
    pub removable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoveGcRootRequest {
    pub link_path: String,
    pub human_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptimiseRequest {
    pub human_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailedUnit {
    pub unit: String,
    pub scope: String, // "system" | "user"
    pub active: String,
    pub sub: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemHealth {
    pub failed_units: Vec<FailedUnit>,
    pub boot_errors: Vec<String>,
    pub boot_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartUnitRequest {
    pub unit: String,
    pub scope: String,
    pub human_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhyDependsResult {
    pub gen_store_path: String,
    pub pkg_store_path: String,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlakeInputInfo {
    pub name: String,
    pub source: String,
    pub rev: Option<String>,
    pub last_modified: Option<String>,
    pub age_days: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlakeReport {
    pub searched_paths: Vec<String>,
    pub lock_path: Option<String>,
    pub inputs: Vec<FlakeInputInfo>,
    pub nixos_modules: Vec<String>,
    pub channels: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheEntry {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NixCacheReport {
    pub cache_dir: String,
    pub total_bytes: u64,
    pub entries: Vec<CacheEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimerHistoryReport {
    pub timers_summary: Vec<String>,
    pub system_gc_logs: Vec<String>,
    pub user_timer_logs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BloatItem {
    pub name: String,
    pub store_path: String,
    pub size_bytes: u64,
    pub ref_count: usize,
    pub in_protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootEntry {
    pub filename: String,
    pub title: String,
    pub version: Option<String>,
    pub linux: Option<String>,
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootMenuReport {
    pub ok: bool,
    pub loader_timeout: Option<String>,
    pub default_entry: Option<String>,
    pub entries: Vec<BootEntry>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootOneshotRequest {
    pub entry: String,
    pub human_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubstituterStatus {
    pub url: String,
    pub ok: bool,
    pub status_code: Option<u16>,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NixConfigHealth {
    pub substituters: Vec<SubstituterStatus>,
    pub trusted_users: Vec<String>,
    pub current_user: String,
    pub current_user_trusted: bool,
    pub max_jobs: String,
    pub cores: String,
    pub auto_optimise_store: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyStoreRequest {
    pub deep_repair: bool,
    pub human_confirmed: bool,
}
