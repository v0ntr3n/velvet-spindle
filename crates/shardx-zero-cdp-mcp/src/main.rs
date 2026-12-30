use anyhow::Result;
use shardx_zero_cdp_mcp::auth::AuthProvider;
use shardx_zero_cdp_mcp::client::LauncherClient;
use shardx_zero_cdp_mcp::{mcp, SERVER_NAME, VERSION};

fn print_help() {
    eprintln!(
        "{SERVER_NAME} {VERSION}\n\
         Standalone Rust Zero-CDP MCP server for ShardBrowser Launcher.\n\n\
         Usage:\n\
           {SERVER_NAME}                Run MCP JSON-RPC 2.0 server over stdio\n\
           {SERVER_NAME} --version      Print version and exit\n\
           {SERVER_NAME} --self-check   Verify settings discovery, /health, and JWT auth\n\
           {SERVER_NAME} --help         Show this message"
    );
}

async fn run_self_check() -> Result<()> {
    let auth = AuthProvider::from_env()?;
    let client = LauncherClient::new(auth.clone())?;
    let base = auth.api_base()?;
    let settings_path = auth
        .settings_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<none>".to_string());
    let has_env_token = std::env::var("SHARDX_TOKEN")
        .ok()
        .is_some_and(|t| !t.trim().is_empty());
    let auth_mode = if has_env_token {
        "env:SHARDX_TOKEN"
    } else {
        "auto-jwt:settings.json"
    };

    eprintln!("server: {SERVER_NAME} {VERSION}");
    eprintln!("api_base: {base}");
    eprintln!("settings_path: {settings_path}");
    eprintln!("auth_mode: {auth_mode}");

    let health = client.health().await?;
    eprintln!("health: {health}");

    let profiles = client.list_profiles().await?;
    let count = profiles
        .as_array()
        .map(|a| a.len())
        .or_else(|| {
            profiles
                .get("profiles")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
        })
        .unwrap_or(0);
    eprintln!("profiles: {count}");
    eprintln!("self-check: OK");
    Ok(())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(arg) = args.first() {
        match arg.as_str() {
            "--version" | "-V" => {
                println!("{SERVER_NAME} {VERSION}");
                return;
            }
            "--help" | "-h" => {
                print_help();
                return;
            }
            "--self-check" => {
                if let Err(err) = run_self_check().await {
                    eprintln!("self-check FAILED: {err:#}");
                    std::process::exit(1);
                }
                return;
            }
            other => {
                eprintln!("unknown argument: {other}");
                print_help();
                std::process::exit(2);
            }
        }
    }

    let auth = match AuthProvider::from_env() {
        Ok(a) => a,
        Err(err) => {
            eprintln!("startup error: {err:#}");
            std::process::exit(1);
        }
    };
    let client = match LauncherClient::new(auth) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("startup error: {err:#}");
            std::process::exit(1);
        }
    };

    if let Err(err) = mcp::run_stdio(client).await {
        eprintln!("fatal mcp error: {err:#}");
        std::process::exit(1);
    }
}
