use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::hmac;
use serde::{Deserialize, Serialize};
use url::Url;

pub const DEFAULT_API_PORT: u16 = 40325;
pub const DEFAULT_JWT_TTL_SECS: u64 = 120;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LauncherSettings {
    #[serde(default)]
    pub api_enabled: Option<bool>,
    #[serde(default)]
    pub api_port: Option<u16>,
    #[serde(default)]
    pub api_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct JwtClaims {
    sub: String,
    iat: u64,
    exp: u64,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Discovers the ShardBrowser Launcher `settings.json` path.
pub fn discover_settings_path() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("SHARDX_SETTINGS_PATH") {
        let p = PathBuf::from(raw);
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    dirs::config_dir().map(|d| d.join("shardx-launcher").join("settings.json"))
}

/// Loads `LauncherSettings` from `path` if it exists.
pub fn load_settings(path: &Path) -> Result<Option<LauncherSettings>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(path)
        .with_context(|| format!("failed to read launcher settings at {}", path.display()))?;
    let parsed: LauncherSettings = serde_json::from_str(&text)
        .with_context(|| format!("failed to parse launcher settings at {}", path.display()))?;
    Ok(Some(parsed))
}

/// Validates that `base` is an HTTP(S) loopback URL unless `allow_remote` is true.
pub fn validate_api_base(raw: &str, allow_remote: bool) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = Url::parse(trimmed).with_context(|| format!("invalid SHARDX_API URL: {raw}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => bail!("unsupported API URL scheme '{other}' (expected http or https)"),
    }
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("API URL is missing a host: {raw}"))?;
    if !allow_remote && !is_loopback_host(host) {
        bail!(
            "refusing non-loopback ShardBrowser API host '{host}' (set SHARDX_ALLOW_REMOTE=1 to override)"
        );
    }
    Ok(trimmed.to_string())
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    h == "127.0.0.1" || h == "localhost" || h == "::1"
}

/// Resolves the API base URL from an optional override, `settings.json`, or default port.
pub fn resolve_api_base(
    api_override: Option<&str>,
    settings: Option<&LauncherSettings>,
    allow_remote: bool,
) -> Result<String> {
    if let Some(raw) = api_override.map(str::trim).filter(|s| !s.is_empty()) {
        return validate_api_base(raw, allow_remote);
    }
    let port = settings
        .and_then(|s| s.api_port)
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_API_PORT);
    validate_api_base(&format!("http://127.0.0.1:{port}"), allow_remote)
}

/// Mints an HS256 JWT matching `src-tauri/src/api.rs` (`sub = "shardx-api"`).
pub fn mint_hs256_jwt(secret: &str, ttl_secs: u64) -> Result<String> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        bail!("api_secret is empty; enable API server in ShardBrowser Settings");
    }
    let now = unix_now();
    let header_json = serde_json::json!({ "alg": "HS256", "typ": "JWT" });
    let claims = JwtClaims {
        sub: "shardx-api".to_string(),
        iat: now,
        exp: now.saturating_add(ttl_secs),
    };
    let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header_json)?);
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
    let signing_input = format!("{header_b64}.{payload_b64}");
    let key = hmac::Key::new(hmac::HMAC_SHA256, trimmed.as_bytes());
    let sig = hmac::sign(&key, signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig.as_ref());
    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Verifies an HS256 JWT produced by `mint_hs256_jwt` (primarily for unit tests).
pub fn verify_hs256_jwt(secret: &str, token: &str) -> Result<serde_json::Value> {
    let mut parts = token.split('.');
    let header_b64 = parts.next().ok_or_else(|| anyhow!("missing JWT header"))?;
    let payload_b64 = parts.next().ok_or_else(|| anyhow!("missing JWT payload"))?;
    let sig_b64 = parts.next().ok_or_else(|| anyhow!("missing JWT signature"))?;
    if parts.next().is_some() {
        bail!("malformed JWT: extra segments");
    }
    let signing_input = format!("{header_b64}.{payload_b64}");
    let sig = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .context("invalid base64url JWT signature")?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.trim().as_bytes());
    hmac::verify(&key, signing_input.as_bytes(), &sig)
        .map_err(|_| anyhow!("JWT signature verification failed"))?;
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64)
        .context("invalid base64url JWT payload")?;
    let payload: serde_json::Value =
        serde_json::from_slice(&payload_bytes).context("invalid JWT JSON payload")?;
    Ok(payload)
}

#[derive(Debug, Clone)]
pub struct AuthProvider {
    api_override: Option<String>,
    token_override: Option<String>,
    settings_path: Option<PathBuf>,
    allow_remote: bool,
}

impl AuthProvider {
    pub fn from_env() -> Result<Self> {
        let api_override = std::env::var("SHARDX_API")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let token_override = std::env::var("SHARDX_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let allow_remote = std::env::var("SHARDX_ALLOW_REMOTE")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let settings_path = discover_settings_path();

        if let Some(raw) = api_override.as_deref() {
            validate_api_base(raw, allow_remote)?;
        }

        Ok(Self {
            api_override,
            token_override,
            settings_path,
            allow_remote,
        })
    }

    pub fn with_explicit(
        api_base: String,
        token: Option<String>,
        settings_path: Option<PathBuf>,
        allow_remote: bool,
    ) -> Result<Self> {
        let validated = validate_api_base(&api_base, allow_remote)?;
        Ok(Self {
            api_override: Some(validated),
            token_override: token.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            settings_path,
            allow_remote,
        })
    }

    pub fn settings_path(&self) -> Option<&Path> {
        self.settings_path.as_deref()
    }

    pub fn read_settings(&self) -> Result<Option<LauncherSettings>> {
        match self.settings_path.as_deref() {
            Some(path) => load_settings(path),
            None => Ok(None),
        }
    }

    pub fn api_base(&self) -> Result<String> {
        let settings = self.read_settings().ok().flatten();
        resolve_api_base(
            self.api_override.as_deref(),
            settings.as_ref(),
            self.allow_remote,
        )
    }

    /// Returns a Bearer token (never logged). Mints a fresh 120s JWT from `settings.json`
    /// whenever `SHARDX_TOKEN` is unset.
    pub fn bearer_token(&self) -> Result<String> {
        if let Some(tok) = self.token_override.as_deref() {
            return Ok(tok.to_string());
        }
        let path = self.settings_path.as_deref().ok_or_else(|| {
            anyhow!(
                "SHARDX_TOKEN is unset and could not locate shardx-launcher/settings.json"
            )
        })?;
        let settings = load_settings(path)?.ok_or_else(|| {
            anyhow!(
                "SHARDX_TOKEN is unset and launcher settings file does not exist at {}",
                path.display()
            )
        })?;
        if settings.api_enabled == Some(false) {
            bail!(
                "ShardBrowser local API is disabled in {} (enable it in Settings -> API & MCP and restart Launcher)",
                path.display()
            );
        }
        let secret = settings
            .api_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "api_secret is missing in {} (enable API server in ShardBrowser Settings)",
                    path.display()
                )
            })?;
        mint_hs256_jwt(secret, DEFAULT_JWT_TTL_SECS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_roundtrip_matches_api_rs_format() {
        let secret = "test-secret-key-for-unit-tests";
        let token = mint_hs256_jwt(secret, 120).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header["alg"], "HS256");
        assert_eq!(header["typ"], "JWT");

        let claims = verify_hs256_jwt(secret, &token).unwrap();
        assert_eq!(claims["sub"], "shardx-api");
        let iat = claims["iat"].as_u64().unwrap();
        let exp = claims["exp"].as_u64().unwrap();
        assert_eq!(exp - iat, 120);

        assert!(verify_hs256_jwt("wrong-secret", &token).is_err());
        assert!(mint_hs256_jwt("   ", 60).is_err());
    }

    #[test]
    fn loopback_guard_blocks_remote_hosts_unless_allowed() {
        assert_eq!(
            validate_api_base("http://127.0.0.1:40325/", false).unwrap(),
            "http://127.0.0.1:40325"
        );
        assert_eq!(
            validate_api_base("http://localhost:40325", false).unwrap(),
            "http://localhost:40325"
        );
        assert_eq!(
            validate_api_base("http://[::1]:40325", false).unwrap(),
            "http://[::1]:40325"
        );
        assert!(validate_api_base("https://evil.example:40325", false).is_err());
        assert!(validate_api_base("ftp://127.0.0.1:40325", true).is_err());
        assert_eq!(
            validate_api_base("https://internal.example:40325", true).unwrap(),
            "https://internal.example:40325"
        );
    }

    #[test]
    fn auth_provider_reads_settings_and_mints_jwt() {
        let dir = std::env::temp_dir().join(format!(
            "shardx-mcp-auth-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let settings_file = dir.join("settings.json");
        fs::write(
            &settings_file,
            r#"{"api_enabled":true,"api_port":41234,"api_secret":"unit-secret-123"}"#,
        )
        .unwrap();

        let provider = AuthProvider {
            api_override: None,
            token_override: None,
            settings_path: Some(settings_file.clone()),
            allow_remote: false,
        };
        assert_eq!(provider.api_base().unwrap(), "http://127.0.0.1:41234");
        let jwt = provider.bearer_token().unwrap();
        let claims = verify_hs256_jwt("unit-secret-123", &jwt).unwrap();
        assert_eq!(claims["sub"], "shardx-api");

        fs::write(
            &settings_file,
            r#"{"api_enabled":false,"api_port":41234,"api_secret":"unit-secret-123"}"#,
        )
        .unwrap();
        assert!(provider.bearer_token().is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
