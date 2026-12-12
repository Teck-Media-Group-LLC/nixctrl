mod api;
mod gui;
mod mcp;
mod metadata;
mod models;
mod nix;
mod policy;
mod state;

use clap::{Parser, Subcommand};
use models::ProfileKind;
use std::net::SocketAddr;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "nixctrl",
    version,
    about = "Minimalist NixOS & Nix generation and storage control center with Time Vault, diffs, automation, native desktop window, and an MCP server."
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch the native desktop application window (default)
    Gui {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 7879)]
        port: u16,
    },
    /// Start the headless HTTP + MCP server (/mcp) without opening a window
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 7879)]
        port: u16,
    },
    /// Run the MCP server over stdio (for Claude Code, pi, Cursor, etc.)
    Mcp,
    /// List NixOS system and/or user profile generations
    List {
        #[arg(long, default_value = "all")]
        profile: String,
        #[arg(long)]
        json: bool,
    },
    /// Inspect detailed metadata, kernel, specialisations, and packages for a generation
    Info {
        number: u64,
        #[arg(long, default_value = "system")]
        profile: String,
        #[arg(long)]
        json: bool,
    },
    /// Compare two generations in the same profile
    Diff {
        from: u64,
        to: u64,
        #[arg(long, default_value = "system")]
        profile: String,
        #[arg(long)]
        json: bool,
    },
    /// Preview or apply your saved retention policy (used by systemd timers & automation)
    Cleanup {
        #[arg(long, default_value = "all")]
        profile: String,
        /// Actually delete matching generations (omit for dry-run preview)
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        json: bool,
    },
    /// Stop and runtime-mask a conflicting NixOS cleanup timer (e.g. nix-gc.timer)
    DisableTimer {
        /// Systemd timer unit to stop & runtime-mask
        #[arg(default_value = "nix-gc.timer")]
        unit: String,
    },
}

fn parse_profile(s: &str) -> anyhow::Result<ProfileKind> {
    match s {
        "system" => Ok(ProfileKind::System),
        "user" => Ok(ProfileKind::User),
        "home-manager" => Ok(ProfileKind::HomeManager),
        _ => anyhow::bail!(
            "Unknown profile '{}'; expected 'system', 'user', or 'home-manager'",
            s
        ),
    }
}

fn fmt_bytes(b: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if b as f64 >= GB {
        format!("{:.2} GiB", b as f64 / GB)
    } else {
        format!("{:.1} MiB", b as f64 / MB)
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    if !matches!(cli.command, Some(Commands::Mcp)) {
        tracing_subscriber::fmt()
            .with_env_filter(
                EnvFilter::from_default_env().add_directive("nixctrl=info".parse()?),
            )
            .init();
    }

    match cli.command {
        None => {
            gui::run_desktop_app("127.0.0.1".to_string(), 7879)?;
        }
        Some(Commands::Gui { host, port }) => {
            gui::run_desktop_app(host, port)?;
        }
        Some(Commands::Mcp) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            rt.block_on(async move {
                let app_state = state::AppState::load_now();
                mcp::run_stdio_server(app_state).await
            })?;
        }
        Some(Commands::Serve { host, port }) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()?;
            rt.block_on(run_server(host, port))?;
        }
        Some(Commands::List { profile, json }) => {
            let (profiles, gens, stats, boot_stats, summary, _) = nix::scan_all_profiles();
            let filtered: Vec<_> = gens
                .into_iter()
                .filter(|g| match profile.as_str() {
                    "system" => g.profile == ProfileKind::System,
                    "user" => g.profile == ProfileKind::User,
                    _ => true,
                })
                .collect();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "profiles": profiles,
                        "store_stats": stats,
                        "boot_stats": boot_stats,
                        "storage_summary": summary,
                        "generations": filtered
                    }))?
                );
            } else {
                println!(
                    "/nix/store: {} used / {} total ({} free)",
                    fmt_bytes(stats.used_bytes),
                    fmt_bytes(stats.total_bytes),
                    fmt_bytes(stats.available_bytes)
                );
                if let Some(b) = boot_stats {
                    println!(
                        "/boot:      {} used / {} total ({:.0}% used)",
                        fmt_bytes(b.used_bytes),
                        fmt_bytes(b.total_bytes),
                        b.used_percent
                    );
                }
                println!(
                    "Generations (deduplicated): {} total | {} protected base | {} reclaimable\n",
                    fmt_bytes(summary.total_generations_bytes),
                    fmt_bytes(summary.protected_base_bytes),
                    fmt_bytes(summary.reclaimable_total_bytes)
                );
                for g in filtered {
                    let mut flags = Vec::new();
                    if g.is_current {
                        flags.push("current");
                    }
                    if g.is_booted {
                        flags.push("booted");
                    }
                    if g.is_latest {
                        flags.push("latest");
                    }
                    let flag_str = if flags.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", flags.join(", "))
                    };
                    println!(
                        "{:<6} #{:<4}  {}  closure={:<9} unique={:<9} ver={}  kernel={}{}",
                        g.profile.as_str(),
                        g.number,
                        g.created_at,
                        g.closure_bytes.map(fmt_bytes).unwrap_or_else(|| "-".into()),
                        fmt_bytes(g.unique_bytes),
                        g.nixos_version.as_deref().unwrap_or("-"),
                        g.kernel_version.as_deref().unwrap_or("-"),
                        flag_str
                    );
                }
            }
        }
        Some(Commands::Info {
            number,
            profile,
            json,
        }) => {
            let kind = parse_profile(&profile)?;
            let (_, gens, _, _, _, graph) = nix::scan_all_profiles();
            let gen = gens
                .into_iter()
                .find(|g| g.profile == kind && g.number == number)
                .ok_or_else(|| anyhow::anyhow!("Generation {} #{} not found", profile, number))?;
            let detail = nix::get_generation_detail(&gen, Some(&graph));
            if json {
                println!("{}", serde_json::to_string_pretty(&detail)?);
            } else {
                println!("Generation {} #{}", profile, detail.generation.number);
                println!("  Created:       {}", detail.generation.created_at);
                println!("  Store path:    {}", detail.generation.store_path);
                if let Some(v) = &detail.generation.nixos_version {
                    println!("  NixOS version: {}", v);
                }
                if let Some(k) = &detail.generation.kernel_version {
                    println!("  Kernel:        {}", k);
                }
                if let Some(b) = detail.generation.closure_bytes {
                    println!("  Closure size:  {}", fmt_bytes(b));
                }
                println!("  Binaries:      {}", detail.binaries.len());
                println!("  Packages:      {}", detail.store_packages.len());
                if !detail.specialisations_detail.is_empty() {
                    println!(
                        "  Specialisations: {}",
                        detail
                            .specialisations_detail
                            .iter()
                            .map(|s| s.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
            }
        }
        Some(Commands::Diff {
            from,
            to,
            profile,
            json,
        }) => {
            let kind = parse_profile(&profile)?;
            let (_, gens) = nix::scan_profile(kind);
            let from_g = gens
                .iter()
                .find(|g| g.number == from)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Generation {} #{} not found", profile, from))?;
            let to_g = gens
                .iter()
                .find(|g| g.number == to)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("Generation {} #{} not found", profile, to))?;
            let diff = nix::diff_generations(&from_g, &to_g);
            if json {
                println!("{}", serde_json::to_string_pretty(&diff)?);
            } else {
                println!("Diff {} #{} -> #{}", profile, from, to);
                println!(
                    "  Version: {:?} -> {:?}",
                    diff.from_version, diff.to_version
                );
                println!("  Kernel:  {:?} -> {:?}", diff.from_kernel, diff.to_kernel);
                println!(
                    "  +{} / -{} packages, +{} / -{} binaries",
                    diff.added_packages.len(),
                    diff.removed_packages.len(),
                    diff.added_binaries.len(),
                    diff.removed_binaries.len()
                );
            }
        }
        Some(Commands::Cleanup {
            profile,
            apply,
            json,
        }) => {
            let filter = match profile.as_str() {
                "system" => Some(ProfileKind::System),
                "user" => Some(ProfileKind::User),
                _ => None,
            };
            let pol = policy::load_policy();
            let (_, gens, _, _, _, graph) = nix::scan_all_profiles();
            if apply {
                let res = policy::run_policy_cleanup(&pol, &gens, &graph, filter);
                nix::maybe_notify_low_space();
                if json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    println!("Deleted {} generation(s).", res.deleted.len());
                    if !res.errors.is_empty() {
                        eprintln!("Errors: {}", res.errors.join("; "));
                    }
                    if let Some(out) = res.gc_output {
                        println!("{}", out);
                    }
                }
            } else {
                let preview = policy::evaluate_policy(&pol, &gens, &graph, filter);
                if json {
                    println!("{}", serde_json::to_string_pretty(&preview)?);
                } else {
                    println!(
                        "Dry-run policy preview: {} matching generation(s), ~{} reclaimable",
                        preview.matches.len(),
                        fmt_bytes(preview.reclaimable_bytes)
                    );
                    for m in preview.matches {
                        println!(
                            "  - {:<6} #{:<4} ({}) [{}]",
                            m.profile.as_str(),
                            m.number,
                            m.created_at,
                            m.reason
                        );
                    }
                    println!("\nPass --apply to execute.");
                }
            }
        }
        Some(Commands::DisableTimer { unit }) => {
            match policy::disable_system_timer(&unit) {
                Ok(msg) => println!("{}", msg),
                Err(e) => anyhow::bail!("{}", e),
            }
        }
    }

    Ok(())
}

async fn run_server(host: String, port: u16) -> anyhow::Result<()> {
    let app_state = state::AppState::load_now();
    let router = api::build_router(app_state);
    let addr: SocketAddr = format!("{}:{}", host, port).parse()?;
    println!("NixCtrl running at http://{}", addr);
    println!("  MCP HTTP:   http://{}/mcp", addr);
    println!("  MCP Stdio:  nixctrl mcp");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router).await?;
    Ok(())
}
