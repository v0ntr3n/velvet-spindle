//! Live geo lookup for proxies — mirrors `geo_check_via` in the launcher.
//! Supports ip-api.com / ipapi.co / ipwho.is. SOCKS5 routes via `socks5h`
//! (DNS through the proxy); HTTP/HTTPS via the matching scheme.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::proxy::{ParsedProxy, ProxyScheme};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GeoInfo {
    pub ip: String,
    pub country: String,
    /// ISO-3166 alpha-2.
    pub country_code: String,
    pub region: String,
    pub city: String,
    pub isp: String,
    /// IANA timezone.
    pub timezone: String,
    pub latitude: f64,
    pub longitude: f64,
    pub provider: String,
}

const ALL_PROVIDERS: &[&str] = &["ip-api.com", "ipapi.co", "ipwho.is"];

/// Ordered geo provider chain: chosen first, followed by HTTPS fallbacks.
pub fn provider_chain(chosen: &str) -> Vec<String> {
    let first = if chosen.trim().is_empty() {
        "ip-api.com"
    } else {
        chosen.trim()
    };
    let mut out = vec![first.to_string()];
    for &p in ALL_PROVIDERS {
        if p != first {
            out.push(p.to_string());
        }
    }
    out
}

fn url_for(provider: &str) -> &'static str {
    match provider {
        "ipapi.co" => "https://ipapi.co/json/",
        "ipwho.is" => "https://ipwho.is/",
        _ => "http://ip-api.com/json/?fields=status,message,query,country,countryCode,regionName,city,isp,timezone,lat,lon",
    }
}

/// Build the reqwest proxy URL with RFC 3986 percent-encoding (`%20` for space, never `+`).
pub(crate) fn proxy_url_for_reqwest(p: &ParsedProxy) -> String {
    let scheme = match p.scheme {
        ProxyScheme::Socks5 => "socks5h", // DNS via proxy
        ProxyScheme::Http => "http",
        ProxyScheme::Https => "https",
    };
    if p.username.is_empty() && p.password.is_empty() {
        format!("{scheme}://{}:{}", p.host, p.port)
    } else {
        format!(
            "{scheme}://{}:{}@{}:{}",
            crate::proxy::percent_encode_userinfo(&p.username),
            crate::proxy::percent_encode_userinfo(&p.password),
            p.host,
            p.port
        )
    }
}

fn parse_provider_body(provider: &str, body: &Value) -> Result<GeoInfo> {
    let s = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let f = |k: &str| body.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);

    if body.get("error").and_then(|v| v.as_bool()) == Some(true)
        || body.get("success").and_then(|v| v.as_bool()) == Some(false)
    {
        let why = body
            .get("reason")
            .or_else(|| body.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or("refused");
        return Err(anyhow!("{provider}: {why}"));
    }

    let info = match provider {
        "ip-api.com" => {
            if s("status") == "fail" {
                return Err(anyhow!("ip-api.com: {}", s("message")));
            }
            GeoInfo {
                ip: s("query"),
                country: s("country"),
                country_code: s("countryCode"),
                region: s("regionName"),
                city: s("city"),
                isp: s("isp"),
                timezone: s("timezone"),
                latitude: f("lat"),
                longitude: f("lon"),
                provider: provider.into(),
            }
        }
        "ipapi.co" => GeoInfo {
            ip: s("ip"),
            country: s("country_name"),
            country_code: s("country_code"),
            region: s("region"),
            city: s("city"),
            isp: s("org"),
            timezone: s("timezone"),
            latitude: f("latitude"),
            longitude: f("longitude"),
            provider: provider.into(),
        },
        "ipwho.is" => GeoInfo {
            ip: s("ip"),
            country: s("country"),
            country_code: s("country_code"),
            region: s("region"),
            city: s("city"),
            isp: body
                .get("connection")
                .and_then(|c| c.get("isp"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            timezone: body
                .get("timezone")
                .and_then(|t| t.get("id"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            latitude: f("latitude"),
            longitude: f("longitude"),
            provider: provider.into(),
        },
        _ => GeoInfo {
            ip: {
                let q = s("query");
                if q.is_empty() { s("ip") } else { q }
            },
            country: s("country"),
            country_code: {
                let cc = s("countryCode");
                if cc.is_empty() { s("country_code") } else { cc }
            },
            timezone: s("timezone"),
            provider: provider.into(),
            ..Default::default()
        },
    };
    if info.ip.trim().is_empty() {
        return Err(anyhow!("{provider}: answered without an IP"));
    }
    Ok(info)
}

async fn geo_check_one(client: &reqwest::Client, provider: &str, url: &str) -> Result<GeoInfo> {
    let body: Value = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    parse_provider_body(provider, &body)
}

fn is_proxy_tls_refusal(err: &anyhow::Error, proxy: Option<&ParsedProxy>, url: &str) -> bool {
    if !proxy.is_some_and(|p| p.scheme == ProxyScheme::Https) {
        return false;
    }
    if err
        .chain()
        .any(|cause| cause.downcast_ref::<crate::proxy_tls::VerifyError>().is_some())
    {
        return true;
    }
    if url.starts_with("http://")
        && err
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|re| re.is_connect())
    {
        return true;
    }
    let chain = format!("{err:#}");
    chain.contains("certificate of the proxy:")
        || chain.contains("intermediate generation ")
        || chain.contains("intermediate without a generation")
}

/// Probe the geo `proxy` exits at, or direct geo when `proxy` is `None`.
/// Tries `provider` first, then falls back through the remaining HTTPS
/// providers (`ipapi.co`, `ipwho.is`) — matching launcher `geo_check_via`.
pub async fn geo_check_via(proxy: Option<&ParsedProxy>, provider: &str) -> Result<GeoInfo> {
    let mut builder = reqwest::Client::builder().timeout(std::time::Duration::from_secs(8));
    if let Some(p) = proxy {
        let proxy_url = proxy_url_for_reqwest(p);
        builder = builder.proxy(reqwest::Proxy::all(&proxy_url).context("bad proxy URL")?);
        // An https proxy: TLS to it checked as its probe checks it; the site keeps the public roots.
        builder = p.tls_for_reqwest(builder)?;
    } else {
        builder = builder.no_proxy();
    }
    let client = builder.build()?;

    let mut failures = Vec::new();
    for p in provider_chain(provider) {
        let url = url_for(&p);
        match geo_check_one(&client, &p, url).await {
            Ok(info) => return Ok(info),
            Err(e) => {
                if is_proxy_tls_refusal(&e, proxy, url) {
                    return Err(e);
                }
                failures.push(format!("{p}: {e:#}"));
            }
        }
    }
    Err(anyhow!("every geo source failed — {}", failures.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::parse_proxy;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn proxy_url_percent_encodes_space_as_percent20_never_plus() {
        let p = parse_proxy("socks5://user%20name:pass%20with%2Ccomma%2Bplus@127.0.0.1:1080").unwrap();
        let url = proxy_url_for_reqwest(&p);
        assert_eq!(url, "socks5h://user%20name:pass%20with%2Ccomma%2Bplus@127.0.0.1:1080");
        assert!(!url.contains('+'), "must encode space as %20, not +: {url}");
    }

    #[test]
    fn provider_chain_includes_https_fallbacks() {
        assert_eq!(provider_chain("ip-api.com"), vec!["ip-api.com", "ipapi.co", "ipwho.is"]);
        assert_eq!(provider_chain("ipapi.co"), vec!["ipapi.co", "ip-api.com", "ipwho.is"]);
        assert_eq!(provider_chain(""), vec!["ip-api.com", "ipapi.co", "ipwho.is"]);
    }

    #[tokio::test]
    async fn geo_check_one_rejects_quota_errors_and_empty_ip_and_accepts_ipwho() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let bodies = vec![
            r#"{"status":"fail","message":"quota"}"#,
            r#"{"error":true,"reason":"RateLimited"}"#,
            r#"{"success":true,"ip":"198.51.100.7","country":"Germany","country_code":"DE","region":"Berlin","city":"Berlin","connection":{"isp":"ExampleNet"},"timezone":{"id":"Europe/Berlin"},"latitude":52.52,"longitude":13.4}"#,
        ];
        tokio::spawn(async move {
            for body in bodies {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut req = [0u8; 1024];
                let _ = s.read(&mut req).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://127.0.0.1:{port}/");
        assert!(geo_check_one(&client, "ip-api.com", &base).await.is_err());
        assert!(geo_check_one(&client, "ipapi.co", &base).await.is_err());
        let ok = geo_check_one(&client, "ipwho.is", &base).await.unwrap();
        assert_eq!(ok.provider, "ipwho.is");
        assert_eq!(ok.ip, "198.51.100.7");
        assert_eq!(ok.timezone, "Europe/Berlin");
        assert_eq!(ok.country_code, "DE");
    }
}
