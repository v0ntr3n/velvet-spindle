"""Resolve `"auto"` sentinels in a profile config — port of
`resolve_auto_fields` in `src-tauri/src/launch.rs`. Reads the live geo
(through the bound proxy when present, direct otherwise), falls back to
the host TZ/locale on failure, then mutates `cfg` in place to write
concrete timezone / navigator.language / accept_language / languages /
icu_locale / geolocation values."""
from __future__ import annotations

import os
import re
import sys
from pathlib import Path
from typing import Mapping, Optional, Tuple

from .geo import GeoInfo, geo_check_via
from .languages import accept_language_header, chrome_languages
from .proxy import ParsedProxy


def _country_to_locale(cc: str) -> str:
    """ISO-3166 alpha-2 → the language a Chrome there shows. Ported 1:1 from the
    launcher's Rust `country_to_locale` (src-tauri/src/space/local/proxy.rs).
    Hispanic America is es-419: Chrome has no es-MX/es-PE pack (#214)."""
    return _CC_TO_LOCALE.get((cc or "").upper(), "en-US")


def _country_to_timezone(cc: str) -> str:
    """Country → IANA timezone fallback for providers that omit timezone.
    Ported 1:1 from launcher's Rust `country_to_timezone`."""
    return _CC_TO_TZ.get((cc or "").upper(), "UTC")


_CC_TO_TZ: dict[str, str] = {
    "US": "America/New_York", "CA": "America/Toronto",
    "GB": "Europe/London", "UK": "Europe/London",
    "DE": "Europe/Berlin", "FR": "Europe/Paris", "ES": "Europe/Madrid",
    "IT": "Europe/Rome", "NL": "Europe/Amsterdam", "PL": "Europe/Warsaw",
    "PT": "Europe/Lisbon", "RO": "Europe/Bucharest", "RU": "Europe/Moscow",
    "UA": "Europe/Kyiv", "TR": "Europe/Istanbul", "GR": "Europe/Athens",
    "CZ": "Europe/Prague", "HU": "Europe/Budapest",
    "SE": "Europe/Stockholm", "FI": "Europe/Helsinki",
    "NO": "Europe/Oslo", "DK": "Europe/Copenhagen",
    "CH": "Europe/Zurich", "AT": "Europe/Vienna",
    "BR": "America/Sao_Paulo", "AR": "America/Argentina/Buenos_Aires",
    "MX": "America/Mexico_City",
    "AU": "Australia/Sydney", "NZ": "Pacific/Auckland",
    "IN": "Asia/Kolkata", "ID": "Asia/Jakarta", "MY": "Asia/Kuala_Lumpur",
    "SG": "Asia/Singapore", "TH": "Asia/Bangkok", "VN": "Asia/Ho_Chi_Minh",
    "CN": "Asia/Shanghai", "HK": "Asia/Hong_Kong", "TW": "Asia/Taipei",
    "JP": "Asia/Tokyo", "KR": "Asia/Seoul",
    "IL": "Asia/Jerusalem", "SA": "Asia/Riyadh", "AE": "Asia/Dubai",
    # Every country _CC_TO_LOCALE names has a zone here, so none starts on UTC.
    "IE": "Europe/Dublin", "ZA": "Africa/Johannesburg", "LI": "Europe/Vaduz",
    "MC": "Europe/Monaco", "BE": "Europe/Brussels", "SM": "Europe/San_Marino",
    "SK": "Europe/Bratislava", "MD": "Europe/Chisinau", "BY": "Europe/Minsk",
    "CY": "Asia/Nicosia", "EE": "Europe/Tallinn", "LV": "Europe/Riga",
    "LT": "Europe/Vilnius", "BG": "Europe/Sofia", "HR": "Europe/Zagreb",
    "SI": "Europe/Ljubljana", "RS": "Europe/Belgrade", "CO": "America/Bogota",
    "CL": "America/Santiago", "PE": "America/Lima", "VE": "America/Caracas",
    "EC": "America/Guayaquil", "BO": "America/La_Paz", "PY": "America/Asuncion",
    "UY": "America/Montevideo", "CR": "America/Costa_Rica", "PA": "America/Panama",
    "DO": "America/Santo_Domingo", "GT": "America/Guatemala", "HN": "America/Tegucigalpa",
    "SV": "America/El_Salvador", "NI": "America/Managua", "PR": "America/Puerto_Rico",
    "CU": "America/Havana", "AO": "Africa/Luanda", "MZ": "Africa/Maputo",
    "EG": "Africa/Cairo", "IQ": "Asia/Baghdad", "JO": "Asia/Amman",
    "KW": "Asia/Kuwait", "QA": "Asia/Qatar", "BH": "Asia/Bahrain",
    "OM": "Asia/Muscat", "YE": "Asia/Aden", "LY": "Africa/Tripoli",
    "SY": "Asia/Damascus", "SD": "Africa/Khartoum", "PS": "Asia/Hebron",
    "IR": "Asia/Tehran", "PH": "Asia/Manila",
}


_CC_TO_LOCALE: dict[str, str] = {
    "US": "en-US", "GB": "en-GB", "UK": "en-GB", "CA": "en-CA",
    "AU": "en-AU", "NZ": "en-NZ", "IE": "en-IE", "ZA": "en-ZA", "IN": "en-IN",
    "DE": "de-DE", "LI": "de-DE", "AT": "de-AT", "CH": "de-CH",
    "FR": "fr-FR", "MC": "fr-FR", "BE": "fr-BE",
    "ES": "es-ES",
    **{cc: "es-419" for cc in ("MX", "AR", "CO", "CL", "PE", "VE", "EC", "BO", "PY", "UY", "CR", "PA",
                               "DO", "GT", "HN", "SV", "NI", "PR", "CU")},
    "IT": "it-IT", "SM": "it-IT", "NL": "nl-NL", "PL": "pl-PL",
    "BR": "pt-BR", "PT": "pt-PT", "AO": "pt-PT", "MZ": "pt-PT",
    "RO": "ro-RO", "MD": "ro-RO", "RU": "ru-RU", "BY": "be-BY", "UA": "uk-UA",
    "TR": "tr-TR", "GR": "el-GR", "CY": "el-GR",
    "CZ": "cs-CZ", "SK": "sk-SK", "HU": "hu-HU",
    "SE": "sv-SE", "FI": "fi-FI", "NO": "nb-NO", "DK": "da-DK",
    "EE": "et-EE", "LV": "lv-LV", "LT": "lt",
    "BG": "bg-BG", "HR": "hr-HR", "SI": "sl-SI", "RS": "sr-RS",
    "IL": "he-IL",
    # Chrome has one Arabic pack, "ar", and no regional Arabic in its language list.
    **{cc: "ar" for cc in ("SA", "AE", "EG", "IQ", "JO", "KW", "QA", "BH", "OM", "YE", "LY", "SY", "SD", "PS")},
    "IR": "fa",
    "ID": "id-ID", "MY": "ms-MY", "PH": "fil-PH", "VN": "vi-VN", "TH": "th-TH",
    "CN": "zh-CN", "HK": "zh-HK", "TW": "zh-TW",
    "JP": "ja-JP", "KR": "ko-KR",
}


def has_auto_fields(cfg: dict) -> bool:
    """True when at least one auto-resolvable sentinel is present."""
    if cfg.get("timezone") == "auto":
        return True
    nav = cfg.get("navigator") or {}
    if nav.get("language") == "auto":
        return True
    geo = cfg.get("geolocation") or {}
    if isinstance(geo, dict) and geo.get("mode") == "auto":
        return True
    return False


_IANA_TZ_RE = re.compile(r"^(?:UTC|GMT|[A-Za-z][A-Za-z0-9_+-]*(?:/[A-Za-z0-9_+-]+)+)$", re.ASCII)


def _is_valid_iana_tz(tz: str) -> bool:
    t = (tz or "").strip()
    return bool(t and len(t) <= 64 and t.lower() != "auto" and ".." not in t and _IANA_TZ_RE.match(t))


# Unicode CLDR windowsZones.xml mapping: Windows TimeZoneKeyName -> default ("001") IANA TZ.
_WINDOWS_TZ_TO_IANA: dict[str, str] = {
    "AUS Central Standard Time": "Australia/Darwin",
    "AUS Eastern Standard Time": "Australia/Sydney",
    "Afghanistan Standard Time": "Asia/Kabul",
    "Alaskan Standard Time": "America/Anchorage",
    "Aleutian Standard Time": "America/Adak",
    "Altai Standard Time": "Asia/Barnaul",
    "Arab Standard Time": "Asia/Riyadh",
    "Arabian Standard Time": "Asia/Dubai",
    "Arabic Standard Time": "Asia/Baghdad",
    "Argentina Standard Time": "America/Argentina/Buenos_Aires",
    "Astrakhan Standard Time": "Europe/Astrakhan",
    "Atlantic Standard Time": "America/Halifax",
    "Aus Central W. Standard Time": "Australia/Eucla",
    "Azerbaijan Standard Time": "Asia/Baku",
    "Azores Standard Time": "Atlantic/Azores",
    "Bahia Standard Time": "America/Bahia",
    "Bangladesh Standard Time": "Asia/Dhaka",
    "Belarus Standard Time": "Europe/Minsk",
    "Bougainville Standard Time": "Pacific/Bougainville",
    "Canada Central Standard Time": "America/Regina",
    "Cape Verde Standard Time": "Atlantic/Cape_Verde",
    "Caucasus Standard Time": "Asia/Yerevan",
    "Cen. Australia Standard Time": "Australia/Adelaide",
    "Central America Standard Time": "America/Guatemala",
    "Central Asia Standard Time": "Asia/Bishkek",
    "Central Brazilian Standard Time": "America/Cuiaba",
    "Central Europe Standard Time": "Europe/Budapest",
    "Central European Standard Time": "Europe/Warsaw",
    "Central Pacific Standard Time": "Pacific/Guadalcanal",
    "Central Standard Time": "America/Chicago",
    "Central Standard Time (Mexico)": "America/Mexico_City",
    "Chatham Islands Standard Time": "Pacific/Chatham",
    "China Standard Time": "Asia/Shanghai",
    "Cuba Standard Time": "America/Havana",
    "Dateline Standard Time": "Etc/GMT+12",
    "E. Africa Standard Time": "Africa/Nairobi",
    "E. Australia Standard Time": "Australia/Brisbane",
    "E. Europe Standard Time": "Europe/Chisinau",
    "E. South America Standard Time": "America/Sao_Paulo",
    "Easter Island Standard Time": "Pacific/Easter",
    "Eastern Standard Time": "America/New_York",
    "Eastern Standard Time (Mexico)": "America/Cancun",
    "Egypt Standard Time": "Africa/Cairo",
    "Ekaterinburg Standard Time": "Asia/Yekaterinburg",
    "FLE Standard Time": "Europe/Kyiv",
    "Fiji Standard Time": "Pacific/Fiji",
    "GMT Standard Time": "Europe/London",
    "GTB Standard Time": "Europe/Bucharest",
    "Georgian Standard Time": "Asia/Tbilisi",
    "Greenland Standard Time": "America/Nuuk",
    "Greenwich Standard Time": "Atlantic/Reykjavik",
    "Haiti Standard Time": "America/Port-au-Prince",
    "Hawaiian Standard Time": "Pacific/Honolulu",
    "India Standard Time": "Asia/Kolkata",
    "Iran Standard Time": "Asia/Tehran",
    "Israel Standard Time": "Asia/Jerusalem",
    "Jordan Standard Time": "Asia/Amman",
    "Kaliningrad Standard Time": "Europe/Kaliningrad",
    "Korea Standard Time": "Asia/Seoul",
    "Libya Standard Time": "Africa/Tripoli",
    "Line Islands Standard Time": "Pacific/Kiritimati",
    "Lord Howe Standard Time": "Australia/Lord_Howe",
    "Magadan Standard Time": "Asia/Magadan",
    "Magallanes Standard Time": "America/Punta_Arenas",
    "Marquesas Standard Time": "Pacific/Marquesas",
    "Mauritius Standard Time": "Indian/Mauritius",
    "Middle East Standard Time": "Asia/Beirut",
    "Montevideo Standard Time": "America/Montevideo",
    "Morocco Standard Time": "Africa/Casablanca",
    "Mountain Standard Time": "America/Denver",
    "Mountain Standard Time (Mexico)": "America/Mazatlan",
    "Myanmar Standard Time": "Asia/Yangon",
    "N. Central Asia Standard Time": "Asia/Novosibirsk",
    "Namibia Standard Time": "Africa/Windhoek",
    "Nepal Standard Time": "Asia/Kathmandu",
    "New Zealand Standard Time": "Pacific/Auckland",
    "Newfoundland Standard Time": "America/St_Johns",
    "Norfolk Standard Time": "Pacific/Norfolk",
    "North Asia East Standard Time": "Asia/Irkutsk",
    "North Asia Standard Time": "Asia/Krasnoyarsk",
    "North Korea Standard Time": "Asia/Pyongyang",
    "Omsk Standard Time": "Asia/Omsk",
    "Pacific SA Standard Time": "America/Santiago",
    "Pacific Standard Time": "America/Los_Angeles",
    "Pacific Standard Time (Mexico)": "America/Tijuana",
    "Pakistan Standard Time": "Asia/Karachi",
    "Paraguay Standard Time": "America/Asuncion",
    "Qyzylorda Standard Time": "Asia/Qyzylorda",
    "Romance Standard Time": "Europe/Paris",
    "Russia Time Zone 10": "Asia/Srednekolymsk",
    "Russia Time Zone 11": "Asia/Kamchatka",
    "Russia Time Zone 3": "Europe/Samara",
    "Russian Standard Time": "Europe/Moscow",
    "SA Eastern Standard Time": "America/Cayenne",
    "SA Pacific Standard Time": "America/Bogota",
    "SA Western Standard Time": "America/La_Paz",
    "SE Asia Standard Time": "Asia/Bangkok",
    "Saint Pierre Standard Time": "America/Miquelon",
    "Sakhalin Standard Time": "Asia/Sakhalin",
    "Samoa Standard Time": "Pacific/Apia",
    "Sao Tome Standard Time": "Africa/Sao_Tome",
    "Saratov Standard Time": "Europe/Saratov",
    "Singapore Standard Time": "Asia/Singapore",
    "South Africa Standard Time": "Africa/Johannesburg",
    "South Sudan Standard Time": "Africa/Juba",
    "Sri Lanka Standard Time": "Asia/Colombo",
    "Sudan Standard Time": "Africa/Khartoum",
    "Syria Standard Time": "Asia/Damascus",
    "Taipei Standard Time": "Asia/Taipei",
    "Tasmania Standard Time": "Australia/Hobart",
    "Tocantins Standard Time": "America/Araguaina",
    "Tokyo Standard Time": "Asia/Tokyo",
    "Tomsk Standard Time": "Asia/Tomsk",
    "Tonga Standard Time": "Pacific/Tongatapu",
    "Transbaikal Standard Time": "Asia/Chita",
    "Turkey Standard Time": "Europe/Istanbul",
    "Turks And Caicos Standard Time": "America/Grand_Turk",
    "US Eastern Standard Time": "America/Indiana/Indianapolis",
    "US Mountain Standard Time": "America/Phoenix",
    "UTC": "UTC",
    "UTC+12": "Etc/GMT-12",
    "UTC+13": "Etc/GMT-13",
    "UTC-02": "Etc/GMT+2",
    "UTC-08": "Etc/GMT+8",
    "UTC-09": "Etc/GMT+9",
    "UTC-11": "Etc/GMT+11",
    "Ulaanbaatar Standard Time": "Asia/Ulaanbaatar",
    "Venezuela Standard Time": "America/Caracas",
    "Vladivostok Standard Time": "Asia/Vladivostok",
    "Volgograd Standard Time": "Europe/Volgograd",
    "W. Australia Standard Time": "Australia/Perth",
    "W. Central Africa Standard Time": "Africa/Lagos",
    "W. Europe Standard Time": "Europe/Berlin",
    "W. Mongolia Standard Time": "Asia/Hovd",
    "West Asia Standard Time": "Asia/Tashkent",
    "West Bank Standard Time": "Asia/Hebron",
    "West Pacific Standard Time": "Pacific/Port_Moresby",
    "Yakutsk Standard Time": "Asia/Yakutsk",
    "Yukon Standard Time": "America/Whitehorse",
}

_WINDOWS_TZ_TERRITORY_OVERRIDES: dict[tuple[str, str], str] = {
    ("SE Asia Standard Time", "VN"): "Asia/Ho_Chi_Minh",
    ("SE Asia Standard Time", "ID"): "Asia/Jakarta",
    ("SE Asia Standard Time", "KH"): "Asia/Phnom_Penh",
    ("SE Asia Standard Time", "LA"): "Asia/Vientiane",
    ("China Standard Time", "HK"): "Asia/Hong_Kong",
    ("China Standard Time", "MO"): "Asia/Macau",
    ("Singapore Standard Time", "MY"): "Asia/Kuala_Lumpur",
    ("Singapore Standard Time", "PH"): "Asia/Manila",
    ("Eastern Standard Time", "CA"): "America/Toronto",
    ("Pacific Standard Time", "CA"): "America/Vancouver",
    ("Central Standard Time", "CA"): "America/Winnipeg",
    ("Mountain Standard Time", "CA"): "America/Edmonton",
    ("W. Europe Standard Time", "NL"): "Europe/Amsterdam",
    ("W. Europe Standard Time", "AT"): "Europe/Vienna",
    ("W. Europe Standard Time", "CH"): "Europe/Zurich",
    ("W. Europe Standard Time", "IT"): "Europe/Rome",
    ("W. Europe Standard Time", "SE"): "Europe/Stockholm",
    ("W. Europe Standard Time", "NO"): "Europe/Oslo",
    ("Romance Standard Time", "ES"): "Europe/Madrid",
    ("Romance Standard Time", "BE"): "Europe/Brussels",
    ("Romance Standard Time", "DK"): "Europe/Copenhagen",
    ("Central Europe Standard Time", "CZ"): "Europe/Prague",
    ("Central Europe Standard Time", "SK"): "Europe/Bratislava",
    ("Central Europe Standard Time", "RS"): "Europe/Belgrade",
    ("Central Europe Standard Time", "SI"): "Europe/Ljubljana",
    ("Central European Standard Time", "HR"): "Europe/Zagreb",
    ("FLE Standard Time", "FI"): "Europe/Helsinki",
    ("FLE Standard Time", "BG"): "Europe/Sofia",
    ("FLE Standard Time", "EE"): "Europe/Tallinn",
    ("FLE Standard Time", "LV"): "Europe/Riga",
    ("FLE Standard Time", "LT"): "Europe/Vilnius",
    ("GTB Standard Time", "GR"): "Europe/Athens",
    ("GMT Standard Time", "PT"): "Europe/Lisbon",
    ("GMT Standard Time", "IE"): "Europe/Dublin",
}


def windows_tz_to_iana(win_tz: str, country: Optional[str] = None) -> Optional[str]:
    """Map a Windows `TimeZoneKeyName` (e.g. 'SE Asia Standard Time') to a valid IANA zone."""
    key = (win_tz or "").strip()
    if not key:
        return None
    if _is_valid_iana_tz(key):
        return key
    if country:
        hit = _WINDOWS_TZ_TERRITORY_OVERRIDES.get((key, country.strip().upper()))
        if hit:
            return hit
    return _WINDOWS_TZ_TO_IANA.get(key)


def _windows_host_timezone() -> Optional[str]:
    if sys.platform != "win32":
        return None
    try:
        import winreg
        with winreg.OpenKey(
            winreg.HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\TimeZoneInformation",
        ) as k:
            tz_key, _ = winreg.QueryValueEx(k, "TimeZoneKeyName")
        country: Optional[str] = None
        try:
            with winreg.OpenKey(
                winreg.HKEY_CURRENT_USER,
                r"Control Panel\International\Geo",
            ) as gk:
                geo_name, _ = winreg.QueryValueEx(gk, "Name")
                if isinstance(geo_name, str) and geo_name.strip():
                    country = geo_name.strip()
        except OSError:
            pass
        if isinstance(tz_key, str):
            return windows_tz_to_iana(tz_key, country)
    except Exception:
        pass
    return None


def _host_timezone() -> Optional[str]:
    tz = os.environ.get("TZ", "").strip()
    if tz and _is_valid_iana_tz(tz):
        return tz
    # /etc/localtime symlink on Unix.
    try:
        target = os.readlink("/etc/localtime")
        for prefix in ("/usr/share/zoneinfo/", "/var/db/timezone/zoneinfo/"):
            i = target.find(prefix)
            if i >= 0:
                candidate = target[i + len(prefix):].strip()
                if _is_valid_iana_tz(candidate):
                    return candidate
    except OSError:
        pass
    # /etc/timezone on Debian/Ubuntu.
    try:
        etc_tz = Path("/etc/timezone").read_text(encoding="utf-8").strip()
        if _is_valid_iana_tz(etc_tz):
            return etc_tz
    except OSError:
        pass
    # Windows: map registry TimeZoneKeyName via CLDR table (never raw time.tzname).
    win_iana = _windows_host_timezone()
    if win_iana and _is_valid_iana_tz(win_iana):
        return win_iana
    return None


def host_locale_from(env: Mapping[str, str]) -> Optional[str]:
    """Extract BCP-47 locale using POSIX precedence ($LC_ALL > $LC_MESSAGES > $LANG),
    stripping `.charset` and `@modifier` (e.g. 'sr_RS@latin' -> 'sr-RS')."""
    for var in ("LC_ALL", "LC_MESSAGES", "LANG"):
        v = env.get(var, "")
        if not v:
            continue
        stripped = v.split(".", 1)[0].split("@", 1)[0].strip().replace("_", "-")
        if "-" in stripped:
            return stripped
    return None


def _host_locale() -> str:
    return host_locale_from(os.environ) or "en-US"


def _norm_bcp47(tag: str) -> str:
    base = tag.strip().split("#", 1)[0].rstrip("_-")
    normalized = base.replace("_", "-").lower()
    parts = [p for p in normalized.split("-") if p]
    if not parts:
        return ""
    head = {"iw": "he", "in": "id", "tl": "fil"}.get(parts[0], parts[0])
    return head if len(parts) == 1 else f"{head}-{'-'.join(parts[1:])}"


def _primary_language(tag: str) -> str:
    return _norm_bcp47(tag).split("-", 1)[0]


def _claims_mobile(cfg: dict) -> bool:
    ch = cfg.get("client_hints") if isinstance(cfg.get("client_hints"), dict) else {}
    if ch.get("mobile") is True:
        return True
    if str(ch.get("platform") or "").strip().lower().startswith("android"):
        return True
    nav = cfg.get("navigator") if isinstance(cfg.get("navigator"), dict) else {}
    if "android" in str(nav.get("user_agent") or "").lower():
        return True
    plat = str(nav.get("platform") or "").strip().lower()
    return plat.startswith("android") or plat.startswith("linux arm")


# Full 60-entry Android Google TTS voice catalog matching `ANDROID_TTS_VOICES`
# in `src-tauri/src/launch.rs` (prevents ShardX's engine from synthesizing its
# alphabetical fallback table starting with `as_IN`). `en-US` leads `en-*` so
# primary-language and fallback matches pick `en-US`.
ANDROID_TTS_VOICES: tuple[tuple[str, str], ...] = (
    ("English United States", "en-US"),
    ("English United Kingdom", "en-GB"),
    ("English Australia", "en-AU"),
    ("English India", "en-IN"),
    ("English Nigeria", "en-NG"),
    ("Arabic", "ar"),
    ("Belarusian Belarus", "be-BY"),
    ("Bulgarian Bulgaria", "bg-BG"),
    ("Bengali Bangladesh", "bn-BD"),
    ("Bengali India", "bn-IN"),
    ("Catalan Spain", "ca-ES"),
    ("Czech Czechia", "cs-CZ"),
    ("Welsh United Kingdom", "cy-GB"),
    ("Danish Denmark", "da-DK"),
    ("German Germany", "de-DE"),
    ("Greek Greece", "el-GR"),
    ("Spanish United States", "es-US"),
    ("Spanish Spain", "es-ES"),
    ("Estonian Estonia", "et-EE"),
    ("Persian Iran", "fa-IR"),
    ("Finnish Finland", "fi-FI"),
    ("Filipino Philippines", "fil-PH"),
    ("French France", "fr-FR"),
    ("French Canada", "fr-CA"),
    ("Hebrew Israel", "he-IL"),
    ("Hindi India", "hi-IN"),
    ("Croatian Croatia", "hr-HR"),
    ("Hungarian Hungary", "hu-HU"),
    ("Indonesian Indonesia", "id-ID"),
    ("Icelandic Iceland", "is-IS"),
    ("Italian Italy", "it-IT"),
    ("Japanese Japan", "ja-JP"),
    ("Korean South Korea", "ko-KR"),
    ("Lithuanian Lithuania", "lt-LT"),
    ("Latvian Latvia", "lv-LV"),
    ("Malay Malaysia", "ms-MY"),
    ("Norwegian Bokmål Norway", "nb-NO"),
    ("Dutch Netherlands", "nl-NL"),
    ("Dutch Belgium", "nl-BE"),
    ("Polish Poland", "pl-PL"),
    ("Portuguese Brazil", "pt-BR"),
    ("Portuguese Portugal", "pt-PT"),
    ("Romanian Romania", "ro-RO"),
    ("Russian Russia", "ru-RU"),
    ("Slovak Slovakia", "sk-SK"),
    ("Slovenian Slovenia", "sl-SI"),
    ("Albanian Albania", "sq-AL"),
    ("Serbian Serbia", "sr-RS"),
    ("Swedish Sweden", "sv-SE"),
    ("Swahili Kenya", "sw-KE"),
    ("Tamil India", "ta-IN"),
    ("Telugu India", "te-IN"),
    ("Thai Thailand", "th-TH"),
    ("Turkish Turkey", "tr-TR"),
    ("Ukrainian Ukraine", "uk-UA"),
    ("Urdu Pakistan", "ur-PK"),
    ("Vietnamese Vietnam", "vi-VN"),
    ("Chinese China", "zh-CN"),
    ("Chinese Hong Kong", "zh-HK"),
    ("Chinese Taiwan", "zh-TW"),
)


def _seed_android_voices() -> list[dict]:
    return [
        {"name": name, "lang": lang, "local_service": True, "is_default": False}
        for name, lang in ANDROID_TTS_VOICES
    ]


# Canonical Chrome remote Google TTS voice order (`local_service: False`),
# matching Chrome's network speech synthesis extension manifest (`Google Deutsch`
# first, `Google US English` second, etc.). Normalized lowercase with regular spaces.
CANONICAL_GOOGLE_REMOTE_VOICES: tuple[str, ...] = (
    "google deutsch",
    "google us english",
    "google uk english female",
    "google uk english male",
    "google español",
    "google español de estados unidos",
    "google français",
    "google हिन्दी",
    "google bahasa indonesia",
    "google italiano",
    "google 日本語",
    "google 한국의",
    "google nederlands",
    "google polski",
    "google português do brasil",
    "google русский",
    "google 普通话（中国大陆）",
    "google 粤語（香港）",
    "google 國語（臺灣）",
)

_CANONICAL_GOOGLE_REMOTE_RANK: dict[str, int] = {
    name: idx for idx, name in enumerate(CANONICAL_GOOGLE_REMOTE_VOICES)
}


def _canonical_google_remote_rank(v: object) -> int:
    if not isinstance(v, dict):
        return len(CANONICAL_GOOGLE_REMOTE_VOICES)
    raw = v.get("name")
    if not isinstance(raw, str):
        return len(CANONICAL_GOOGLE_REMOTE_VOICES)
    norm = " ".join(raw.replace("\u00a0", " ").strip().split()).lower()
    return _CANONICAL_GOOGLE_REMOTE_RANK.get(norm, len(CANONICAL_GOOGLE_REMOTE_VOICES))


def _normalize_os_name(platform: str) -> str:
    p = (platform or "").strip().lower()
    if p.startswith("android") or p.startswith("linux arm"):
        return "Android"
    if p.startswith("linux") or p.startswith("x11"):
        return "Linux"
    if p.startswith("win"):
        return "Windows"
    if p.startswith("mac") or p in ("darwin", "osx"):
        return "macOS"
    return ""


def _current_host_os() -> str:
    if sys.platform == "win32":
        return "Windows"
    if sys.platform == "darwin":
        return "macOS"
    if sys.platform.startswith("linux"):
        return "Linux"
    return ""


def profile_os_name(cfg: dict) -> str:
    """Normalized OS name claimed by `cfg` (`"Windows" | "macOS" | "Linux" | "Android" | ""`)."""
    if _claims_mobile(cfg):
        return "Android"
    nav = cfg.get("navigator") if isinstance(cfg.get("navigator"), dict) else {}
    plat = nav.get("platform")
    if isinstance(plat, str):
        norm = _normalize_os_name(plat)
        if norm:
            return norm
    ch = cfg.get("client_hints") if isinstance(cfg.get("client_hints"), dict) else {}
    ch_plat = ch.get("platform")
    if isinstance(ch_plat, str):
        norm = _normalize_os_name(ch_plat)
        if norm:
            return norm
    ua = str(nav.get("user_agent") or "").lower()
    if "windows nt" in ua:
        return "Windows"
    if "macintosh" in ua:
        return "macOS"
    if "x11; linux" in ua:
        return "Linux"
    return ""


def align_speech_default_voice(cfg: dict, *, host_os: Optional[str] = None) -> bool:
    """Align `speech.voices` with `navigator.language`:
    - Reorders the matched voice to **index 0** (ShardX `chrome.dll` ignores
      JSON `is_default` and unconditionally sets `default = (index == 0)`) and
      updates `is_default` (`True` at index 0, `False` on others).
    - Precedence: exact case-insensitive BCP-47 -> primary language prefix ->
      `en-US` -> any `en-*`.
    - When `voices[0]["local_service"] is True`:
      - Same-OS (`profile_os == host_os`): keeps/restores canonical Chrome remote
        Google voice order (`Google Deutsch` first, `Google US English` second, …)
        among `local_service: False` voices.
      - Cross-OS (`profile_os != host_os`): promotes the locale-matched remote
        voice to the first `local_service: False` slot so hosts that drop
        cross-OS local voices never fall back to `Google Deutsch` as default (#81).
    - On Android / mobile profiles where `speech.voices` is absent or empty,
      seeds the full 60-entry `ANDROID_TTS_VOICES` catalog and reorders the
      matched locale to index 0 so the engine never falls back to `as_IN`."""
    nav = cfg.get("navigator") if isinstance(cfg.get("navigator"), dict) else {}
    raw_lang = nav.get("language")
    if not isinstance(raw_lang, str):
        return False
    locale = raw_lang.strip()
    if not locale or locale.lower() == "auto":
        return False
    target_norm = _norm_bcp47(locale)
    target_primary = _primary_language(locale)
    if not target_primary:
        return False

    populated = False
    speech = cfg.get("speech")
    voices = speech.get("voices") if isinstance(speech, dict) and isinstance(speech.get("voices"), list) else None

    if not voices:
        if not _claims_mobile(cfg):
            return False
        if not isinstance(speech, dict):
            speech = {}
            cfg["speech"] = speech
        voices = _seed_android_voices()
        speech["voices"] = voices
        populated = True

    def voice_lang(v: object) -> str:
        if not isinstance(v, dict):
            return ""
        val = v.get("lang")
        return val if isinstance(val, str) else ""

    def is_local(v: object) -> Optional[bool]:
        if not isinstance(v, dict):
            return None
        val = v.get("local_service")
        return val if isinstance(val, bool) else None

    def find_match(pred) -> Optional[int]:
        idx = next((i for i, v in enumerate(voices) if pred(v) and _norm_bcp47(voice_lang(v)) == target_norm), None)
        if idx is not None:
            return idx
        idx = next((i for i, v in enumerate(voices) if pred(v) and _primary_language(voice_lang(v)) == target_primary), None)
        if idx is not None:
            return idx
        idx = next((i for i, v in enumerate(voices) if pred(v) and _norm_bcp47(voice_lang(v)) == "en-us"), None)
        if idx is not None:
            return idx
        return next((i for i, v in enumerate(voices) if pred(v) and _primary_language(voice_lang(v)) == "en"), None)

    profile_os = profile_os_name(cfg)
    norm_host_os = _normalize_os_name(host_os) if host_os is not None else _current_host_os()
    same_os_desktop = (not _claims_mobile(cfg)) and bool(profile_os and norm_host_os and profile_os == norm_host_os)
    has_local = any(is_local(v) is True for v in voices)

    if same_os_desktop and has_local:
        target_idx = find_match(lambda v: is_local(v) is True)
        if target_idx is None:
            target_idx = next((i for i, v in enumerate(voices) if is_local(v) is True), None)
    else:
        target_idx = find_match(lambda _v: True)
    if target_idx is None:
        return populated

    changed = populated
    defaults_ok = (
        isinstance(voices[0], dict)
        and voices[0].get("is_default") is True
        and all(not (isinstance(v, dict) and v.get("is_default") is True) for v in voices[1:])
    )

    if target_idx != 0:
        picked = voices.pop(target_idx)
        voices.insert(0, picked)
        changed = True

    if same_os_desktop:
        # Same-OS desktop profiles preserve local voices natively; unconditionally
        # keep/restore canonical Chrome remote Google voice order (`Google Deutsch`
        # first, `Google US English` second, ...) among `local_service: False`
        # voices at `i > 0` (#110 Issue 4C).
        remote_indices = [i for i in range(1, len(voices)) if is_local(voices[i]) is False]
        if len(remote_indices) > 1:
            tagged = [
                (pos, _canonical_google_remote_rank(voices[idx]), voices[idx])
                for pos, idx in enumerate(remote_indices)
            ]
            tagged.sort(key=lambda item: (item[1], item[0]))
            if any(item[0] != pos for pos, item in enumerate(tagged)):
                for pos, idx in enumerate(remote_indices):
                    voices[idx] = tagged[pos][2]
                changed = True
    elif is_local(voices[0]) is True:
        # On cross-OS profiles (e.g. macOS on Windows hosts), ShardX hides/drops
        # `local_service: true` voices and assigns `default = (index == 0)` to the
        # first `local_service: false` voice. Promote the locale-matching remote voice
        # to the first `local_service: false` slot so `Google Deutsch [de-DE]` never
        # leaks as default on non-German profiles (#81).
        first_remote_idx = next((i for i, v in enumerate(voices) if is_local(v) is False), None)
        if first_remote_idx is not None and first_remote_idx > 0:
            remote_match_idx = find_match(lambda v: is_local(v) is False)
            if remote_match_idx is not None and remote_match_idx > first_remote_idx:
                picked_remote = voices.pop(remote_match_idx)
                voices.insert(first_remote_idx, picked_remote)
                changed = True

    if not changed and defaults_ok:
        return False

    for i, v in enumerate(voices):
        if isinstance(v, dict):
            v["is_default"] = (i == 0)
    return True


def resolve_auto_fields(
    cfg: dict,
    proxy: Optional[ParsedProxy],
    geo_lookup=None,
) -> Optional[GeoInfo]:
    """Apply the launcher's "auto" resolution. Returns the GeoInfo that
    actually fed the resolution (or None when lookup failed and fallback was
    used). When a proxy is bound and proxy geo fails, falls back to UTC / en-US
    — never falls back to a direct lookup or host timezone/locale."""
    want_tz   = cfg.get("timezone") == "auto"
    want_lang = (cfg.get("navigator") or {}).get("language") == "auto"
    geo_dict  = cfg.get("geolocation") or {}
    want_geo  = isinstance(geo_dict, dict) and geo_dict.get("mode") == "auto"
    if not (want_tz or want_lang or want_geo):
        align_speech_default_voice(cfg)
        return None

    lookup = geo_lookup or geo_check_via
    geo: Optional[GeoInfo] = None
    if proxy is not None:
        try:
            geo = lookup(proxy)
        except Exception:
            geo = None
    else:
        try:
            geo = lookup(None)
        except Exception:
            geo = None

    if geo is not None:
        # Timezone: always from API. If the provider didn't return one
        # (some IPs / providers lack it), fall back to the country-code
        # table — NOT the host TZ (would leak the launcher's real zone).
        resolved_tz = geo.timezone or _country_to_timezone(geo.country_code)
        resolved_locale = _country_to_locale(geo.country_code)
        has_coords = not (geo.latitude == 0.0 and geo.longitude == 0.0)
        lat = geo.latitude if has_coords else None
        lng = geo.longitude if has_coords else None
    elif proxy is not None:
        # A profile behind a proxy must never fall back to this computer's clock or IP.
        resolved_tz = "UTC"
        resolved_locale = "en-US"
        lat = lng = None
    else:
        resolved_tz = _host_timezone() or "UTC"
        resolved_locale = _host_locale()
        lat = lng = None

    if want_tz:
        cfg["timezone"] = resolved_tz

    if want_lang:
        # Chrome's own list for that language, not a fixed English tail (#214).
        languages = chrome_languages(resolved_locale)
        accept = accept_language_header(languages)
        nav = cfg.setdefault("navigator", {})
        nav["language"] = resolved_locale
        nav["accept_language"] = accept
        nav["languages"] = languages
        # Always overwrite — matches launch.rs (even hardcoded values are replaced).
        cfg["icu_locale"] = resolved_locale

    align_speech_default_voice(cfg)

    if want_geo:
        if lat is not None and lng is not None:
            cfg["geolocation"] = {
                "mode": "manual",
                "latitude": lat,
                "longitude": lng,
                "accuracy": 50.0,
            }
        else:
            cfg.pop("geolocation", None)

    return geo
