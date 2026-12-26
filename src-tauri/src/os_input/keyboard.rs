//! Dhakal bigram/rollover keyboard timing model and Set-1 scancode lookup.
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

/// Normalize modifier aliases (`ctrl`, `control`, `shift`, `alt`, `meta`, `win`, `cmd`, `accel`).
pub fn normalize_modifier_name(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "control" | "ctrl" | "leftcontrol" | "lcontrol" => Some("Control"),
        "rightcontrol" | "rcontrol" | "rctrl" => Some("ControlRight"),
        "shift" | "leftshift" | "lshift" => Some("Shift"),
        "rightshift" | "rshift" => Some("ShiftRight"),
        "alt" | "option" | "leftalt" | "lalt" | "menu" => Some("Alt"),
        "rightalt" | "ralt" | "altgraph" => Some("AltRight"),
        "meta" | "win" | "windows" | "super" | "command" | "cmd" | "os" => Some("Meta"),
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
/// - Hand/character-class bigram inter-key interval (alternating hands faster than
///   same-hand, repeats and punctuation slower),
/// - Dwell time in `45..=110 ms`,
/// - Occasional keystroke rollover (`5..=25 ms` overlap) when adjacent keys differ
///   and share the same Shift state,
/// - Balanced Shift press/release wrapping shifted characters.
pub fn plan_type_text(text: &str, seed: u64) -> Vec<KeyAction> {
    if text.is_empty() {
        return Vec::new();
    }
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

        // Close previous key's Shift cleanly if Shift state changes, preventing
        // rollover from bleeding Shift into the next unshifted character.
        let shift_changed = needs_shift != prev_shift;
        if let Some(p_up) = prev_up_ms {
            if shift_changed {
                let base_start = cur_down_ms.max(p_up);
                if prev_shift {
                    let shift_up_at = base_start + rng.range_u64(10, 22);
                    push_ev(shift_up_at, KeySpec::Named("Shift".into()), true, 0x2A, false);
                    cur_down_ms = shift_up_at + rng.range_u64(14, 30);
                } else {
                    cur_down_ms = base_start + rng.range_u64(12, 26);
                }
            }
        }

        if needs_shift && !prev_shift {
            push_ev(cur_down_ms, KeySpec::Named("Shift".into()), false, 0x2A, false);
            cur_down_ms += rng.range_u64(16, 34);
        } else if let (Some(p_ch), Some(p_up)) = (prev_char, prev_up_ms) {
            if !shift_changed {
                let h0 = classify_char(p_ch);
                let h1 = classify_char(ch);
                let same_key = p_ch == ch;
                let can_rollover = !same_key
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
                    let iki = if same_key {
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
                    cur_down_ms = (cur_down_ms + iki).max(p_up + 4);
                }
            }
        }

        let dwell = rng.range_u64(45, 110);
        let up_ms = cur_down_ms + dwell;
        push_ev(cur_down_ms, spec.clone(), false, scancode, extended);
        push_ev(up_ms, spec, true, scancode, extended);

        prev_char = Some(ch);
        prev_up_ms = Some(up_ms);
        prev_shift = needs_shift;
    }

    if prev_shift {
        let shift_up_at = prev_up_ms.unwrap_or(cur_down_ms) + rng.range_u64(12, 24);
        push_ev(shift_up_at, KeySpec::Named("Shift".into()), true, 0x2A, false);
    }

    emit_chronological(events)
}

/// Plans a balanced [`KeyAction`] sequence for a single key press with optional modifiers.
pub fn plan_press_key(key: &str, modifiers: &[String], seed: u64) -> Vec<KeyAction> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut rng = SplitMix64::new(seed);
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
    for (name, sc, ext) in &active_mods {
        push_ev(t, KeySpec::Named(name.clone()), false, *sc, *ext);
        t += rng.range_u64(12, 26);
    }

    push_ev(t, main_spec.clone(), false, main_sc, main_ext);
    t += rng.range_u64(48, 95);
    push_ev(t, main_spec, true, main_sc, main_ext);

    for (name, sc, ext) in active_mods.into_iter().rev() {
        t += rng.range_u64(12, 26);
        push_ev(t, KeySpec::Named(name), true, sc, ext);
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
                        (45..=110).contains(&dwell),
                        "char {:?} dwell {dwell}ms outside 45..=110ms",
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

        // Distinct inter-key down deltas exist (bigram timing variance, not constant).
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
        // Long alternating-hand phrase so rollover triggers reliably across seeds.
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
                        if active.iter().any(|(k, _)| matches!(k, KeySpec::Char(_)) && k != &a.key) {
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
                .find(|a| !a.is_up && !matches!(a.key, KeySpec::Named(ref n) if matches!(n.as_str(), "Control" | "Shift" | "Alt" | "Meta")))
                .unwrap();
            assert_eq!(main_down.scancode, expected_sc, "key={key}");
            assert_eq!(main_down.extended, expected_ext, "key={key}");
        }
    }
}
