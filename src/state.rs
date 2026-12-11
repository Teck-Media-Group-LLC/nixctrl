use crate::models::{Generation, ProfileInfo, StorageSummary, StoreStats};
use crate::nix::{scan_all_profiles, StorageGraph};
use std::sync::Arc;
use tokio::sync::RwLock;

#[derive(Debug, Clone)]
pub struct CachedData {
    pub profiles: Vec<ProfileInfo>,
    pub generations: Vec<Generation>,
    pub store_stats: StoreStats,
    pub boot_stats: Option<StoreStats>,
    pub storage_summary: StorageSummary,
    pub storage_graph: Arc<StorageGraph>,
    pub last_refreshed: String,
}

#[derive(Clone)]
pub struct AppState {
    pub inner: Arc<RwLock<CachedData>>,
}

impl AppState {
    pub fn load_now() -> Self {
        let (profiles, generations, store_stats, boot_stats, storage_summary, storage_graph) =
            scan_all_profiles();
        let last_refreshed = chrono::Local::now().format("%H:%M:%S").to_string();
        Self {
            inner: Arc::new(RwLock::new(CachedData {
                profiles,
                generations,
                store_stats,
                boot_stats,
                storage_summary,
                storage_graph: Arc::new(storage_graph),
                last_refreshed,
            })),
        }
    }

    pub async fn refresh(&self) {
        let res = tokio::task::spawn_blocking(scan_all_profiles).await;
        if let Ok((profiles, generations, store_stats, boot_stats, storage_summary, storage_graph)) =
            res
        {
            let mut guard = self.inner.write().await;
            guard.profiles = profiles;
            guard.generations = generations;
            guard.store_stats = store_stats;
            guard.boot_stats = boot_stats;
            guard.storage_summary = storage_summary;
            guard.storage_graph = Arc::new(storage_graph);
            guard.last_refreshed = chrono::Local::now().format("%H:%M:%S").to_string();
        }
    }
}
