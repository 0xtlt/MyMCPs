//! The `mymcp` CLI binary: authenticate with a MyMCPs gateway and invoke MCP
//! tools from the command line (for both humans and AI agents).

use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use mymcp::auth::{
    OAuthLoginOptions, TokenLoginOptions, login_oauth, login_token, logout, switch_profile,
};
use mymcp::client::{ConnectionTarget, GatewayClient, ToolTarget};
use mymcp::config::{
    CredentialsStore, ProfileAuth, config_dir, default_profile_name, normalize_server_url,
};
use mymcp::http::ReqwestHttp;
use mymcp::output::{
    build_tool_arguments, format_call_result_text, format_mcps_text, format_tool_inspect_text,
    format_tools_text,
};
use mymcp::update::{
    UpgradeOptions, check_for_update_notice, should_check_for_updates, upgrade_binary,
};
use serde_json::{Value, json};

const DEFAULT_TIMEOUT_SECS: u64 = 120;

#[derive(Parser)]
#[command(
    name = "mymcp",
    version,
    about = "Command-line client for MyMCPs gateways",
    long_about = "Authenticate with a MyMCPs gateway and list, search, inspect, and invoke MCP tools from the terminal.\n\nQuick start:\n  mymcp auth login https://mcp.example.com\n  mymcp mcps\n  mymcp tools\n  mymcp call <mcp> <tool> --arg key=value"
)]
struct Cli {
    /// Emit machine-readable JSON output (recommended for AI agents and scripts)
    #[arg(long, global = true)]
    json: bool,

    /// Saved profile name to use instead of the active profile
    #[arg(short, long, global = true, env = "MYMCP_PROFILE")]
    profile: Option<String>,

    /// Override the MyMCPs gateway URL (e.g. https://mcp.example.com)
    #[arg(long, global = true, env = "MYMCP_URL")]
    url: Option<String>,

    /// Override the Bearer access token instead of reading saved credentials
    #[arg(long, global = true, env = "MYMCP_TOKEN", hide_env_values = true)]
    token: Option<String>,

    /// Request timeout in seconds
    #[arg(long, global = true, default_value_t = DEFAULT_TIMEOUT_SECS)]
    timeout: u64,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage authentication profiles (login, status, switch, logout)
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// List available MCP servers on the gateway
    #[command(alias = "list")]
    Mcps,
    /// List available tools (optionally filtered to one MCP or searched by query)
    Tools {
        /// Optional MCP slug to filter tools
        mcp: Option<String>,
        /// Search query (uses the gateway's lazy tool_search when combined with an MCP slug)
        #[arg(short, long)]
        query: Option<String>,
        /// Maximum number of results when searching (1-20)
        #[arg(short, long, default_value_t = 10)]
        limit: u32,
    },
    /// Search tools of one MCP server without listing every server
    Search {
        /// MCP slug from `mymcp mcps`
        mcp: String,
        /// Search query describing the tool to find
        query: String,
        /// Maximum number of matching tools to return (1-20)
        #[arg(short, long, default_value_t = 10)]
        limit: u32,
    },
    /// Show the description and JSON input schema of a tool
    Inspect {
        /// MCP slug (when passing two arguments) or full tool name (`<mcp>__<tool>` or gateway tool)
        target: String,
        /// Tool name inside the MCP (optional when `target` is `<mcp>__<tool>`)
        tool: Option<String>,
    },
    /// Invoke a tool on the MyMCPs gateway
    Call(CallArgs),
    /// Check connectivity and authentication against the MyMCPs gateway
    Ping,
    /// Check for updates and upgrade `mymcp` to the latest GitHub Release
    Upgrade {
        /// Specific release tag to install (e.g. v0.6.0); defaults to latest stable
        #[arg(long = "version")]
        target_version: Option<String>,
        /// Only check if a newer version is available without modifying the binary
        #[arg(long)]
        check: bool,
        /// Reinstall even if already on the target version
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum AuthCommand {
    /// Authenticate with a MyMCPs server via OAuth (browser) or a manual access token
    Login {
        /// MyMCPs server URL (e.g. https://mcp.example.com)
        server_url: Option<String>,
        /// Save credentials under a specific profile name
        #[arg(long = "name")]
        name: Option<String>,
        /// Read a manual access token from stdin (avoids exposing it in process arguments)
        #[arg(long)]
        token_stdin: bool,
        /// Request permission to manage MCPs on the gateway (mcps:manage scope)
        #[arg(long)]
        manage: bool,
        /// Print the authorization URL instead of opening a browser automatically
        #[arg(long)]
        no_browser: bool,
        /// Local port for the OAuth loopback callback server (0 = OS-assigned)
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// Show the active authentication profile and configured servers
    Status,
    /// List all saved authentication profiles
    List,
    /// Switch the active default profile
    #[command(alias = "use")]
    Switch {
        /// Profile name to activate
        profile: String,
    },
    /// Revoke (best-effort) and remove saved credentials
    Logout {
        /// Profile name to remove (defaults to the active profile)
        profile: Option<String>,
        /// Remove all saved profiles
        #[arg(long)]
        all: bool,
    },
}

#[derive(Args)]
struct CallArgs {
    /// MCP slug (when passing `<mcp> <tool>`) or full tool name (`<mcp>__<tool>` or gateway tool)
    target: String,
    /// Tool name inside the MCP (optional when `target` is `<mcp>__<tool>`)
    tool: Option<String>,
    /// JSON object of tool arguments (optional; can also use --input, --stdin, or --arg)
    json_args: Option<String>,
    /// JSON object of tool arguments, or `-` to read JSON from stdin
    #[arg(short, long)]
    input: Option<String>,
    /// Read JSON object of tool arguments from stdin
    #[arg(long)]
    stdin: bool,
    /// Set a single argument (`key=value`; parses JSON literals, falls back to string)
    #[arg(short = 'a', long = "arg", value_name = "KEY=VALUE")]
    args: Vec<String>,
    /// Set a single string argument literally (`key=value`, never parsed as JSON)
    #[arg(long = "raw-arg", value_name = "KEY=VALUE")]
    raw_args: Vec<String>,
}

type CommandResult = Result<ExitCode, Box<dyn std::error::Error + Send + Sync>>;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let json_mode = cli.json;

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            report_error(json_mode, &format!("cannot start async runtime: {error}"));
            return ExitCode::FAILURE;
        }
    };

    match runtime.block_on(run(cli)) {
        Ok(code) => code,
        Err(error) => {
            report_error(json_mode, &error.to_string());
            ExitCode::FAILURE
        }
    }
}

fn report_error(json_mode: bool, message: &str) {
    if json_mode {
        let payload = json!({ "error": message });
        println!("{payload}");
    } else {
        eprintln!("error: {message}");
    }
}

async fn run(cli: Cli) -> CommandResult {
    let store = CredentialsStore::default_location()?;
    let timeout = Duration::from_secs(cli.timeout.max(1));
    let http = ReqwestHttp::new(timeout)?;
    let is_upgrade_cmd = matches!(cli.command, Command::Upgrade { .. });

    // Run a non-blocking startup update check in the background for interactive
    // terminals only (never in CI, non-TTY, `--json`, `upgrade`, or when
    // `MYMCP_NO_UPDATE_CHECK` is set).
    let update_handle = if should_check_for_updates(cli.json, is_upgrade_cmd) {
        config_dir().ok().map(|dir| {
            tokio::spawn(
                async move { check_for_update_notice(&dir, env!("CARGO_PKG_VERSION")).await },
            )
        })
    } else {
        None
    };

    let result = dispatch(cli, store, http, timeout).await;

    if let Some(handle) = update_handle
        && let Ok(Ok(Some(latest_tag))) =
            tokio::time::timeout(Duration::from_millis(300), handle).await
    {
        eprintln!(
            "\nUpdate available: v{} -> {latest_tag}\nRun `mymcp upgrade` to update.",
            env!("CARGO_PKG_VERSION")
        );
    }

    result
}

async fn dispatch(
    cli: Cli,
    store: CredentialsStore,
    http: ReqwestHttp,
    timeout: Duration,
) -> CommandResult {
    match cli.command {
        Command::Auth { command } => {
            run_auth(
                command,
                &store,
                &http,
                cli.json,
                cli.profile.as_deref(),
                cli.url.as_deref(),
                cli.token.as_deref(),
            )
            .await
        }
        Command::Mcps => {
            let client = build_gateway_client(
                store,
                http,
                cli.profile.as_deref(),
                cli.url.as_deref(),
                cli.token.as_deref(),
                timeout,
            )?;
            let catalog = client.list_mcps().await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&catalog)?);
            } else {
                println!("{}", format_mcps_text(&catalog));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Tools { mcp, query, limit } => {
            let client = build_gateway_client(
                store,
                http,
                cli.profile.as_deref(),
                cli.url.as_deref(),
                cli.token.as_deref(),
                timeout,
            )?;
            if let (Some(mcp_slug), Some(query_str)) = (mcp.as_deref(), query.as_deref()) {
                return run_search(&client, mcp_slug, query_str, limit, cli.json).await;
            }
            let mut tools = client.list_tools(mcp.as_deref()).await?;
            if let Some(query_str) = query.as_deref() {
                let needle = query_str.to_ascii_lowercase();
                tools.retain(|tool| {
                    tool.name().to_ascii_lowercase().contains(&needle)
                        || tool
                            .description()
                            .is_some_and(|desc| desc.to_ascii_lowercase().contains(&needle))
                });
            }
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "tools": tools }))?
                );
            } else {
                println!("{}", format_tools_text(&tools));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Search { mcp, query, limit } => {
            let client = build_gateway_client(
                store,
                http,
                cli.profile.as_deref(),
                cli.url.as_deref(),
                cli.token.as_deref(),
                timeout,
            )?;
            run_search(&client, &mcp, &query, limit, cli.json).await
        }
        Command::Inspect { target, tool } => {
            let client = build_gateway_client(
                store,
                http,
                cli.profile.as_deref(),
                cli.url.as_deref(),
                cli.token.as_deref(),
                timeout,
            )?;
            let parsed = ToolTarget::parse(&target, tool.as_deref());
            let (mcp_filter, full_name) = match &parsed {
                ToolTarget::Namespaced { mcp, tool } => {
                    (Some(mcp.as_str()), format!("{mcp}__{tool}"))
                }
                ToolTarget::Direct { name } => (None, name.clone()),
            };
            let tools = client.list_tools(mcp_filter).await?;
            let Some(found) = tools.into_iter().find(|item| item.name() == full_name) else {
                return Err(format!("tool `{full_name}` not found").into());
            };
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&found)?);
            } else {
                println!("{}", format_tool_inspect_text(&found));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Call(call_args) => {
            let client = build_gateway_client(
                store,
                http,
                cli.profile.as_deref(),
                cli.url.as_deref(),
                cli.token.as_deref(),
                timeout,
            )?;
            run_call(&client, call_args, cli.json).await
        }
        Command::Ping => {
            let client = build_gateway_client(
                store,
                http,
                cli.profile.as_deref(),
                cli.url.as_deref(),
                cli.token.as_deref(),
                timeout,
            )?;
            client.ping().await?;
            if cli.json {
                println!("{}", json!({ "ok": true }));
            } else {
                println!("ok");
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Upgrade {
            target_version,
            check,
            force,
        } => {
            let cfg_dir = config_dir()?;
            let current_exe = std::env::current_exe()?;
            let options = UpgradeOptions {
                target_version,
                check_only: check,
                force,
                ..Default::default()
            };
            let outcome = upgrade_binary(
                &http,
                &cfg_dir,
                &current_exe,
                env!("CARGO_PKG_VERSION"),
                options,
            )
            .await?;

            if cli.json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else if outcome.updated {
                println!(
                    "Upgraded mymcp: {} -> {} ({})",
                    outcome.current_version,
                    outcome.latest_version,
                    outcome.binary_path.display()
                );
            } else if outcome.update_available {
                println!(
                    "Update available: {} -> {}. Run `mymcp upgrade` to install.",
                    outcome.current_version, outcome.latest_version
                );
            } else {
                println!("mymcp is already up to date ({}).", outcome.current_version);
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn build_gateway_client(
    store: CredentialsStore,
    http: ReqwestHttp,
    profile: Option<&str>,
    url: Option<&str>,
    token: Option<&str>,
    timeout: Duration,
) -> Result<GatewayClient, Box<dyn std::error::Error + Send + Sync>> {
    let target = ConnectionTarget::resolve(&store, profile, url, token)?;
    Ok(GatewayClient::new(store, http, target, timeout))
}

async fn run_search(
    client: &GatewayClient,
    mcp: &str,
    query: &str,
    limit: u32,
    json_mode: bool,
) -> CommandResult {
    let result = client.search_tools(mcp, query, limit.clamp(1, 20)).await?;
    let is_error = result.get("isError").and_then(Value::as_bool) == Some(true);
    if json_mode {
        if let Some(structured) = result.get("structuredContent") {
            println!("{}", serde_json::to_string_pretty(structured)?);
        } else {
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        return Ok(if is_error {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        });
    }

    if is_error {
        let (text, _) = format_call_result_text(&result);
        eprintln!("{text}");
        return Ok(ExitCode::FAILURE);
    }

    if let Some(tools) = result
        .get("structuredContent")
        .and_then(|value| value.get("tools"))
        .and_then(Value::as_array)
    {
        if tools.is_empty() {
            println!("No matching tools found.");
        } else {
            for tool in tools {
                let name = tool.get("name").and_then(Value::as_str).unwrap_or("-");
                let desc = tool
                    .get("description")
                    .and_then(Value::as_str)
                    .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|text| !text.is_empty());
                match desc {
                    Some(desc) => println!("{mcp}__{name}\t{desc}"),
                    None => println!("{mcp}__{name}"),
                }
            }
        }
        return Ok(ExitCode::SUCCESS);
    }

    let (text, _) = format_call_result_text(&result);
    println!("{text}");
    Ok(ExitCode::SUCCESS)
}

async fn run_call(client: &GatewayClient, call_args: CallArgs, json_mode: bool) -> CommandResult {
    let (target, positional_json) =
        match (call_args.tool.as_deref(), call_args.json_args.as_deref()) {
            // `mymcp call strava__get_activities '{"limit":5}'`
            (Some(second), None) if second.trim_start().starts_with('{') => (
                ToolTarget::parse(&call_args.target, None),
                Some(second.to_owned()),
            ),
            (second, third) => (
                ToolTarget::parse(&call_args.target, second),
                third.map(str::to_owned),
            ),
        };

    let raw_json = if call_args.stdin || call_args.input.as_deref() == Some("-") {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        Some(buf)
    } else if call_args.input.is_some() {
        call_args.input
    } else {
        positional_json
    };

    let arguments = build_tool_arguments(raw_json.as_deref(), &call_args.args, &call_args.raw_args)
        .map_err(|message| -> Box<dyn std::error::Error + Send + Sync> { message.into() })?;

    let result = client.call_tool(&target, arguments).await?;
    let is_error = result.get("isError").and_then(Value::as_bool) == Some(true);

    if json_mode {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        let (text, _) = format_call_result_text(&result);
        if is_error {
            eprintln!("{text}");
        } else {
            println!("{text}");
        }
    }

    Ok(if is_error {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

async fn run_auth(
    command: AuthCommand,
    store: &CredentialsStore,
    http: &ReqwestHttp,
    json_mode: bool,
    global_profile: Option<&str>,
    global_url: Option<&str>,
    global_token: Option<&str>,
) -> CommandResult {
    match command {
        AuthCommand::Login {
            server_url,
            name,
            token_stdin,
            manage,
            no_browser,
            port,
        } => {
            let resolved_url = match server_url.or_else(|| global_url.map(str::to_owned)) {
                Some(url) => url,
                None => prompt_line("MyMCPs server URL (e.g. https://mcp.example.com): ")?,
            };
            let normalized_url = normalize_server_url(&resolved_url)?;
            let resolved_profile = name
                .or_else(|| global_profile.map(str::to_owned))
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| default_profile_name(&normalized_url));

            let token_value = if token_stdin {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                Some(buf)
            } else {
                global_token.map(str::to_owned)
            };

            let auth_method = if token_value.is_some() {
                "token"
            } else {
                "oauth"
            };

            let outcome = if let Some(token) = token_value {
                let outcome = login_token(
                    store,
                    TokenLoginOptions {
                        server_url: normalized_url.to_string(),
                        profile: Some(resolved_profile.clone()),
                        token,
                    },
                )?;
                // Verify connectivity so typos or bad tokens fail immediately.
                let client = GatewayClient::new(
                    store.clone(),
                    http.clone(),
                    ConnectionTarget::Profile {
                        name: resolved_profile.clone(),
                    },
                    Duration::from_secs(30),
                );
                if let Err(error) = client.ping().await {
                    let _ = logout(store, http, Some(&resolved_profile), false).await;
                    return Err(format!("token verification failed: {error}").into());
                }
                outcome
            } else {
                login_oauth(
                    store,
                    http,
                    OAuthLoginOptions {
                        server_url: normalized_url.to_string(),
                        profile: Some(resolved_profile.clone()),
                        manage_mcps: manage,
                        open_browser: !no_browser,
                        port,
                    },
                    |authorize_url| {
                        eprintln!("Open this URL in your browser to sign in to MyMCPs:\n");
                        eprintln!("  {authorize_url}\n");
                        eprintln!("Waiting for authorization...");
                    },
                )
                .await?
            };

            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "profile": resolved_profile,
                        "server_url": normalized_url.as_str(),
                        "auth": auth_method,
                        "expires_at": outcome.expires_at,
                        "scope": outcome.scope,
                    }))?
                );
            } else {
                println!(
                    "Logged in to {normalized_url} (profile: {resolved_profile}, auth: {auth_method})"
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        AuthCommand::Status => {
            let file = store.load()?;
            let selected = global_profile
                .map(str::to_owned)
                .or(file.active_profile.clone());

            if json_mode {
                let profiles: Vec<Value> = file
                    .profiles
                    .iter()
                    .map(|(name, profile)| {
                        let (expires_at, has_refresh, scope) = match &profile.auth {
                            ProfileAuth::OAuth {
                                expires_at,
                                refresh_token,
                                scope,
                                ..
                            } => (*expires_at, refresh_token.is_some(), scope.clone()),
                            ProfileAuth::Token { .. } => (None, false, None),
                        };
                        json!({
                            "name": name,
                            "active": file.active_profile.as_deref() == Some(name.as_str()),
                            "server_url": profile.server_url,
                            "auth": profile.auth.kind_label(),
                            "expires_at": expires_at,
                            "refreshable": has_refresh,
                            "scope": scope,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "config_path": store.path(),
                        "active_profile": file.active_profile,
                        "profiles": profiles,
                    }))?
                );
                return Ok(ExitCode::SUCCESS);
            }

            let Some(active_name) = selected else {
                println!("Not logged in. Run `mymcp auth login <url>` to authenticate.");
                return Ok(ExitCode::SUCCESS);
            };
            let Some(profile) = file.profiles.get(&active_name) else {
                return Err(format!("profile `{active_name}` does not exist").into());
            };
            println!("Active profile: {active_name}");
            println!("Server:         {}", profile.server_url);
            println!("Auth:           {}", profile.auth.kind_label());
            if let ProfileAuth::OAuth {
                expires_at,
                refresh_token,
                scope,
                ..
            } = &profile.auth
            {
                if let Some(exp) = expires_at {
                    println!("Expires at:     {}", exp.to_rfc3339());
                }
                println!(
                    "Refreshable:    {}",
                    if refresh_token.is_some() { "yes" } else { "no" }
                );
                if let Some(scope) = scope {
                    println!("Scope:          {scope}");
                }
            }
            println!("Credentials:    {}", store.path().display());
            Ok(ExitCode::SUCCESS)
        }
        AuthCommand::List => {
            let file = store.load()?;
            if json_mode {
                let profiles: Vec<Value> = file
                    .profiles
                    .iter()
                    .map(|(name, profile)| {
                        json!({
                            "name": name,
                            "active": file.active_profile.as_deref() == Some(name.as_str()),
                            "server_url": profile.server_url,
                            "auth": profile.auth.kind_label(),
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "profiles": profiles }))?
                );
                return Ok(ExitCode::SUCCESS);
            }
            if file.profiles.is_empty() {
                println!("No profiles saved. Run `mymcp auth login <url>` to add one.");
                return Ok(ExitCode::SUCCESS);
            }
            for (name, profile) in &file.profiles {
                let marker = if file.active_profile.as_deref() == Some(name.as_str()) {
                    "*"
                } else {
                    " "
                };
                println!(
                    "{marker} {name}\t{}\t({})",
                    profile.server_url,
                    profile.auth.kind_label()
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        AuthCommand::Switch { profile } => {
            let switched = switch_profile(store, &profile)?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "active_profile": profile,
                        "server_url": switched.server_url,
                    }))?
                );
            } else {
                println!(
                    "Switched active profile to `{profile}` ({})",
                    switched.server_url
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        AuthCommand::Logout { profile, all } => {
            let target = profile.as_deref().or(global_profile);
            let removed = logout(store, http, target, all).await?;
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({ "removed": removed }))?
                );
            } else if removed.is_empty() {
                println!("No profiles to remove.");
            } else {
                println!("Logged out: {}", removed.join(", "));
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn prompt_line(prompt: &str) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    if !io::stdin().is_terminal() {
        return Err("missing server URL (pass it as an argument or set MYMCP_URL)".into());
    }
    let mut stderr = io::stderr();
    write!(stderr, "{prompt}")?;
    stderr.flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let trimmed = input.trim().to_owned();
    if trimmed.is_empty() {
        return Err("server URL cannot be empty".into());
    }
    Ok(trimmed)
}
