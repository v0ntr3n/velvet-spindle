//! Dhakal bigram/rollover keyboard timing model, per-session WPM persona,
//! word-boundary & Shift preparation pauses, key-chord planner, and Set-1 scancode lookup.
//!
//! Pure Rust, cross-platform, deterministic when seeded.

/// A logical key target: either a Unicode character or a DOM/WebDriver key name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum KeySpec {
    Char(char),
    Named(String),
}

/// One scheduled keyboard transition with relative `delay_ms` before dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyAction {
    pub key: KeySpec,
    pub is_up: bool,
    pub delay_ms: u64,
    pub scancode: u16,
    pub extended: bool,
}

/// Minimum and maximum human Dhakal key hold (dwell) duration in milliseconds.
pub const MIN_KEY_DWELL_MS: u64 = 45;
pub const MAX_KEY_DWELL_MS: u64 = 110;

/// Minimum and maximum chord modifier lead-in (last modifier down -> main key down).
pub const CHORD_MOD_LEAD_IN_MIN_MS: u64 = 18;
pub const CHORD_MOD_LEAD_IN_MAX_MS: u64 = 45;

/// Minimum and maximum chord modifier release trail-out (main key up -> first modifier up).
pub const CHORD_MOD_TRAIL_OUT_MIN_MS: u64 = 15;
pub const CHORD_MOD_TRAIL_OUT_MAX_MS: u64 = 38;

#[derive(Clone, Copy)]
struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0xD1B5_4A32_D192_ED03)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        let top53 = self.next_u64() >> 11;
        (top53 as f64) / ((1u64 << 53) as f64)
    }

    fn range_f64(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }

    fn range_u64(&mut self, lo: u64, hi: u64) -> u64 {
        if hi <= lo {
            return lo;
        }
        lo + (self.next_u64() % (hi - lo + 1))
    }

    fn chance(&mut self, pct: u64) -> bool {
        (self.next_u64() % 100) < pct
    }
}

/// Deterministic per-session WPM persona multiplier in `0.85..=1.18`.
///
/// Higher values represent a slightly faster typist (shorter IKI/dwell within
/// human Dhakal bounds); lower values represent a slightly more deliberate typist.
pub fn session_wpm_multiplier(seed: u64) -> f64 {
    let mut rng = SplitMix64::new(seed ^ 0x94D0_49BB_1331_11EB);
    rng.range_f64(0.85, 1.18).clamp(0.85, 1.18)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hand {
    Left,
    Right,
    Thumb,
    Punct,
}

fn classify_char(ch: char) -> Hand {
    if ch == ' ' {
        return Hand::Thumb;
    }
    let lower = ch.to_ascii_lowercase();
    match lower {
        'q' | 'w' | 'e' | 'r' | 't' | 'a' | 's' | 'd' | 'f' | 'g' | 'z' | 'x' | 'c' | 'v' | 'b'
        | '1' | '2' | '3' | '4' | '5' | '`' | '~' | '!' | '@' | '#' | '$' | '%' => Hand::Left,
        'y' | 'u' | 'i' | 'o' | 'p' | 'h' | 'j' | 'k' | 'l' | 'n' | 'm' | '6' | '7' | '8' | '9'
        | '0' | '^' | '&' | '*' | '(' | ')' => Hand::Right,
        _ => Hand::Punct,
    }
}

fn is_word_boundary_trigger(prev: char, cur: char) -> bool {
    let prev_delim = matches!(
        prev,
        ' ' | '\n' | '\r' | '\t' | '.' | ',' | '!' | '?' | ';' | ':'
    );
    prev_delim && !cur.is_whitespace()
}

fn scale_ms(raw_ms: u64, wpm_mult: f64, lo: u64, hi: u64) -> u64 {
    ((raw_ms as f64) / wpm_mult).round().clamp(lo as f64, hi as f64) as u64
}

/// Normalize modifier aliases (`ctrl`, `control`, `shift`, `alt`, `meta`, `win`, `super`, `cmd`, `accel`).
pub fn normalize_modifier_name(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "control" | "ctrl" | "leftcontrol" | "lcontrol" | "controlleft" => Some("Control"),
        "rightcontrol" | "rcontrol" | "rctrl" | "controlright" => Some("ControlRight"),
        "shift" | "leftshift" | "lshift" | "shiftleft" => Some("Shift"),
        "rightshift" | "rshift" | "shiftright" => Some("ShiftRight"),
        "alt" | "option" | "leftalt" | "lalt" | "altleft" | "menu" => Some("Alt"),
        "rightalt" | "ralt" | "altright" | "altgraph" => Some("AltRight"),
        "meta" | "metaleft" | "win" | "lwin" | "windows" | "super" | "command" | "cmd" | "os" => {
            Some("Meta")
        }
        "metaright" | "rwin" => Some("MetaRight"),
        "accel" | "primary" => {
            if cfg!(target_os = "macos") {
                Some("Meta")
            } else {
                Some("Control")
            }
        }
        _ => None,
    }
}

/// Lookup US-QWERTY Set-1 hardware `(scancode, extended, needs_shift)` for a [`KeySpec`].
pub fn lookup_scancode(spec: &KeySpec) -> Option<(u16, bool, bool)> {
    match spec {
        KeySpec::Named(name) => lookup_named_scancode(name),
        KeySpec::Char(ch) => lookup_char_scancode(*ch),
    }
}

/// Lookup Set-1 `(scancode, extended, needs_shift)` for a DOM/WebDriver key name.
pub fn lookup_named_scancode(name: &str) -> Option<(u16, bool, bool)> {
    let trimmed = name.trim();
    if trimmed.chars().count() == 1 {
        if let Some(ch) = trimmed.chars().next() {
            return lookup_char_scancode(ch);
        }
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "escape" | "esc" => Some((0x01, false, false)),
        "backspace" | "bksp" => Some((0x0E, false, false)),
        "tab" => Some((0x0F, false, false)),
        "enter" | "return" => Some((0x1C, false, false)),
        "numpadenter" => Some((0x1C, true, false)),
        "control" | "ctrl" | "controlleft" => Some((0x1D, false, false)),
        "controlright" => Some((0x1D, true, false)),
        "shift" | "shiftleft" => Some((0x2A, false, false)),
        "shiftright" => Some((0x36, false, false)),
        "alt" | "altleft" => Some((0x38, false, false)),
        "altright" => Some((0x38, true, false)),
        "space" | "spacebar" => Some((0x39, false, false)),
        "capslock" => Some((0x3A, false, false)),
        "f1" => Some((0x3B, false, false)),
        "f2" => Some((0x3C, false, false)),
        "f3" => Some((0x3D, false, false)),
        "f4" => Some((0x3E, false, false)),
        "f5" => Some((0x3F, false, false)),
        "f6" => Some((0x40, false, false)),
        "f7" => Some((0x41, false, false)),
        "f8" => Some((0x42, false, false)),
        "f9" => Some((0x43, false, false)),
        "f10" => Some((0x44, false, false)),
        "f11" => Some((0x57, false, false)),
        "f12" => Some((0x58, false, false)),
        "home" => Some((0x47, true, false)),
        "arrowup" | "up" => Some((0x48, true, false)),
        "pageup" | "pgup" => Some((0x49, true, false)),
        "arrowleft" | "left" => Some((0x4B, true, false)),
        "arrowright" | "right" => Some((0x4D, true, false)),
        "end" => Some((0x4F, true, false)),
        "arrowdown" | "down" => Some((0x50, true, false)),
        "pagedown" | "pgdn" => Some((0x51, true, false)),
        "insert" | "ins" => Some((0x52, true, false)),
        "delete" | "del" => Some((0x53, true, false)),
        "meta" | "metaleft" | "os" | "win" | "super" | "command" | "cmd" => Some((0x5B, true, false)),
        "metaright" => Some((0x5C, true, false)),
        "contextmenu" => Some((0x5D, true, false)),
        "accel" => {
            if cfg!(target_os = "macos") {
                Some((0x5B, true, false))
            } else {
                Some((0x1D, false, false))
            }
        }
        _ => None,
    }
}

/// Lookup US-QWERTY Set-1 `(scancode, extended, needs_shift)` for a single character.
pub fn lookup_char_scancode(ch: char) -> Option<(u16, bool, bool)> {
    let entry = match ch {
        '\n' | '\r' => (0x1C, false, false),
        '\t' => (0x0F, false, false),
        ' ' => (0x39, false, false),
        '1' => (0x02, false, false),
        '!' => (0x02, false, true),
        '2' => (0x03, false, false),
        '@' => (0x03, false, true),
        '3' => (0x04, false, false),
        '#' => (0x04, false, true),
        '4' => (0x05, false, false),
        '$' => (0x05, false, true),
        '5' => (0x06, false, false),
        '%' => (0x06, false, true),
        '6' => (0x07, false, false),
        '^' => (0x07, false, true),
        '7' => (0x08, false, false),
        '&' => (0x08, false, true),
        '8' => (0x09, false, false),
        '*' => (0x09, false, true),
        '9' => (0x0A, false, false),
        '(' => (0x0A, false, true),
        '0' => (0x0B, false, false),
        ')' => (0x0B, false, true),
        '-' => (0x0C, false, false),
        '_' => (0x0C, false, true),
        '=' => (0x0D, false, false),
        '+' => (0x0D, false, true),
        'q' => (0x10, false, false),
        'Q' => (0x10, false, true),
        'w' => (0x11, false, false),
        'W' => (0x11, false, true),
        'e' => (0x12, false, false),
        'E' => (0x12, false, true),
        'r' => (0x13, false, false),
        'R' => (0x13, false, true),
        't' => (0x14, false, false),
        'T' => (0x14, false, true),
        'y' => (0x15, false, false),
        'Y' => (0x15, false, true),
        'u' => (0x16, false, false),
        'U' => (0x16, false, true),
        'i' => (0x17, false, false),
        'I' => (0x17, false, true),
        'o' => (0x18, false, false),
        'O' => (0x18, false, true),
        'p' => (0x19, false, false),
        'P' => (0x19, false, true),
        '[' => (0x1A, false, false),
        '{' => (0x1A, false, true),
        ']' => (0x1B, false, false),
        '}' => (0x1B, false, true),
        'a' => (0x1E, false, false),
        'A' => (0x1E, false, true),
        's' => (0x1F, false, false),
        'S' => (0x1F, false, true),
        'd' => (0x20, false, false),
        'D' => (0x20, false, true),
        'f' => (0x21, false, false),
        'F' => (0x21, false, true),
        'g' => (0x22, false, false),
        'G' => (0x22, false, true),
        'h' => (0x23, false, false),
        'H' => (0x23, false, true),
        'j' => (0x24, false, false),
        'J' => (0x24, false, true),
        'k' => (0x25, false, false),
        'K' => (0x25, false, true),
        'l' => (0x26, false, false),
        'L' => (0x26, false, true),
        ';' => (0x27, false, false),
        ':' => (0x27, false, true),
        '\'' => (0x28, false, false),
        '"' => (0x28, false, true),
        '`' => (0x29, false, false),
        '~' => (0x29, false, true),
        '\\' => (0x2B, false, false),
        '|' => (0x2B, false, true),
        'z' => (0x2C, false, false),
        'Z' => (0x2C, false, true),
        'x' => (0x2D, false, false),
        'X' => (0x2D, false, true),
        'c' => (0x2E, false, false),
        'C' => (0x2E, false, true),
        'v' => (0x2F, false, false),
        'V' => (0x2F, false, true),
        'b' => (0x30, false, false),
        'B' => (0x30, false, true),
        'n' => (0x31, false, false),
        'N' => (0x31, false, true),
        'm' => (0x32, false, false),
        'M' => (0x32, false, true),
        ',' => (0x33, false, false),
        '<' => (0x33, false, true),
        '.' => (0x34, false, false),
        '>' => (0x34, false, true),
        '/' => (0x35, false, false),
        '?' => (0x35, false, true),
        _ => return None,
    };
    Some(entry)
}

#[derive(Debug, Clone)]
struct TimedEvent {
    at_ms: u64,
    seq: usize,
    key: KeySpec,
    is_up: bool,
    scancode: u16,
    extended: bool,
}

fn emit_chronological(mut events: Vec<TimedEvent>) -> Vec<KeyAction> {
    events.sort_by_key(|e| (e.at_ms, e.is_up, e.seq));
    let mut prev_ms = 0u64;
    let mut out = Vec::with_capacity(events.len());
    for ev in events {
        let delay_ms = ev.at_ms.saturating_sub(prev_ms);
        prev_ms = ev.at_ms;
        out.push(KeyAction {
            key: ev.key,
            is_up: ev.is_up,
            delay_ms,
            scancode: ev.scancode,
            extended: ev.extended,
        });
    }
    out
}

/// Plans a Dhakal bigram/rollover [`KeyAction`] stream for `text`.
///
/// Models:
/// - Per-session WPM persona multiplier (`0.85..=1.18x`) derived from `seed`,
/// - Hand/character-class bigram inter-key interval (alternating hands faster than
///   same-hand, repeats and punctuation slower),
/// - Subtle word-boundary preparation pauses and shifted-character reach pauses,
/// - Human dwell time strictly clamped to `45..=110 ms`,
/// - Occasional keystroke rollover (`5..=25 ms` overlap) on intra-word bigrams
///   sharing the same Shift state,
/// - Balanced Shift press/release wrapping shifted characters.
pub fn plan_type_text(text: &str, seed: u64) -> Vec<KeyAction> {
    if text.is_empty() {
        return Vec::new();
    }
    let wpm_mult = session_wpm_multiplier(seed);
    let dwell_scale = wpm_mult.sqrt();
    let mut rng = SplitMix64::new(seed);
    let mut events: Vec<TimedEvent> = Vec::with_capacity(text.len() * 3);
    let mut seq = 0usize;
    let mut push_ev = |at_ms: u64, key: KeySpec, is_up: bool, scancode: u16, extended: bool| {
        seq += 1;
        events.push(TimedEvent {
            at_ms,
            seq,
            key,
            is_up,
            scancode,
            extended,
        });
    };

    let mut cur_down_ms = 0u64;
    let mut prev_char: Option<char> = None;
    let mut prev_up_ms: Option<u64> = None;
    let mut prev_shift = false;

    for ch in text.chars() {
        let spec = match ch {
            '\n' | '\r' => KeySpec::Named("Enter".into()),
            '\t' => KeySpec::Named("Tab".into()),
            other => KeySpec::Char(other),
        };
        let (scancode, extended, needs_shift) = lookup_scancode(&spec).unwrap_or((0, false, false));

        let word_boundary = prev_char.is_some_and(|p| is_word_boundary_trigger(p, ch));
        let shift_changed = needs_shift != prev_shift;

        // Close previous key's Shift cleanly if Shift state changes, preventing
        // rollover from bleeding Shift into the next unshifted character.
        if let Some(p_up) = prev_up_ms {
            if shift_changed {
                let base_start = cur_down_ms.max(p_up);
                if prev_shift {
                    let shift_up_at = base_start + rng.range_u64(12, 26);
                    push_ev(shift_up_at, KeySpec::Named("Shift".into()), true, 0x2A, false);
                    let post_pause = scale_ms(rng.range_u64(16, 34), wpm_mult, 14, 42);
                    let wb_extra = if word_boundary {
                        scale_ms(rng.range_u64(16, 38), wpm_mult, 12, 46)
                    } else {
                        0
                    };
                    cur_down_ms = shift_up_at + post_pause + wb_extra;
                } else {
                    // Subtle shifted-char preparation pause (pinky reach to Shift).
                    let shift_prep = scale_ms(rng.range_u64(18, 42), wpm_mult, 15, 50);
                    let wb_extra = if word_boundary {
                        scale_ms(rng.range_u64(18, 44), wpm_mult, 14, 52)
                    } else {
                        0
                    };
                    cur_down_ms = base_start + shift_prep + wb_extra;
                }
            }
        }

        if needs_shift && !prev_shift {
            push_ev(cur_down_ms, KeySpec::Named("Shift".into()), false, 0x2A, false);
            // Shift lead-in before hitting the shifted key.
            cur_down_ms += scale_ms(rng.range_u64(18, 38), wpm_mult, 16, 44);
        } else if let (Some(p_ch), Some(p_up)) = (prev_char, prev_up_ms) {
            if !shift_changed {
                let h0 = classify_char(p_ch);
                let h1 = classify_char(ch);
                let same_key = p_ch == ch;
                let can_rollover = !same_key
                    && !word_boundary
                    && ch != '\n'
                    && ch != '\r'
                    && ch != '\t'
                    && p_ch != '\n'
                    && p_ch != '\r'
                    && p_ch != '\t';

                let rollover_pct = if !can_rollover {
                    0
                } else if (h0 == Hand::Left && h1 == Hand::Right)
                    || (h0 == Hand::Right && h1 == Hand::Left)
                {
                    35
                } else if h0 == Hand::Thumb || h1 == Hand::Thumb {
                    25
                } else {
                    15
                };

                if can_rollover && p_up > cur_down_ms + 25 && rng.chance(rollover_pct) {
                    let overlap = rng.range_u64(5, 25);
                    cur_down_ms = p_up.saturating_sub(overlap);
                } else {
                    let raw_iki = if same_key {
                        rng.range_u64(120, 180)
                    } else if (h0 == Hand::Left && h1 == Hand::Right)
                        || (h0 == Hand::Right && h1 == Hand::Left)
                    {
                        rng.range_u64(68, 118)
                    } else if h0 == Hand::Thumb || h1 == Hand::Thumb {
                        rng.range_u64(82, 136)
                    } else if h0 == Hand::Punct || h1 == Hand::Punct {
                        rng.range_u64(108, 172)
                    } else {
                        rng.range_u64(92, 148)
                    };
                    let wb_pause = if word_boundary {
                        rng.range_u64(22, 54)
                    } else {
                        0
                    };
                    let (iki_lo, iki_hi) = if word_boundary {
                        (90, 275)
                    } else {
                        (55, 215)
                    };
                    let iki = scale_ms(raw_iki + wb_pause, wpm_mult, iki_lo, iki_hi);
                    cur_down_ms = (cur_down_ms + iki).max(p_up + 4);
                }
            }
        }

        let raw_dwell = rng.range_u64(48, 106);
        let dwell = scale_ms(raw_dwell, dwell_scale, MIN_KEY_DWELL_MS, MAX_KEY_DWELL_MS);
        let up_ms = cur_down_ms + dwell;
        push_ev(cur_down_ms, spec.clone(), false, scancode, extended);
        push_ev(up_ms, spec, true, scancode, extended);

        prev_char = Some(ch);
        prev_up_ms = Some(up_ms);
        prev_shift = needs_shift;
    }

    if prev_shift {
        let shift_up_at = prev_up_ms.unwrap_or(cur_down_ms) + rng.range_u64(14, 28);
        push_ev(shift_up_at, KeySpec::Named("Shift".into()), true, 0x2A, false);
    }

    emit_chronological(events)
}

/// Plans a balanced [`KeyAction`] sequence for a key chord (one or more modifiers
/// held around a main key) with realistic modifier lead-in (`18..=45 ms`) and
/// LIFO release trail-out (`15..=38 ms`).
///
/// Supports `Control`/`Ctrl`, `Shift`, `Alt`, `Meta`/`Win`/`Super` (and left/right aliases).
pub fn plan_key_chord(key: &str, modifiers: &[String], seed: u64) -> Vec<KeyAction> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut rng = SplitMix64::new(seed ^ 0xBF58_476D_1CE4_E5B9);
    let mut events: Vec<TimedEvent> = Vec::with_capacity((modifiers.len() + 2) * 2);
    let mut seq = 0usize;
    let mut push_ev = |at_ms: u64, k: KeySpec, is_up: bool, scancode: u16, extended: bool| {
        seq += 1;
        events.push(TimedEvent {
            at_ms,
            seq,
            key: k,
            is_up,
            scancode,
            extended,
        });
    };

    let main_spec = if trimmed.chars().count() == 1 {
        KeySpec::Char(trimmed.chars().next().unwrap())
    } else {
        KeySpec::Named(trimmed.to_string())
    };
    let (main_sc, main_ext, auto_shift) = lookup_scancode(&main_spec).unwrap_or((0, false, false));

    let mut active_mods: Vec<(String, u16, bool)> = Vec::new();
    for m in modifiers {
        if let Some(norm) = normalize_modifier_name(m) {
            if !active_mods.iter().any(|(existing, _, _)| existing == norm) {
                let (sc, ext, _) = lookup_named_scancode(norm).unwrap_or((0, false, false));
                active_mods.push((norm.to_string(), sc, ext));
            }
        }
    }
    if auto_shift
        && !active_mods
            .iter()
            .any(|(name, _, _)| name == "Shift" || name == "ShiftRight")
    {
        active_mods.push(("Shift".to_string(), 0x2A, false));
    }

    let mut t = 0u64;
    let mod_count = active_mods.len();
    for (idx, (name, sc, ext)) in active_mods.iter().enumerate() {
        push_ev(t, KeySpec::Named(name.clone()), false, *sc, *ext);
        if idx + 1 < mod_count {
            t += rng.range_u64(14, 28);
        } else {
            // Realistic modifier lead-in before main key press (18..=45 ms).
            t += rng.range_u64(CHORD_MOD_LEAD_IN_MIN_MS, CHORD_MOD_LEAD_IN_MAX_MS);
        }
    }

    push_ev(t, main_spec.clone(), false, main_sc, main_ext);
    t += rng.range_u64(48, 102);
    push_ev(t, main_spec, true, main_sc, main_ext);

    for (name, sc, ext) in active_mods.into_iter().rev() {
        // Realistic modifier release trail-out after main key up (15..=38 ms).
        t += rng.range_u64(CHORD_MOD_TRAIL_OUT_MIN_MS, CHORD_MOD_TRAIL_OUT_MAX_MS);
        push_ev(t, KeySpec::Named(name), true, sc, ext);
    }

    emit_chronological(events)
}

/// Plans a balanced [`KeyAction`] sequence for a single key press with optional modifiers.
pub fn plan_press_key(key: &str, modifiers: &[String], seed: u64) -> Vec<KeyAction> {
    if !modifiers.is_empty() {
        return plan_key_chord(key, modifiers, seed);
    }
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut rng = SplitMix64::new(seed);
    let mut events: Vec<TimedEvent> = Vec::with_capacity(4);
    let mut seq = 0usize;
    let mut push_ev = |at_ms: u64, k: KeySpec, is_up: bool, scancode: u16, extended: bool| {
        seq += 1;
        events.push(TimedEvent {
            at_ms,
            seq,
            key: k,
            is_up,
            scancode,
            extended,
        });
    };

    let main_spec = if trimmed.chars().count() == 1 {
        KeySpec::Char(trimmed.chars().next().unwrap())
    } else {
        KeySpec::Named(trimmed.to_string())
    };
    let (main_sc, main_ext, auto_shift) = lookup_scancode(&main_spec).unwrap_or((0, false, false));

    let mut t = 0u64;
    if auto_shift {
        push_ev(t, KeySpec::Named("Shift".to_string()), false, 0x2A, false);
        t += rng.range_u64(CHORD_MOD_LEAD_IN_MIN_MS, CHORD_MOD_LEAD_IN_MAX_MS);
    }

    push_ev(t, main_spec.clone(), false, main_sc, main_ext);
    t += rng.range_u64(48, 95);
    push_ev(t, main_spec, true, main_sc, main_ext);

    if auto_shift {
        t += rng.range_u64(CHORD_MOD_TRAIL_OUT_MIN_MS, CHORD_MOD_TRAIL_OUT_MAX_MS);
        push_ev(t, KeySpec::Named("Shift".to_string()), true, 0x2A, false);
    }

    emit_chronological(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    fn assert_balanced_and_valid(actions: &[KeyAction]) {
        let mut active: HashMap<KeySpec, u64> = HashMap::new();
        let mut t = 0u64;
        for a in actions {
            t += a.delay_ms;
            if !a.is_up {
                assert!(
                    active.insert(a.key.clone(), t).is_none(),
                    "key {:?} pressed twice without release",
                    a.key
                );
            } else {
                let down_t = active
                    .remove(&a.key)
                    .unwrap_or_else(|| panic!("key {:?} released without prior press", a.key));
                assert!(t >= down_t, "release before press for {:?}", a.key);
                if matches!(a.key, KeySpec::Char(_)) {
                    let dwell = t - down_t;
                    assert!(
                        (MIN_KEY_DWELL_MS..=MAX_KEY_DWELL_MS).contains(&dwell),
                        "char {:?} dwell {dwell}ms outside {MIN_KEY_DWELL_MS}..={MAX_KEY_DWELL_MS}ms",
                        a.key
                    );
                }
            }
        }
        assert!(active.is_empty(), "unreleased keys remaining: {active:?}");
    }

    #[test]
    fn type_text_has_balanced_down_up_and_realistic_iki_variance() {
        let phrase = "Hello World! typing 123 test";
        let actions = plan_type_text(phrase, 42);
        assert!(!actions.is_empty());
        assert_balanced_and_valid(&actions);

        let mut down_times = Vec::new();
        let mut t = 0u64;
        for a in &actions {
            t += a.delay_ms;
            if !a.is_up && matches!(a.key, KeySpec::Char(_)) {
                down_times.push(t);
            }
        }
        let ikis: HashSet<u64> = down_times.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(ikis.len() >= 4, "expected realistic IKI variance, got {ikis:?}");
    }

    #[test]
    fn alternating_hand_text_exhibits_rollover_within_5_to_25ms() {
        let phrase = "the quick brown fox jumps over the lazy dog and types fast";
        let mut saw_rollover = false;
        for seed in 1..=20 {
            let actions = plan_type_text(phrase, seed);
            assert_balanced_and_valid(&actions);
            let mut active: Vec<(KeySpec, u64)> = Vec::new();
            let mut t = 0u64;
            for a in &actions {
                t += a.delay_ms;
                if !a.is_up {
                    if let KeySpec::Char(_) = a.key {
                        if active
                            .iter()
                            .any(|(k, _)| matches!(k, KeySpec::Char(_)) && k != &a.key)
                        {
                            saw_rollover = true;
                        }
                    }
                    active.push((a.key.clone(), t));
                } else {
                    active.retain(|(k, _)| k != &a.key);
                }
            }
        }
        assert!(saw_rollover, "expected rollover overlap on alternating bigrams");
    }

    #[test]
    fn named_keys_and_modifiers_pair_cleanly_with_scancodes() {
        for (key, mods, expected_sc, expected_ext) in [
            ("Enter", vec![], 0x1C, false),
            ("Tab", vec![], 0x0F, false),
            ("ArrowDown", vec![], 0x50, true),
            ("Delete", vec![], 0x53, true),
            ("a", vec!["Control".into()], 0x1E, false),
            ("c", vec!["Control".into(), "Shift".into()], 0x2E, false),
            ("v", vec!["Alt".into(), "Meta".into()], 0x2F, false),
        ] {
            let actions = plan_press_key(key, &mods, 77);
            assert_balanced_and_valid(&actions);
            assert_eq!(actions.len(), (mods.len() + 1) * 2);
            let main_down = actions
                .iter()
                .find(|a| {
                    !a.is_up
                        && !matches!(
                            a.key,
                            KeySpec::Named(ref n)
                                if matches!(n.as_str(), "Control" | "Shift" | "Alt" | "Meta")
                        )
                })
                .unwrap();
            assert_eq!(main_down.scancode, expected_sc, "key={key}");
            assert_eq!(main_down.extended, expected_ext, "key={key}");
        }
    }

    #[test]
    fn plan_key_chord_supports_modifier_aliases_and_lead_trail_timing() {
        let cases = [
            ("c", vec!["Ctrl".into()]),
            ("v", vec!["Control".into(), "Shift".into()]),
            ("Tab", vec!["Alt".into()]),
            ("r", vec!["Win".into()]),
            ("l", vec!["Super".into()]),
            ("Delete", vec!["Ctrl".into(), "Alt".into()]),
        ];
        for (idx, (key, mods)) in cases.iter().enumerate() {
            let actions = plan_key_chord(key, mods, 100 + idx as u64);
            assert_balanced_and_valid(&actions);
            assert_eq!(actions.len(), (mods.len() + 1) * 2);

            let mod_count = mods.len();
            // All modifiers down first.
            for a in &actions[..mod_count] {
                assert!(!a.is_up);
            }
            // Main key down with 18..=45ms lead-in from last modifier down.
            let main_down = &actions[mod_count];
            assert!(!main_down.is_up);
            assert!(
                (CHORD_MOD_LEAD_IN_MIN_MS..=CHORD_MOD_LEAD_IN_MAX_MS).contains(&main_down.delay_ms),
                "lead-in {}ms out of 18..=45ms",
                main_down.delay_ms
            );
            // Main key up immediately follows.
            let main_up = &actions[mod_count + 1];
            assert!(main_up.is_up);
            assert_eq!(main_up.key, main_down.key);
            // First modifier release trail-out in 15..=38ms, LIFO order.
            for (rev_i, a) in actions[mod_count + 2..].iter().enumerate() {
                assert!(a.is_up);
                assert!(
                    (CHORD_MOD_TRAIL_OUT_MIN_MS..=CHORD_MOD_TRAIL_OUT_MAX_MS).contains(&a.delay_ms),
                    "trail-out {}ms out of 15..=38ms",
                    a.delay_ms
                );
                assert_eq!(a.key, actions[mod_count - 1 - rev_i].key);
            }
        }
    }

    #[test]
    fn session_wpm_multiplier_stays_in_0_85_to_1_18_and_varies() {
        let mut min_v = f64::INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        for seed in 1..=64 {
            let m = session_wpm_multiplier(seed);
            assert!((0.85..=1.18).contains(&m), "seed {seed} gave {m}");
            min_v = min_v.min(m);
            max_v = max_v.max(m);
        }
        assert!(max_v - min_v > 0.20, "expected WPM persona spread, got {min_v:.3}..{max_v:.3}");
    }
}
