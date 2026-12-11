use crate::mcp::handle_jsonrpc;
use crate::metadata::{load_metadata, save_metadata};
use crate::models::{
    BootOneshotRequest, DeleteRequest, EstimateReclaimRequest, GcRequest, OptimiseRequest,
    ProfileKind, RemoveGcRootRequest, RestartUnitRequest, SwitchRequest, UpdateMetaRequest,
    VerifyStoreRequest,
};
use crate::nix::{
    clear_nix_cache, delete_generations, diff_generations, get_generation_detail,
    get_system_health, inspect_boot_menu, inspect_flakes, inspect_nix_cache,
    inspect_nix_config_health, list_gc_roots, remove_gc_root, restart_unit, run_dry_activate,
    run_gc, run_optimise, set_boot_oneshot, switch_generation, verify_nix_store, why_depends,
};
use crate::policy::{
    detect_system_automations, disable_system_timer, evaluate_policy, get_timer_history,
    import_from_detected, load_policy, run_policy_cleanup, save_policy, sync_user_timer,
    AutomationPolicy,
};
use std::collections::HashSet;
use crate::state::AppState;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::Value;
use tower_http::cors::CorsLayer;

const INDEX_HTML: &str = include_str!("../web/index.html");

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(serve_ui))
        .route("/mcp", post(mcp_http_handler))
        .route("/api", get(api_discovery))
        .route("/api/overview", get(get_overview))
        .route("/api/refresh", post(refresh_all))
        .route("/api/generations", get(list_generations))
        .route("/api/generations/meta", post(api_update_meta))
        .route("/api/generations/{profile}/{number}", get(generation_detail))
        .route("/api/diff", get(generation_diff))
        .route("/api/estimate-reclaim", post(api_estimate_reclaim))
        .route("/api/policy", get(api_get_policy).post(api_save_policy))
        .route("/api/policy/import", post(api_import_policy))
        .route("/api/policy/disable-timer", post(api_disable_timer))
        .route("/api/policy/logs", get(api_policy_logs))
        .route("/api/policy/run", post(api_run_policy))
        .route("/api/cache", get(api_get_cache))
        .route("/api/cache/clear", post(api_clear_cache))
        .route("/api/gcroots", get(api_list_gcroots))
        .route("/api/gcroots/remove", post(api_remove_gcroot))
        .route("/api/optimise", post(api_optimise))
        .route("/api/bloat", get(api_bloat))
        .route("/api/dry-activate", post(api_dry_activate))
        .route("/api/boot-menu", post(api_boot_menu))
        .route("/api/boot-oneshot", post(api_boot_oneshot))
        .route("/api/nix-config", get(api_nix_config))
        .route("/api/verify-store", post(api_verify_store))
        .route("/api/why-depends", get(api_why_depends))
        .route("/api/system-theme", get(api_system_theme))
        .route("/api/health", get(api_health))
        .route("/api/health/restart", post(api_restart_unit))
        .route("/api/flakes", get(api_flakes))
        .route("/api/delete", post(api_delete))
        .route("/api/gc", post(api_gc))
        .route("/api/switch", post(api_switch))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

async fn serve_ui() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn mcp_http_handler(State(state): State<AppState>, Json(payload): Json<Value>) -> Response {
    match handle_jsonrpc(payload, &state).await {
        Some(reply) => Json(reply).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn api_discovery() -> Json<Value> {
    Json(serde_json::json!({
        "name": "NixCtrl",
        "version": env!("CARGO_PKG_VERSION"),
        "description": "Minimalist NixOS & Nix generation manager with deep inspection, diffs, safe deletion, and MCP server.",
        "mcp": {
            "http_endpoint": "POST /mcp",
            "stdio_command": "nixctrl mcp",
            "tools": [
                "list_profiles",
                "get_store_stats",
                "list_generations",
                "get_generation_detail",
                "diff_generations"
            ]
        }
    }))
}

async fn get_overview(State(state): State<AppState>) -> Json<Value> {
    let guard = state.inner.read().await;
    Json(serde_json::json!({
        "profiles": guard.profiles,
        "store_stats": guard.store_stats,
        "boot_stats": guard.boot_stats,
        "storage_summary": guard.storage_summary,
        "total_generations": guard.generations.len(),
        "last_refreshed": guard.last_refreshed,
    }))
}

async fn refresh_all(State(state): State<AppState>) -> Json<Value> {
    state.refresh().await;
    let guard = state.inner.read().await;
    Json(serde_json::json!({
        "profiles": guard.profiles,
        "store_stats": guard.store_stats,
        "boot_stats": guard.boot_stats,
        "storage_summary": guard.storage_summary,
        "generations": guard.generations,
        "last_refreshed": guard.last_refreshed,
    }))
}

#[derive(Debug, Deserialize)]
struct GenQuery {
    profile: Option<String>,
}

async fn list_generations(
    State(state): State<AppState>,
    Query(q): Query<GenQuery>,
) -> Json<Value> {
    let guard = state.inner.read().await;
    let filter = q.profile.as_deref().unwrap_or("all");
    let gens: Vec<_> = guard
        .generations
        .iter()
        .filter(|g| match filter {
            "system" => g.profile == ProfileKind::System,
            "user" => g.profile == ProfileKind::User,
            "home-manager" => g.profile == ProfileKind::HomeManager,
            _ => true,
        })
        .cloned()
        .collect();
    Json(serde_json::json!({
        "generations": gens,
        "profiles": guard.profiles,
        "store_stats": guard.store_stats,
        "boot_stats": guard.boot_stats,
        "storage_summary": guard.storage_summary,
        "last_refreshed": guard.last_refreshed,
    }))
}

fn parse_profile(s: &str) -> Option<ProfileKind> {
    match s {
        "system" => Some(ProfileKind::System),
        "user" => Some(ProfileKind::User),
        "home-manager" => Some(ProfileKind::HomeManager),
        _ => None,
    }
}

async fn generation_detail(
    State(state): State<AppState>,
    AxumPath((profile_str, number)): AxumPath<(String, u64)>,
) -> Response {
    let Some(kind) = parse_profile(&profile_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Invalid profile kind" })),
        )
            .into_response();
    };

    let guard = state.inner.read().await;
    let Some(gen) = guard
        .generations
        .iter()
        .find(|g| g.profile == kind && g.number == number)
        .cloned()
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Generation not found" })),
        )
            .into_response();
    };
    let graph = guard.storage_graph.clone();
    drop(guard);

    match tokio::task::spawn_blocking(move || get_generation_detail(&gen, Some(&graph))).await {
        Ok(detail) => Json(detail).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_estimate_reclaim(
    State(state): State<AppState>,
    Json(req): Json<EstimateReclaimRequest>,
) -> Json<crate::models::EstimateReclaimResponse> {
    let guard = state.inner.read().await;
    let set: HashSet<String> = req.ids.into_iter().collect();
    Json(guard.storage_graph.estimate_reclaim(&set))
}

async fn api_get_policy(State(state): State<AppState>) -> Json<Value> {
    let pol = load_policy();
    let guard = state.inner.read().await;
    let preview = evaluate_policy(&pol, &guard.generations, &guard.storage_graph, None);
    Json(serde_json::to_value(preview).unwrap_or_default())
}

async fn api_save_policy(
    State(state): State<AppState>,
    Json(pol): Json<AutomationPolicy>,
) -> Response {
    if let Err(e) = save_policy(&pol) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }
    let pol_clone = pol.clone();
    let timer_msg = tokio::task::spawn_blocking(move || sync_user_timer(&pol_clone))
        .await
        .unwrap_or_else(|e| e.to_string());

    let guard = state.inner.read().await;
    let preview = evaluate_policy(&pol, &guard.generations, &guard.storage_graph, None);
    Json(serde_json::json!({
        "preview": preview,
        "timer_message": timer_msg
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct RunPolicyRequest {
    policy: Option<AutomationPolicy>,
    human_confirmed: bool,
}

async fn api_import_policy(State(state): State<AppState>) -> Response {
    let detected = tokio::task::spawn_blocking(detect_system_automations)
        .await
        .unwrap_or_default();
    let cur = load_policy();
    let (imported, summary) = import_from_detected(&detected, &cur);
    if let Err(e) = save_policy(&imported) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }
    let guard = state.inner.read().await;
    let preview = evaluate_policy(&imported, &guard.generations, &guard.storage_graph, None);
    Json(serde_json::json!({
        "preview": preview,
        "summary": summary
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct DisableTimerRequest {
    unit: String,
    human_confirmed: bool,
}

async fn api_disable_timer(Json(req): Json<DisableTimerRequest>) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Stopping a system timer requires human_confirmed: true" })),
        )
            .into_response();
    }
    let unit = req.unit.clone();
    match tokio::task::spawn_blocking(move || disable_system_timer(&unit)).await {
        Ok(Ok(msg)) => Json(serde_json::json!({ "ok": true, "message": msg })).into_response(),
        Ok(Err(e)) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_run_policy(
    State(state): State<AppState>,
    Json(req): Json<RunPolicyRequest>,
) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Running cleanup policy requires explicit confirmation (human_confirmed: true)."
            })),
        )
            .into_response();
    }

    let pol = req.policy.unwrap_or_else(load_policy);
    let _ = save_policy(&pol);

    let (gens, graph) = {
        let guard = state.inner.read().await;
        (guard.generations.clone(), guard.storage_graph.clone())
    };

    let result = tokio::task::spawn_blocking(move || run_policy_cleanup(&pol, &gens, &graph, None))
        .await
        .map_err(|e| e.to_string());

    state.refresh().await;

    match result {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct DiffQuery {
    profile: String,
    from: u64,
    to: u64,
}

async fn generation_diff(
    State(state): State<AppState>,
    Query(q): Query<DiffQuery>,
) -> Response {
    let Some(kind) = parse_profile(&q.profile) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Invalid profile kind" })),
        )
            .into_response();
    };

    let guard = state.inner.read().await;
    let from_gen = guard
        .generations
        .iter()
        .find(|g| g.profile == kind && g.number == q.from)
        .cloned();
    let to_gen = guard
        .generations
        .iter()
        .find(|g| g.profile == kind && g.number == q.to)
        .cloned();
    drop(guard);

    let (Some(from_g), Some(to_g)) = (from_gen, to_gen) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "One or both generations not found" })),
        )
            .into_response();
    };

    match tokio::task::spawn_blocking(move || diff_generations(&from_g, &to_g)).await {
        Ok(diff) => Json(diff).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_update_meta(
    State(state): State<AppState>,
    Json(req): Json<UpdateMetaRequest>,
) -> Response {
    let mut meta = load_metadata();
    if let Some(pin) = req.pinned {
        if pin {
            meta.pinned.insert(req.id.clone());
        } else {
            meta.pinned.remove(&req.id);
        }
    }
    if let Some(note) = req.note {
        let trimmed = note.trim().to_string();
        if trimmed.is_empty() {
            meta.notes.remove(&req.id);
        } else {
            meta.notes.insert(req.id.clone(), trimmed);
        }
    }
    if let Err(e) = save_metadata(&meta) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response();
    }

    state.refresh().await;
    let guard = state.inner.read().await;
    Json(serde_json::json!({
        "generations": guard.generations,
        "storage_summary": guard.storage_summary,
    }))
    .into_response()
}

async fn api_list_gcroots() -> Json<Value> {
    let roots = tokio::task::spawn_blocking(list_gc_roots)
        .await
        .unwrap_or_default();
    Json(serde_json::json!({ "roots": roots }))
}

async fn api_remove_gcroot(Json(req): Json<RemoveGcRootRequest>) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Unlinking a GC root requires human_confirmed: true" })),
        )
            .into_response();
    }
    let path = req.link_path.clone();
    match tokio::task::spawn_blocking(move || remove_gc_root(&path)).await {
        Ok(Ok(())) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(Err(e)) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_optimise(
    State(state): State<AppState>,
    Json(req): Json<OptimiseRequest>,
) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Store optimisation requires human_confirmed: true" })),
        )
            .into_response();
    }
    let result = tokio::task::spawn_blocking(run_optimise)
        .await
        .map_err(|e| e.to_string());
    state.refresh().await;
    match result {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct WhyDependsQuery {
    gen_store: String,
    pkg_store: String,
}

async fn api_why_depends(Query(q): Query<WhyDependsQuery>) -> Response {
    if !q.gen_store.starts_with("/nix/store/") || !q.pkg_store.starts_with("/nix/store/") {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Both gen_store and pkg_store must be /nix/store/ paths." })),
        )
            .into_response();
    }
    match tokio::task::spawn_blocking(move || why_depends(&q.gen_store, &q.pkg_store)).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_system_theme() -> Json<Value> {
    let res = tokio::task::spawn_blocking(|| {
        let read_gs = |key: &str| -> String {
            std::process::Command::new("gsettings")
                .args(["get", "org.gnome.desktop.interface", key])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim()
                        .trim_matches('\'')
                        .to_string()
                })
                .unwrap_or_default()
        };
        let scheme = read_gs("color-scheme");
        let accent = read_gs("accent-color");
        let gtk_theme = read_gs("gtk-theme");
        let is_dark = scheme.contains("dark") || gtk_theme.to_lowercase().contains("dark");
        let mapped_accent = match accent.as_str() {
            "blue" => "nix",
            "teal" => "tiffany",
            "green" => "sage",
            "purple" => "periwinkle",
            "slate" => "ink",
            _ => "tiffany",
        };
        serde_json::json!({
            "theme": if is_dark { "dark" } else { "light" },
            "accent": mapped_accent,
            "raw_color_scheme": scheme,
            "raw_accent_color": accent,
            "raw_gtk_theme": gtk_theme
        })
    })
    .await
    .unwrap_or_else(|_| serde_json::json!({ "theme": "light", "accent": "tiffany" }));
    Json(res)
}

async fn api_health() -> Json<Value> {
    let h = tokio::task::spawn_blocking(get_system_health)
        .await
        .unwrap_or_else(|_| crate::models::SystemHealth {
            failed_units: vec![],
            boot_errors: vec![],
            boot_time: None,
        });
    Json(serde_json::to_value(h).unwrap_or_default())
}

async fn api_restart_unit(Json(req): Json<RestartUnitRequest>) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Restarting a unit requires human_confirmed: true" })),
        )
            .into_response();
    }
    match tokio::task::spawn_blocking(move || restart_unit(&req.unit, &req.scope)).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct FlakesQuery {
    path: Option<String>,
}

async fn api_policy_logs() -> Json<Value> {
    let report = tokio::task::spawn_blocking(get_timer_history)
        .await
        .unwrap_or_else(|_| crate::models::TimerHistoryReport {
            timers_summary: vec![],
            system_gc_logs: vec![],
            user_timer_logs: vec![],
        });
    Json(serde_json::to_value(report).unwrap_or_default())
}

async fn api_get_cache() -> Json<Value> {
    let report = tokio::task::spawn_blocking(inspect_nix_cache)
        .await
        .unwrap_or_else(|_| crate::models::NixCacheReport {
            cache_dir: String::new(),
            total_bytes: 0,
            entries: vec![],
        });
    Json(serde_json::to_value(report).unwrap_or_default())
}

async fn api_clear_cache(Json(req): Json<OptimiseRequest>) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Clearing Nix cache requires human_confirmed: true" })),
        )
            .into_response();
    }
    match tokio::task::spawn_blocking(clear_nix_cache).await {
        Ok(Ok(freed)) => Json(serde_json::json!({ "ok": true, "freed_bytes": freed })).into_response(),
        Ok(Err(e)) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_flakes(Query(q): Query<FlakesQuery>) -> Json<Value> {
    let report = tokio::task::spawn_blocking(move || inspect_flakes(q.path.as_deref()))
        .await
        .unwrap_or_else(|_| crate::models::FlakeReport {
            searched_paths: vec![],
            lock_path: None,
            inputs: vec![],
            nixos_modules: vec![],
            channels: vec![],
        });
    Json(serde_json::to_value(report).unwrap_or_default())
}

async fn api_bloat(State(state): State<AppState>) -> Json<Value> {
    let guard = state.inner.read().await;
    let items = guard.storage_graph.top_bloat_items(24);
    let total = guard.storage_summary.total_generations_bytes;
    Json(serde_json::json!({
        "total_generations_bytes": total,
        "items": items
    }))
}

async fn api_dry_activate(Json(req): Json<OptimiseRequest>) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Dry-activate requires human_confirmed: true" })),
        )
            .into_response();
    }
    match tokio::task::spawn_blocking(run_dry_activate).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_boot_menu(Json(req): Json<OptimiseRequest>) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Reading /boot/loader requires human_confirmed: true" })),
        )
            .into_response();
    }
    match tokio::task::spawn_blocking(inspect_boot_menu).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_boot_oneshot(Json(req): Json<BootOneshotRequest>) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Setting boot-oneshot requires human_confirmed: true" })),
        )
            .into_response();
    }
    match tokio::task::spawn_blocking(move || set_boot_oneshot(&req.entry)).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_nix_config() -> Json<Value> {
    let health = tokio::task::spawn_blocking(inspect_nix_config_health)
        .await
        .unwrap_or_else(|_| crate::models::NixConfigHealth {
            substituters: vec![],
            trusted_users: vec![],
            current_user: String::new(),
            current_user_trusted: false,
            max_jobs: "unknown".into(),
            cores: "unknown".into(),
            auto_optimise_store: false,
        });
    Json(serde_json::to_value(health).unwrap_or_default())
}

async fn api_verify_store(Json(req): Json<VerifyStoreRequest>) -> Response {
    if req.deep_repair && !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Deep store repair requires human_confirmed: true" })),
        )
            .into_response();
    }
    match tokio::task::spawn_blocking(move || verify_nix_store(req.deep_repair)).await {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_delete(
    State(state): State<AppState>,
    Json(req): Json<DeleteRequest>,
) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Deletion requires explicit human confirmation (human_confirmed: true)."
            })),
        )
            .into_response();
    }

    let existing = {
        let guard = state.inner.read().await;
        guard.generations.clone()
    };

    let result = tokio::task::spawn_blocking(move || delete_generations(&req, &existing))
        .await
        .map_err(|e| e.to_string());

    state.refresh().await;

    match result {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_gc(State(state): State<AppState>, Json(req): Json<GcRequest>) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Garbage collection requires explicit human confirmation (human_confirmed: true)."
            })),
        )
            .into_response();
    }

    let result = tokio::task::spawn_blocking(move || run_gc(&req))
        .await
        .map_err(|e| e.to_string());

    state.refresh().await;

    match result {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_switch(State(state): State<AppState>, Json(req): Json<SwitchRequest>) -> Response {
    if !req.human_confirmed {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Switching generations requires explicit human confirmation (human_confirmed: true)."
            })),
        )
            .into_response();
    }

    let result = tokio::task::spawn_blocking(move || switch_generation(&req))
        .await
        .map_err(|e| e.to_string());

    state.refresh().await;

    match result {
        Ok(res) => Json(res).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}
