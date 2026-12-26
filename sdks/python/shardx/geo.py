"""Live geo lookup for proxies — mirrors `geo_check_via` in
`src-tauri/src/proxy.rs`. Supports the same three providers
(ip-api.com / ipapi.co / ipwho.is) and uses `socks5h://` for SOCKS5 so
DNS is resolved through the proxy."""
from __future__ import annotations

from dataclasses import dataclass
from typing import Optional
from urllib.parse import quote

import httpx

from .proxy import ParsedProxy, proxy_ssl_context


@dataclass
class GeoInfo:
    ip: str
    country: str
    country_code: str   # ISO-3166 alpha-2
    region: str
    city: str
    isp: str
    timezone: str       # IANA, "" if provider didn't return one
    latitude: float
    longitude: float
    provider: str
    languages: str = "" # comma-separated ISO-639-1, only ipapi.co populates it


_URLS = {
    "ip-api.com": "http://ip-api.com/json/?fields=status,message,query,country,countryCode,regionName,city,isp,timezone,lat,lon",
    "ipapi.co":   "https://ipapi.co/json/",
    "ipwho.is":   "https://ipwho.is/",
}


def _proxy_url(p: ParsedProxy) -> str:
    """Build a proxy URL httpx accepts. `socks5h://` lets DNS go through the proxy."""
    scheme = "socks5h" if p.scheme == "socks5" else p.scheme
    if p.username or p.password:
        u = quote(p.username or "", safe="")
        pw = quote(p.password or "", safe="")
        return f"{scheme}://{u}:{pw}@{p.host}:{p.port}"
    return f"{scheme}://{p.host}:{p.port}"


_ALL_PROVIDERS = ("ip-api.com", "ipapi.co", "ipwho.is")


def provider_chain(chosen: str = "ip-api.com") -> list[str]:
    """Ordered geo provider chain: chosen first, followed by HTTPS fallbacks."""
    first = (chosen or "").strip() or "ip-api.com"
    return [first, *(p for p in _ALL_PROVIDERS if p != first)]


def _fetch_json(url: str, proxy: Optional[ParsedProxy]) -> dict:
    # httpx 0.28 dropped the `proxies={...}` mapping in favour of the
    # singular `proxy=...`. Both .Client and the new APIs accept it.
    kwargs: dict = {"timeout": 8.0}
    if proxy is not None:
        # An https proxy: TLS to it checked as its probe checks it; the site keeps the public roots.
        kwargs["proxy"] = httpx.Proxy(_proxy_url(proxy), ssl_context=proxy_ssl_context(proxy))
    else:
        kwargs["trust_env"] = False   # bypass system proxy on direct check

    with httpx.Client(**kwargs) as c:
        r = c.get(url)
        r.raise_for_status()
        return r.json()


def _parse_provider_body(provider: str, body: object) -> GeoInfo:
    if not isinstance(body, dict):
        raise RuntimeError(f"{provider}: response was not a JSON object")

    def s(key: str) -> str:
        v = body.get(key)
        return v if isinstance(v, str) else ""

    def f(key: str) -> float:
        v = body.get(key)
        try:
            return float(v) if v is not None else 0.0
        except (TypeError, ValueError):
            return 0.0

    if body.get("error") is True or body.get("success") is False:
        why = s("reason") or s("message") or "refused"
        raise RuntimeError(f"{provider}: {why}")

    if provider == "ip-api.com":
        if s("status") == "fail":
            raise RuntimeError(f"ip-api.com: {s('message') or 'unknown error'}")
        info = GeoInfo(
            ip=s("query"),
            country=s("country"),
            country_code=s("countryCode"),
            region=s("regionName"),
            city=s("city"),
            isp=s("isp"),
            timezone=s("timezone"),
            latitude=f("lat"),
            longitude=f("lon"),
            provider=provider,
        )
    elif provider == "ipapi.co":
        info = GeoInfo(
            ip=s("ip"),
            country=s("country_name"),
            country_code=s("country_code"),
            region=s("region"),
            city=s("city"),
            isp=s("org"),
            timezone=s("timezone"),
            latitude=f("latitude"),
            longitude=f("longitude"),
            provider=provider,
            languages=s("languages"),
        )
    elif provider == "ipwho.is":
        conn = body.get("connection") or {}
        tz = body.get("timezone") or {}
        info = GeoInfo(
            ip=s("ip"),
            country=s("country"),
            country_code=s("country_code"),
            region=s("region"),
            city=s("city"),
            isp=(conn.get("isp") if isinstance(conn, dict) else "") or "",
            timezone=(tz.get("id") if isinstance(tz, dict) else "") or "",
            latitude=f("latitude"),
            longitude=f("longitude"),
            provider=provider,
        )
    else:
        # Unknown provider — best-effort decode.
        info = GeoInfo(
            ip=s("query") or s("ip"), country=s("country"), country_code=s("countryCode") or s("country_code"),
            region="", city="", isp="", timezone=s("timezone"),
            latitude=0.0, longitude=0.0, provider=provider,
        )
    if not info.ip.strip():
        raise RuntimeError(f"{provider}: answered without an IP")
    return info


def _is_proxy_tls_refusal(exc: BaseException, proxy: Optional[ParsedProxy]) -> bool:
    """True when connecting to an https:// proxy failed TLS verification (retrying
    other geo providers through the same rejected proxy cert cannot succeed)."""
    if proxy is None or proxy.scheme != "https":
        return False
    connect_err = getattr(httpx, "ConnectError", None)
    if connect_err is not None and isinstance(exc, connect_err):
        return True
    return False


def geo_check_via(proxy: Optional[ParsedProxy], provider: str = "ip-api.com", *, _fetch=None) -> GeoInfo:
    """Probe the geo `proxy` exits at, or direct geo when `proxy` is None.

    Tries `provider` first, then falls back through the remaining HTTPS
    providers (`ipapi.co`, `ipwho.is`) — matching launcher `geo_check_via`.
    Raises `RuntimeError` if every provider in the chain fails (or re-raises
    proxy TLS certificate errors directly).
    """
    fetch = _fetch or _fetch_json
    failures: list[str] = []
    for p in provider_chain(provider):
        url = _URLS.get(p, _URLS["ip-api.com"])
        try:
            body = fetch(url, proxy)
            return _parse_provider_body(p, body)
        except Exception as exc:
            if _is_proxy_tls_refusal(exc, proxy):
                raise
            failures.append(f"{p}: {exc}")
    raise RuntimeError(f"every geo source failed — {'; '.join(failures)}")
