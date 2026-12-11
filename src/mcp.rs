use crate::models::ProfileKind;
use crate::nix::{diff_generations, get_generation_detail};
use crate::state::AppState;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

pub fn tools_list_json() -> Value {
    json!({
        "tools": [
            {
                "name": "list_profiles",
                "description": "List detected NixOS system and user Nix profiles with current and booted generation numbers.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            },
            {
                "name": "get_store_stats",
                "description": "Get /nix/store filesystem capacity, used bytes, and available space.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            },
            {
                "name": "list_generations",
                "description": "List NixOS system and/or user profile generations with version, kernel, closure size, and age.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "profile": {
                            "type": "string",
                            "enum": ["all", "system", "user"],
                            "description": "Filter by profile kind (default: all)."
                        }
                    }
                }
            },
            {
                "name": "get_generation_detail",
                "description": "Get deep details for a specific generation: kernel, initrd, kernel parameters, specialisations, binaries, and store packages.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "profile": {
                            "type": "string",
                            "enum": ["system", "user"],
                            "description": "Profile kind."
                        },
                        "number": {
                            "type": "integer",
                            "description": "Generation number."
                        }
                    },
                    "required": ["profile", "number"]
                }
            },
            {
                "name": "diff_generations",
                "description": "Compare two generations in the same profile to see version, kernel, closure size, and package/binary differences.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "profile": {
                            "type": "string",
                            "enum": ["system", "user"]
                        },
                        "from": {
                            "type": "integer",
                            "description": "Base generation number."
                        },
                        "to": {
                            "type": "integer",
                            "description": "Target generation number."
                        }
                    },
                    "required": ["profile", "from", "to"]
                }
            }
        ]
    })
}

pub async fn handle_jsonrpc(req: Value, state: &AppState) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    if id.is_none() && method.starts_with("notifications/") {
        return None;
    }

    let id_val = id.unwrap_or(Value::Null);

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "nixctrl",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        })),
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": tools_list_json()
        })),
        "tools/call" => {
            let tool_name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

            match call_tool(tool_name, args, state).await {
                Ok(data) => {
                    let text = serde_json::to_string_pretty(&data).unwrap_or_else(|_| "{}".into());
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id_val,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }
                    }))
                }
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {
                        "content": [{ "type": "text", "text": err }],
                        "isError": true
                    }
                })),
            }
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {}", method)
            }
        })),
    }
}

fn parse_profile(s: &str) -> Result<ProfileKind, String> {
    match s {
        "system" => Ok(ProfileKind::System),
        "user" => Ok(ProfileKind::User),
        "home-manager" => Ok(ProfileKind::HomeManager),
        _ => Err(format!(
            "Unknown profile '{}'; expected 'system', 'user', or 'home-manager'",
            s
        )),
    }
}

async fn call_tool(name: &str, args: Value, state: &AppState) -> Result<Value, String> {
    match name {
        "list_profiles" => {
            state.refresh().await;
            let guard = state.inner.read().await;
            Ok(json!({ "profiles": guard.profiles }))
        }
        "get_store_stats" => {
            state.refresh().await;
            let guard = state.inner.read().await;
            Ok(json!({
                "store_stats": guard.store_stats,
                "storage_summary": guard.storage_summary
            }))
        }
        "list_generations" => {
            state.refresh().await;
            let filter = args.get("profile").and_then(|v| v.as_str()).unwrap_or("all");
            let guard = state.inner.read().await;
            let list: Vec<_> = guard
                .generations
                .iter()
                .filter(|g| match filter {
                    "system" => g.profile == ProfileKind::System,
                    "user" => g.profile == ProfileKind::User,
                    _ => true,
                })
                .cloned()
                .collect();
            Ok(json!({ "count": list.len(), "generations": list }))
        }
        "get_generation_detail" => {
            let p = args
                .get("profile")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'profile'")?;
            let kind = parse_profile(p)?;
            let num = args
                .get("number")
                .and_then(|v| v.as_u64())
                .ok_or("Missing 'number'")?;

            let guard = state.inner.read().await;
            let gen = guard
                .generations
                .iter()
                .find(|g| g.profile == kind && g.number == num)
                .cloned()
                .ok_or_else(|| format!("Generation {} #{} not found", p, num))?;
            let graph = guard.storage_graph.clone();
            drop(guard);

            let detail = tokio::task::spawn_blocking(move || get_generation_detail(&gen, Some(&graph)))
                .await
                .map_err(|e| e.to_string())?;
            Ok(serde_json::to_value(detail).map_err(|e| e.to_string())?)
        }
        "diff_generations" => {
            let p = args
                .get("profile")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'profile'")?;
            let kind = parse_profile(p)?;
            let from_num = args.get("from").and_then(|v| v.as_u64()).ok_or("Missing 'from'")?;
            let to_num = args.get("to").and_then(|v| v.as_u64()).ok_or("Missing 'to'")?;

            let guard = state.inner.read().await;
            let from_gen = guard
                .generations
                .iter()
                .find(|g| g.profile == kind && g.number == from_num)
                .cloned()
                .ok_or_else(|| format!("Generation {} #{} not found", p, from_num))?;
            let to_gen = guard
                .generations
                .iter()
                .find(|g| g.profile == kind && g.number == to_num)
                .cloned()
                .ok_or_else(|| format!("Generation {} #{} not found", p, to_num))?;
            drop(guard);

            let diff = tokio::task::spawn_blocking(move || diff_generations(&from_gen, &to_gen))
                .await
                .map_err(|e| e.to_string())?;
            Ok(serde_json::to_value(diff).map_err(|e| e.to_string())?)
        }
        _ => Err(format!("Unknown tool: {}", name)),
    }
}

pub async fn run_stdio_server(state: AppState) -> anyhow::Result<()> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut reader = BufReader::new(stdin);
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {}", e) }
                });
                let out = format!("{}\n", serde_json::to_string(&err_resp)?);
                stdout.write_all(out.as_bytes()).await?;
                stdout.flush().await?;
                continue;
            }
        };

        if let Some(resp) = handle_jsonrpc(req, &state).await {
            let out = format!("{}\n", serde_json::to_string(&resp)?);
            stdout.write_all(out.as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}
