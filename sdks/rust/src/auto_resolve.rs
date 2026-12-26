//! Resolve `"auto"` sentinels in a profile config — port of
//! `resolve_auto_fields` in the launcher. Reads live geo (through the bound
//! proxy when present, direct otherwise), falls back to host TZ/locale, then
//! writes concrete timezone / navigator.language / accept_language /
//! languages / icu_locale / geolocation values.

use serde_json::{json, Value};

use crate::geo::{geo_check_via, GeoInfo};
use crate::languages::{accept_language_header, chrome_languages};
use crate::proxy::ParsedProxy;

/// The language a Chrome in that country shows, as the launcher's table. Hispanic America
/// is es-419: Chrome has no es-MX/es-PE pack (#214).
fn country_to_locale(cc: &str) -> &'static str {
    match cc.to_ascii_uppercase().as_str() {
        "US" => "en-US", "GB" | "UK" => "en-GB", "CA" => "en-CA", "AU" => "en-AU",
        "NZ" => "en-NZ", "IE" => "en-IE", "ZA" => "en-ZA", "IN" => "en-IN",
        "DE" | "LI" => "de-DE", "AT" => "de-AT", "CH" => "de-CH",
        "FR" | "MC" => "fr-FR", "BE" => "fr-BE",
        "ES" => "es-ES",
        "MX" | "AR" | "CO" | "CL" | "PE" | "VE" | "EC" | "BO" | "PY" | "UY" | "CR" | "PA" | "DO"
        | "GT" | "HN" | "SV" | "NI" | "PR" | "CU" => "es-419",
        "IT" | "SM" => "it-IT", "NL" => "nl-NL", "PL" => "pl-PL",
        "BR" => "pt-BR", "PT" | "AO" | "MZ" => "pt-PT",
        "RO" | "MD" => "ro-RO", "RU" => "ru-RU", "BY" => "be-BY", "UA" => "uk-UA",
        "TR" => "tr-TR", "GR" | "CY" => "el-GR",
        "CZ" => "cs-CZ", "SK" => "sk-SK", "HU" => "hu-HU",
        "SE" => "sv-SE", "FI" => "fi-FI", "NO" => "nb-NO", "DK" => "da-DK",
        "EE" => "et-EE", "LV" => "lv-LV", "LT" => "lt",
        "BG" => "bg-BG", "HR" => "hr-HR", "SI" => "sl-SI", "RS" => "sr-RS",
        "IL" => "he-IL",
        // Chrome has one Arabic pack, "ar", and no regional Arabic in its language list.
        "SA" | "AE" | "EG" | "IQ" | "JO" | "KW" | "QA" | "BH" | "OM" | "YE" | "LY" | "SY" | "SD" | "PS" => "ar",
        "IR" => "fa",
        "ID" => "id-ID", "MY" => "ms-MY", "PH" => "fil-PH", "VN" => "vi-VN", "TH" => "th-TH",
        "CN" => "zh-CN", "HK" => "zh-HK", "TW" => "zh-TW",
        "JP" => "ja-JP", "KR" => "ko-KR",
        _ => "en-US",
    }
}

fn country_to_timezone(cc: &str) -> &'static str {
    match cc.to_ascii_uppercase().as_str() {
        "US" => "America/New_York", "CA" => "America/Toronto",
        "GB" | "UK" => "Europe/London",
        "DE" => "Europe/Berlin", "FR" => "Europe/Paris", "ES" => "Europe/Madrid",
        "IT" => "Europe/Rome", "NL" => "Europe/Amsterdam", "PL" => "Europe/Warsaw",
        "PT" => "Europe/Lisbon", "RO" => "Europe/Bucharest", "RU" => "Europe/Moscow",
        "UA" => "Europe/Kyiv", "TR" => "Europe/Istanbul", "GR" => "Europe/Athens",
        "CZ" => "Europe/Prague", "HU" => "Europe/Budapest",
        "SE" => "Europe/Stockholm", "FI" => "Europe/Helsinki",
        "NO" => "Europe/Oslo", "DK" => "Europe/Copenhagen",
        "CH" => "Europe/Zurich", "AT" => "Europe/Vienna",
        "BR" => "America/Sao_Paulo", "AR" => "America/Argentina/Buenos_Aires",
        "MX" => "America/Mexico_City",
        "AU" => "Australia/Sydney", "NZ" => "Pacific/Auckland",
        "IN" => "Asia/Kolkata", "ID" => "Asia/Jakarta", "MY" => "Asia/Kuala_Lumpur",
        "SG" => "Asia/Singapore", "TH" => "Asia/Bangkok", "VN" => "Asia/Ho_Chi_Minh",
        "CN" => "Asia/Shanghai", "HK" => "Asia/Hong_Kong", "TW" => "Asia/Taipei",
        "JP" => "Asia/Tokyo", "KR" => "Asia/Seoul",
        "IL" => "Asia/Jerusalem", "SA" => "Asia/Riyadh", "AE" => "Asia/Dubai",
        // Every country country_to_locale names has a zone here, so none starts on UTC.
        "IE" => "Europe/Dublin", "ZA" => "Africa/Johannesburg", "LI" => "Europe/Vaduz",
        "MC" => "Europe/Monaco", "BE" => "Europe/Brussels", "SM" => "Europe/San_Marino",
        "SK" => "Europe/Bratislava", "MD" => "Europe/Chisinau", "BY" => "Europe/Minsk",
        "CY" => "Asia/Nicosia", "EE" => "Europe/Tallinn", "LV" => "Europe/Riga",
        "LT" => "Europe/Vilnius", "BG" => "Europe/Sofia", "HR" => "Europe/Zagreb",
        "SI" => "Europe/Ljubljana", "RS" => "Europe/Belgrade", "CO" => "America/Bogota",
        "CL" => "America/Santiago", "PE" => "America/Lima", "VE" => "America/Caracas",
        "EC" => "America/Guayaquil", "BO" => "America/La_Paz", "PY" => "America/Asuncion",
        "UY" => "America/Montevideo", "CR" => "America/Costa_Rica", "PA" => "America/Panama",
        "DO" => "America/Santo_Domingo", "GT" => "America/Guatemala", "HN" => "America/Tegucigalpa",
        "SV" => "America/El_Salvador", "NI" => "America/Managua", "PR" => "America/Puerto_Rico",
        "CU" => "America/Havana", "AO" => "Africa/Luanda", "MZ" => "Africa/Maputo",
        "EG" => "Africa/Cairo", "IQ" => "Asia/Baghdad", "JO" => "Asia/Amman",
        "KW" => "Asia/Kuwait", "QA" => "Asia/Qatar", "BH" => "Asia/Bahrain",
        "OM" => "Asia/Muscat", "YE" => "Asia/Aden", "LY" => "Africa/Tripoli",
        "SY" => "Asia/Damascus", "SD" => "Africa/Khartoum", "PS" => "Asia/Hebron",
        "IR" => "Asia/Tehran", "PH" => "Asia/Manila",
        _ => "UTC",
    }
}

/// True when the config still carries any unresolved `"auto"` sentinel.
pub fn has_auto_fields(cfg: &Value) -> bool {
    if cfg.get("timezone").and_then(|v| v.as_str()) == Some("auto") {
        return true;
    }
    if cfg
        .get("navigator")
        .and_then(|n| n.get("language"))
        .and_then(|v| v.as_str())
        == Some("auto")
    {
        return true;
    }
    if cfg
        .get("geolocation")
        .and_then(|g| g.get("mode"))
        .and_then(|v| v.as_str())
        == Some("auto")
    {
        return true;
    }
    false
}

/// Map a Windows `TimeZoneKeyName` (e.g. `"SE Asia Standard Time"`) to its
/// Unicode CLDR IANA timezone (e.g. `"Asia/Bangkok"` or `"Asia/Ho_Chi_Minh"`).
pub fn windows_tz_to_iana(win_tz: &str, country: Option<&str>) -> Option<&'static str> {
    let key = win_tz.trim();
    if key.is_empty() {
        return None;
    }
    if let Some(cc) = country.map(|c| c.trim().to_ascii_uppercase()) {
        if let Some(hit) = match (key, cc.as_str()) {
            ("SE Asia Standard Time", "VN") => Some("Asia/Ho_Chi_Minh"),
            ("SE Asia Standard Time", "ID") => Some("Asia/Jakarta"),
            ("SE Asia Standard Time", "KH") => Some("Asia/Phnom_Penh"),
            ("SE Asia Standard Time", "LA") => Some("Asia/Vientiane"),
            ("China Standard Time", "HK") => Some("Asia/Hong_Kong"),
            ("China Standard Time", "MO") => Some("Asia/Macau"),
            ("Singapore Standard Time", "MY") => Some("Asia/Kuala_Lumpur"),
            ("Singapore Standard Time", "PH") => Some("Asia/Manila"),
            ("Eastern Standard Time", "CA") => Some("America/Toronto"),
            ("Pacific Standard Time", "CA") => Some("America/Vancouver"),
            ("Central Standard Time", "CA") => Some("America/Winnipeg"),
            ("Mountain Standard Time", "CA") => Some("America/Edmonton"),
            ("W. Europe Standard Time", "NL") => Some("Europe/Amsterdam"),
            ("W. Europe Standard Time", "AT") => Some("Europe/Vienna"),
            ("W. Europe Standard Time", "CH") => Some("Europe/Zurich"),
            ("W. Europe Standard Time", "IT") => Some("Europe/Rome"),
            ("W. Europe Standard Time", "SE") => Some("Europe/Stockholm"),
            ("W. Europe Standard Time", "NO") => Some("Europe/Oslo"),
            ("Romance Standard Time", "ES") => Some("Europe/Madrid"),
            ("Romance Standard Time", "BE") => Some("Europe/Brussels"),
            ("Romance Standard Time", "DK") => Some("Europe/Copenhagen"),
            ("Central Europe Standard Time", "CZ") => Some("Europe/Prague"),
            ("Central Europe Standard Time", "SK") => Some("Europe/Bratislava"),
            ("Central Europe Standard Time", "RS") => Some("Europe/Belgrade"),
            ("Central Europe Standard Time", "SI") => Some("Europe/Ljubljana"),
            ("Central Europe Standard Time", "HR") => Some("Europe/Zagreb"),
            ("FLE Standard Time", "FI") => Some("Europe/Helsinki"),
            ("FLE Standard Time", "BG") => Some("Europe/Sofia"),
            ("FLE Standard Time", "EE") => Some("Europe/Tallinn"),
            ("FLE Standard Time", "LV") => Some("Europe/Riga"),
            ("FLE Standard Time", "LT") => Some("Europe/Vilnius"),
            ("GTB Standard Time", "GR") => Some("Europe/Athens"),
            ("GMT Standard Time", "PT") => Some("Europe/Lisbon"),
            ("GMT Standard Time", "IE") => Some("Europe/Dublin"),
            _ => None,
        } {
            return Some(hit);
        }
    }
    Some(match key {
        "AUS Central Standard Time" => "Australia/Darwin",
        "AUS Eastern Standard Time" => "Australia/Sydney",
        "Afghanistan Standard Time" => "Asia/Kabul",
        "Alaskan Standard Time" => "America/Anchorage",
        "Aleutian Standard Time" => "America/Adak",
        "Altai Standard Time" => "Asia/Barnaul",
        "Arab Standard Time" => "Asia/Riyadh",
        "Arabian Standard Time" => "Asia/Dubai",
        "Arabic Standard Time" => "Asia/Baghdad",
        "Argentina Standard Time" => "America/Argentina/Buenos_Aires",
        "Astrakhan Standard Time" => "Europe/Astrakhan",
        "Atlantic Standard Time" => "America/Halifax",
        "Aus Central W. Standard Time" => "Australia/Eucla",
        "Azerbaijan Standard Time" => "Asia/Baku",
        "Azores Standard Time" => "Atlantic/Azores",
        "Bahia Standard Time" => "America/Bahia",
        "Bangladesh Standard Time" => "Asia/Dhaka",
        "Belarus Standard Time" => "Europe/Minsk",
        "Bougainville Standard Time" => "Pacific/Bougainville",
        "Canada Central Standard Time" => "America/Regina",
        "Cape Verde Standard Time" => "Atlantic/Cape_Verde",
        "Caucasus Standard Time" => "Asia/Yerevan",
        "Cen. Australia Standard Time" => "Australia/Adelaide",
        "Central America Standard Time" => "America/Guatemala",
        "Central Asia Standard Time" => "Asia/Bishkek",
        "Central Brazilian Standard Time" => "America/Cuiaba",
        "Central Europe Standard Time" => "Europe/Budapest",
        "Central European Standard Time" => "Europe/Warsaw",
        "Central Pacific Standard Time" => "Pacific/Guadalcanal",
        "Central Standard Time" => "America/Chicago",
        "Central Standard Time (Mexico)" => "America/Mexico_City",
        "Chatham Islands Standard Time" => "Pacific/Chatham",
        "China Standard Time" => "Asia/Shanghai",
        "Cuba Standard Time" => "America/Havana",
        "Dateline Standard Time" => "Etc/GMT+12",
        "E. Africa Standard Time" => "Africa/Nairobi",
        "E. Australia Standard Time" => "Australia/Brisbane",
        "E. Europe Standard Time" => "Europe/Chisinau",
        "E. South America Standard Time" => "America/Sao_Paulo",
        "Easter Island Standard Time" => "Pacific/Easter",
        "Eastern Standard Time" => "America/New_York",
        "Eastern Standard Time (Mexico)" => "America/Cancun",
        "Egypt Standard Time" => "Africa/Cairo",
        "Ekaterinburg Standard Time" => "Asia/Yekaterinburg",
        "FLE Standard Time" => "Europe/Kyiv",
        "Fiji Standard Time" => "Pacific/Fiji",
        "GMT Standard Time" => "Europe/London",
        "GTB Standard Time" => "Europe/Bucharest",
        "Georgian Standard Time" => "Asia/Tbilisi",
        "Greenland Standard Time" => "America/Nuuk",
        "Greenwich Standard Time" => "Atlantic/Reykjavik",
        "Haiti Standard Time" => "America/Port-au-Prince",
        "Hawaiian Standard Time" => "Pacific/Honolulu",
        "India Standard Time" => "Asia/Kolkata",
        "Iran Standard Time" => "Asia/Tehran",
        "Israel Standard Time" => "Asia/Jerusalem",
        "Jordan Standard Time" => "Asia/Amman",
        "Kaliningrad Standard Time" => "Europe/Kaliningrad",
        "Korea Standard Time" => "Asia/Seoul",
        "Libya Standard Time" => "Africa/Tripoli",
        "Line Islands Standard Time" => "Pacific/Kiritimati",
        "Lord Howe Standard Time" => "Australia/Lord_Howe",
        "Magadan Standard Time" => "Asia/Magadan",
        "Magallanes Standard Time" => "America/Punta_Arenas",
        "Marquesas Standard Time" => "Pacific/Marquesas",
        "Mauritius Standard Time" => "Indian/Mauritius",
        "Middle East Standard Time" => "Asia/Beirut",
        "Montevideo Standard Time" => "America/Montevideo",
        "Morocco Standard Time" => "Africa/Casablanca",
        "Mountain Standard Time" => "America/Denver",
        "Mountain Standard Time (Mexico)" => "America/Mazatlan",
        "Myanmar Standard Time" => "Asia/Yangon",
        "N. Central Asia Standard Time" => "Asia/Novosibirsk",
        "Namibia Standard Time" => "Africa/Windhoek",
        "Nepal Standard Time" => "Asia/Kathmandu",
        "New Zealand Standard Time" => "Pacific/Auckland",
        "Newfoundland Standard Time" => "America/St_Johns",
        "Norfolk Standard Time" => "Pacific/Norfolk",
        "North Asia East Standard Time" => "Asia/Irkutsk",
        "North Asia Standard Time" => "Asia/Krasnoyarsk",
        "North Korea Standard Time" => "Asia/Pyongyang",
        "Omsk Standard Time" => "Asia/Omsk",
        "Pacific SA Standard Time" => "America/Santiago",
        "Pacific Standard Time" => "America/Los_Angeles",
        "Pacific Standard Time (Mexico)" => "America/Tijuana",
        "Pakistan Standard Time" => "Asia/Karachi",
        "Paraguay Standard Time" => "America/Asuncion",
        "Qyzylorda Standard Time" => "Asia/Qyzylorda",
        "Romance Standard Time" => "Europe/Paris",
        "Russia Time Zone 10" => "Asia/Srednekolymsk",
        "Russia Time Zone 11" => "Asia/Kamchatka",
        "Russia Time Zone 3" => "Europe/Samara",
        "Russian Standard Time" => "Europe/Moscow",
        "SA Eastern Standard Time" => "America/Cayenne",
        "SA Pacific Standard Time" => "America/Bogota",
        "SA Western Standard Time" => "America/La_Paz",
        "SE Asia Standard Time" => "Asia/Bangkok",
        "Saint Pierre Standard Time" => "America/Miquelon",
        "Sakhalin Standard Time" => "Asia/Sakhalin",
        "Samoa Standard Time" => "Pacific/Apia",
        "Sao Tome Standard Time" => "Africa/Sao_Tome",
        "Saratov Standard Time" => "Europe/Saratov",
        "Singapore Standard Time" => "Asia/Singapore",
        "South Africa Standard Time" => "Africa/Johannesburg",
        "South Sudan Standard Time" => "Africa/Juba",
        "Sri Lanka Standard Time" => "Asia/Colombo",
        "Sudan Standard Time" => "Africa/Khartoum",
        "Syria Standard Time" => "Asia/Damascus",
        "Taipei Standard Time" => "Asia/Taipei",
        "Tasmania Standard Time" => "Australia/Hobart",
        "Tocantins Standard Time" => "America/Araguaina",
        "Tokyo Standard Time" => "Asia/Tokyo",
        "Tomsk Standard Time" => "Asia/Tomsk",
        "Tonga Standard Time" => "Pacific/Tongatapu",
        "Transbaikal Standard Time" => "Asia/Chita",
        "Turkey Standard Time" => "Europe/Istanbul",
        "Turks And Caicos Standard Time" => "America/Grand_Turk",
        "US Eastern Standard Time" => "America/Indiana/Indianapolis",
        "US Mountain Standard Time" => "America/Phoenix",
        "UTC" => "UTC",
        "UTC+12" => "Etc/GMT-12",
        "UTC+13" => "Etc/GMT-13",
        "UTC-02" => "Etc/GMT+2",
        "UTC-08" => "Etc/GMT+8",
        "UTC-09" => "Etc/GMT+9",
        "UTC-11" => "Etc/GMT+11",
        "Ulaanbaatar Standard Time" => "Asia/Ulaanbaatar",
        "Venezuela Standard Time" => "America/Caracas",
        "Vladivostok Standard Time" => "Asia/Vladivostok",
        "Volgograd Standard Time" => "Europe/Volgograd",
        "W. Australia Standard Time" => "Australia/Perth",
        "W. Central Africa Standard Time" => "Africa/Lagos",
        "W. Europe Standard Time" => "Europe/Berlin",
        "W. Mongolia Standard Time" => "Asia/Hovd",
        "West Asia Standard Time" => "Asia/Tashkent",
        "West Bank Standard Time" => "Asia/Hebron",
        "West Pacific Standard Time" => "Pacific/Port_Moresby",
        "Yakutsk Standard Time" => "Asia/Yakutsk",
        "Yukon Standard Time" => "America/Whitehorse",
        _ => return None,
    })
}

#[cfg(windows)]
fn windows_host_timezone() -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
    };
    let read_sz = |root: HKEY, subkey: &str, value: &str| -> Option<String> {
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let k = wide(subkey);
        let v = wide(value);
        let mut buf = [0u16; 128];
        let mut size = std::mem::size_of_val(&buf) as u32;
        // SAFETY: NUL-terminated UTF-16 key/value names and a writable buffer whose byte size is passed.
        let rc = unsafe {
            RegGetValueW(
                root,
                k.as_ptr(),
                v.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if rc != 0 {
            return None;
        }
        let n = (size as usize / 2).min(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    let tz_key = read_sz(
        HKEY_LOCAL_MACHINE,
        "SYSTEM\\CurrentControlSet\\Control\\TimeZoneInformation",
        "TimeZoneKeyName",
    )?;
    let country = read_sz(
        HKEY_CURRENT_USER,
        "Control Panel\\International\\Geo",
        "Name",
    );
    windows_tz_to_iana(&tz_key, country.as_deref()).map(String::from)
}

#[cfg(not(windows))]
fn windows_host_timezone() -> Option<String> {
    None
}

fn host_timezone() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim().to_string();
        if crate::browser::valid_iana_timezone(&tz) {
            return Some(tz);
        }
    }
    if let Ok(target) = std::fs::read_link("/etc/localtime") {
        let target = target.to_string_lossy();
        for prefix in ["/usr/share/zoneinfo/", "/var/db/timezone/zoneinfo/"] {
            if let Some(i) = target.find(prefix) {
                let candidate = target[i + prefix.len()..].trim();
                if crate::browser::valid_iana_timezone(candidate) {
                    return Some(candidate.to_string());
                }
            }
        }
    }
    if let Ok(etc_tz) = std::fs::read_to_string("/etc/timezone") {
        let candidate = etc_tz.trim();
        if crate::browser::valid_iana_timezone(candidate) {
            return Some(candidate.to_string());
        }
    }
    windows_host_timezone().filter(|tz| crate::browser::valid_iana_timezone(tz))
}

/// Extract BCP-47 locale using POSIX precedence (`LC_ALL` > `LC_MESSAGES` > `LANG`),
/// stripping `.charset` and `@modifier` (e.g. `"sr_RS@latin"` -> `"sr-RS"`).
pub fn host_locale_from(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(v) = get(key) {
            let before_dot = v.split('.').next().unwrap_or("");
            let before_at = before_dot.split('@').next().unwrap_or("");
            let stripped = before_at.trim().replace('_', "-");
            if stripped.contains('-') {
                return Some(stripped);
            }
        }
    }
    None
}

fn host_locale() -> String {
    host_locale_from(|k| std::env::var(k).ok()).unwrap_or_else(|| "en-US".to_string())
}

fn norm_bcp47(tag: &str) -> String {
    let base = tag
        .trim()
        .split('#')
        .next()
        .unwrap_or("")
        .trim_end_matches(['_', '-']);
    let normalized = base.replace('_', "-").to_ascii_lowercase();
    let mut parts = normalized.split('-').filter(|p| !p.is_empty());
    let Some(first) = parts.next() else {
        return String::new();
    };
    let mapped = match first {
        "iw" => "he",
        "in" => "id",
        "tl" => "fil",
        other => other,
    };
    let rest: Vec<&str> = parts.collect();
    if rest.is_empty() {
        mapped.to_string()
    } else {
        format!("{mapped}-{}", rest.join("-"))
    }
}

fn primary_language(tag: &str) -> String {
    norm_bcp47(tag).split('-').next().unwrap_or("").to_string()
}

/// Full 60-entry Android Google TTS voice catalog matching `ANDROID_TTS_VOICES`
/// in `src-tauri/src/launch.rs` (prevents ShardX's engine from synthesizing its
/// alphabetical fallback table starting with `as_IN`). `en-US` leads `en-*` so
/// primary-language and fallback matches pick `en-US`.
pub const ANDROID_TTS_VOICES: &[(&str, &str)] = &[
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
];

fn seed_android_voices() -> Vec<Value> {
    ANDROID_TTS_VOICES
        .iter()
        .map(|&(name, lang)| {
            json!({
                "name": name,
                "lang": lang,
                "local_service": true,
                "is_default": false,
            })
        })
        .collect()
}

fn claims_android_or_mobile(cfg: &Value) -> bool {
    if crate::profile::config_claims_mobile(cfg) {
        return true;
    }
    cfg.pointer("/navigator/platform")
        .and_then(|v| v.as_str())
        .is_some_and(|p| crate::randomize::normalize_platform(p) == "Android")
}

/// Canonical Chrome remote Google TTS voice order (`local_service: false`),
/// matching Chrome's network speech synthesis extension manifest (`Google Deutsch`
/// first, `Google US English` second, etc.). Normalized lowercase with regular spaces.
pub const CANONICAL_GOOGLE_REMOTE_VOICES: &[&str] = &[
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
];

fn canonical_google_remote_rank(v: &Value) -> usize {
    let Some(raw) = v.get("name").and_then(|n| n.as_str()) else {
        return CANONICAL_GOOGLE_REMOTE_VOICES.len();
    };
    let normalized = raw
        .replace('\u{00a0}', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    CANONICAL_GOOGLE_REMOTE_VOICES
        .iter()
        .position(|&entry| entry == normalized)
        .unwrap_or(CANONICAL_GOOGLE_REMOTE_VOICES.len())
}

/// Normalized OS name claimed by `cfg` (`"Windows" | "macOS" | "Linux" | "Android" | ""`).
pub fn profile_os_name(cfg: &Value) -> &'static str {
    if claims_android_or_mobile(cfg) {
        return "Android";
    }
    if let Some(p) = cfg
        .pointer("/navigator/platform")
        .and_then(|v| v.as_str())
        .map(crate::randomize::normalize_platform)
        .filter(|s| !s.is_empty())
    {
        return p;
    }
    if let Some(p) = cfg
        .pointer("/client_hints/platform")
        .and_then(|v| v.as_str())
        .map(crate::randomize::normalize_platform)
        .filter(|s| !s.is_empty())
    {
        return p;
    }
    if let Some(ua) = cfg.pointer("/navigator/user_agent").and_then(|v| v.as_str()) {
        let lower = ua.to_ascii_lowercase();
        if lower.contains("windows nt") {
            return "Windows";
        }
        if lower.contains("macintosh") {
            return "macOS";
        }
        if lower.contains("x11; linux") {
            return "Linux";
        }
    }
    ""
}

/// Align `speech.voices` with `navigator.language` using the current host OS.
/// See [`align_speech_default_voice_for_host`] for full same-OS vs cross-OS semantics.
pub fn align_speech_default_voice(cfg: &mut Value) -> bool {
    align_speech_default_voice_for_host(cfg, crate::host::host_os_name())
}

/// Align `speech.voices` with `navigator.language` for an explicit `host_os`:
/// - Reorders the matched voice to **index `0`** (ShardX `chrome.dll` ignores
///   JSON `is_default` and unconditionally sets `default = (index == 0)`) and
///   updates `is_default` (`true` at index 0, `false` on others).
/// - Precedence: exact case-insensitive BCP-47 -> primary language prefix ->
///   `en-US` -> any `en-*`.
/// - When `voices[0].local_service == true`:
///   - Same-OS (`profile_os == host_os`): keeps/restores canonical Chrome remote
///     Google voice order (`Google Deutsch` first, `Google US English` second, …)
///     among `local_service: false` voices (#110 Issue 4C).
///   - Cross-OS (`profile_os != host_os`): promotes the locale-matched remote
///     voice to the first `local_service: false` slot so hosts that drop
///     cross-OS local voices never fall back to `Google Deutsch` as default (#81).
/// - On Android / mobile profiles where `speech.voices` is absent or empty,
///   seeds the full 60-entry [`ANDROID_TTS_VOICES`] catalog and reorders the
///   matched locale to index `0` so the engine never falls back to `as_IN`.
pub fn align_speech_default_voice_for_host(cfg: &mut Value, host_os: &str) -> bool {
    let Some(locale) = cfg
        .pointer("/navigator/language")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .map(str::to_string)
    else {
        return false;
    };
    let target_norm = norm_bcp47(&locale);
    let target_primary = primary_language(&locale);
    if target_primary.is_empty() {
        return false;
    }

    let mut populated = false;
    let has_voices = cfg
        .pointer("/speech/voices")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty());

    if !has_voices {
        if !claims_android_or_mobile(cfg) {
            return false;
        }
        if !cfg.get("speech").is_some_and(|v| v.is_object()) {
            cfg["speech"] = json!({});
        }
        if let Some(speech) = cfg.get_mut("speech").and_then(|v| v.as_object_mut()) {
            speech.insert("voices".into(), Value::Array(seed_android_voices()));
            populated = true;
        } else {
            return false;
        }
    }

    let profile_os = profile_os_name(cfg);
    let norm_host_os = crate::randomize::normalize_platform(host_os);
    let same_os_desktop = !claims_android_or_mobile(cfg)
        && !profile_os.is_empty()
        && !norm_host_os.is_empty()
        && profile_os == norm_host_os;

    let Some(voices) = cfg.pointer_mut("/speech/voices").and_then(|v| v.as_array_mut()) else {
        return populated;
    };
    if voices.is_empty() {
        return populated;
    }
    fn voice_lang(v: &Value) -> &str {
        v.get("lang").and_then(|l| l.as_str()).unwrap_or("")
    }
    fn is_local(v: &Value) -> Option<bool> {
        v.get("local_service").and_then(|b| b.as_bool())
    }
    let find_match = |voices: &[Value], pred: &dyn Fn(&Value) -> bool| -> Option<usize> {
        voices
            .iter()
            .position(|v| pred(v) && norm_bcp47(voice_lang(v)) == target_norm)
            .or_else(|| {
                voices
                    .iter()
                    .position(|v| pred(v) && primary_language(voice_lang(v)) == target_primary)
            })
            .or_else(|| {
                voices
                    .iter()
                    .position(|v| pred(v) && norm_bcp47(voice_lang(v)) == "en-us")
            })
            .or_else(|| {
                voices
                    .iter()
                    .position(|v| pred(v) && primary_language(voice_lang(v)) == "en")
            })
    };

    let has_local = voices.iter().any(|v| is_local(v) == Some(true));
    let target_idx = if same_os_desktop && has_local {
        find_match(voices, &|v| is_local(v) == Some(true))
            .or_else(|| voices.iter().position(|v| is_local(v) == Some(true)))
    } else {
        find_match(voices, &|_| true)
    };
    let Some(target_idx) = target_idx else {
        return populated;
    };

    let mut changed = populated;
    let defaults_ok = voices[0].get("is_default").and_then(|d| d.as_bool()) == Some(true)
        && voices[1..]
            .iter()
            .all(|v| v.get("is_default").and_then(|d| d.as_bool()) != Some(true));

    if target_idx != 0 {
        let picked = voices.remove(target_idx);
        voices.insert(0, picked);
        changed = true;
    }

    if same_os_desktop {
        // Same-OS desktop profiles preserve local voices natively; unconditionally
        // keep/restore canonical Chrome remote Google voice order (`Google Deutsch`
        // first, `Google US English` second, ...) among `local_service: false`
        // voices at `i > 0` (#110 Issue 4C).
        let remote_indices: Vec<usize> = voices
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(i, v)| (is_local(v) == Some(false)).then_some(i))
            .collect();
        if remote_indices.len() > 1 {
            let mut order: Vec<(usize, usize)> = remote_indices
                .iter()
                .enumerate()
                .map(|(pos, &idx)| (canonical_google_remote_rank(&voices[idx]), pos))
                .collect();
            order.sort_by_key(|&(rank, pos)| (rank, pos));
            if order.iter().enumerate().any(|(i, &(_, pos))| i != pos) {
                let mut taken: Vec<Value> = remote_indices
                    .iter()
                    .map(|&idx| std::mem::take(&mut voices[idx]))
                    .collect();
                for (slot, &(_, orig_pos)) in remote_indices.iter().zip(order.iter()) {
                    voices[*slot] = std::mem::take(&mut taken[orig_pos]);
                }
                changed = true;
            }
        }
    } else if is_local(&voices[0]) == Some(true) {
        if let Some(first_remote_idx) = voices.iter().position(|v| is_local(v) == Some(false)) {
            // On cross-OS profiles (e.g. macOS on Windows hosts), ShardX hides/drops
            // `local_service: true` voices and assigns `default = (index == 0)` to the
            // first `local_service: false` voice. Promote the locale-matching remote voice
            // to the first `local_service: false` slot so `Google Deutsch [de-DE]` never
            // leaks as default on non-German profiles (#81).
            if first_remote_idx > 0 {
                if let Some(remote_match_idx) = find_match(voices, &|v| is_local(v) == Some(false)) {
                    if remote_match_idx > first_remote_idx {
                        let picked_remote = voices.remove(remote_match_idx);
                        voices.insert(first_remote_idx, picked_remote);
                        changed = true;
                    }
                }
            }
        }
    }

    if !changed && defaults_ok {
        return false;
    }

    for (i, v) in voices.iter_mut().enumerate() {
        if let Some(obj) = v.as_object_mut() {
            obj.insert("is_default".into(), Value::Bool(i == 0));
        }
    }
    true
}

/// Apply the launcher's "auto" resolution. Returns the `GeoInfo` that fed it,
/// or `None` when geo lookup failed and fallback was used (or there was nothing
/// to resolve). When a proxy is bound and proxy geo fails, falls back to
/// `"UTC"` / `"en-US"` — never leaks direct host IP or host TZ/locale.
pub async fn resolve_auto_fields(cfg: &mut Value, proxy: Option<&ParsedProxy>) -> Option<GeoInfo> {
    resolve_auto_fields_with(cfg, proxy, |p| async move {
        geo_check_via(p.as_ref(), "ip-api.com").await.ok()
    })
    .await
}

pub(crate) async fn resolve_auto_fields_with<F, Fut>(
    cfg: &mut Value,
    proxy: Option<&ParsedProxy>,
    mut lookup: F,
) -> Option<GeoInfo>
where
    F: FnMut(Option<ParsedProxy>) -> Fut,
    Fut: std::future::Future<Output = Option<GeoInfo>>,
{
    let want_tz = cfg.get("timezone").and_then(|v| v.as_str()) == Some("auto");
    let want_lang = cfg
        .get("navigator")
        .and_then(|n| n.get("language"))
        .and_then(|v| v.as_str())
        == Some("auto");
    let want_geo = cfg
        .get("geolocation")
        .and_then(|g| g.get("mode"))
        .and_then(|v| v.as_str())
        == Some("auto");
    if !want_tz && !want_lang && !want_geo {
        align_speech_default_voice(cfg);
        return None;
    }

    let geo: Option<GeoInfo> = match proxy {
        Some(p) => lookup(Some(p.clone())).await,
        None => lookup(None).await,
    };

    let (resolved_tz, resolved_locale, lat, lng) = match &geo {
        Some(g) => {
            let tz = if g.timezone.is_empty() {
                country_to_timezone(&g.country_code).to_string()
            } else {
                g.timezone.clone()
            };
            let loc = country_to_locale(&g.country_code).to_string();
            let has_coords = !(g.latitude == 0.0 && g.longitude == 0.0);
            let lat = if has_coords { Some(g.latitude) } else { None };
            let lng = if has_coords { Some(g.longitude) } else { None };
            (tz, loc, lat, lng)
        }
        None if proxy.is_some() => (
            // A profile behind a proxy must never fall back to this computer's clock or IP.
            "UTC".to_string(),
            "en-US".to_string(),
            None,
            None,
        ),
        None => (
            host_timezone().unwrap_or_else(|| "UTC".to_string()),
            host_locale(),
            None,
            None,
        ),
    };

    if want_tz {
        cfg["timezone"] = json!(resolved_tz);
    }

    if want_lang {
        // Chrome's own list for that language, not a fixed English tail (#214).
        let languages = chrome_languages(&resolved_locale);
        let accept = accept_language_header(&languages);
        if !cfg.get("navigator").map(|n| n.is_object()).unwrap_or(false) {
            cfg["navigator"] = json!({});
        }
        let nav = cfg["navigator"].as_object_mut().unwrap();
        nav.insert("language".into(), json!(resolved_locale));
        nav.insert("accept_language".into(), json!(accept));
        nav.insert("languages".into(), json!(languages));
        cfg["icu_locale"] = json!(resolved_locale);
    }

    align_speech_default_voice(cfg);

    if want_geo {
        match (lat, lng) {
            (Some(la), Some(lo)) => {
                cfg["geolocation"] = json!({
                    "mode": "manual",
                    "latitude": la,
                    "longitude": lo,
                    "accuracy": 50.0,
                });
            }
            _ => {
                if let Some(obj) = cfg.as_object_mut() {
                    obj.remove("geolocation");
                }
            }
        }
    }

    geo
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #214: a Peruvian IP came out en-US.
    #[test]
    fn hispanic_america_resolves_to_es_419_with_chromes_list() {
        for cc in ["PE", "MX", "AR", "CO", "CL", "VE", "EC", "BO", "PY", "UY", "CR", "PA", "DO", "GT", "HN",
                   "SV", "NI", "PR", "CU", "pe"] {
            assert_eq!(country_to_locale(cc), "es-419", "{cc}");
        }
        assert_eq!(country_to_locale("ES"), "es-ES");
        assert_eq!(country_to_locale("EE"), "et-EE");
        assert_eq!(country_to_locale("ZZ"), "en-US");
        let list = chrome_languages("es-419");
        assert_eq!(list, ["es-419", "es"]);
        assert_eq!(accept_language_header(&list), "es-419,es;q=0.9");
    }

    #[test]
    fn arabic_is_bare_ar_and_every_country_with_its_own_language_has_its_own_zone() {
        for cc in ["SA", "AE", "EG", "JO"] {
            assert_eq!(country_to_locale(cc), "ar", "{cc}");
        }
        for a in b'A'..=b'Z' {
            for b in b'A'..=b'Z' {
                let cc = String::from_utf8(vec![a, b]).unwrap();
                if country_to_locale(&cc) != "en-US" || cc == "US" {
                    assert_ne!(country_to_timezone(&cc), "UTC", "{cc}");
                }
            }
        }
        assert_eq!(country_to_timezone("PE"), "America/Lima");
    }

    #[tokio::test]
    async fn proxy_geo_failure_falls_back_to_utc_en_us_without_direct_lookup() {
        let proxy = crate::proxy::parse_proxy("http://127.0.0.1:9999").unwrap();
        let mut cfg = json!({
            "timezone": "auto",
            "icu_locale": "pl-PL",
            "navigator": { "language": "auto" },
            "geolocation": { "mode": "auto" }
        });
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let calls_ref = calls.clone();
        let geo = resolve_auto_fields_with(&mut cfg, Some(&proxy), move |p| {
            calls_ref.lock().unwrap().push(p.is_some());
            async { None }
        })
        .await;
        assert!(geo.is_none());
        assert_eq!(*calls.lock().unwrap(), vec![true], "must never call direct lookup");
        assert_eq!(cfg["timezone"], "UTC");
        assert_eq!(cfg["navigator"]["language"], "en-US");
        assert_eq!(cfg["icu_locale"], "en-US");
        assert!(cfg.get("geolocation").is_none());

        // Single-zero coordinate (prime meridian) is preserved.
        let mut eq = json!({ "timezone": "auto", "navigator": { "language": "auto" }, "geolocation": { "mode": "auto" } });
        resolve_auto_fields_with(&mut eq, Some(&proxy), |_| async {
            Some(GeoInfo {
                ip: "1.2.3.4".into(),
                country: "UK".into(),
                country_code: "GB".into(),
                region: String::new(),
                city: "London".into(),
                isp: String::new(),
                timezone: "Europe/London".into(),
                latitude: 51.5,
                longitude: 0.0,
                provider: "mock".into(),
            })
        })
        .await;
        assert_eq!(eq["geolocation"], json!({ "mode": "manual", "latitude": 51.5, "longitude": 0.0, "accuracy": 50.0 }));
    }

    #[cfg(windows)]
    #[test]
    fn windows_host_timezone_returns_valid_iana_zone() {
        let tz = host_timezone().expect("Windows host_timezone must resolve a valid IANA zone");
        assert!(crate::browser::valid_iana_timezone(&tz), "invalid IANA tz: {tz}");
        assert!(!tz.contains("Standard Time"), "must not leak raw Windows tz name: {tz}");
    }
}
