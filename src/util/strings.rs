//! String helpers std does not provide: JSON escaping, a hidden-character
//! filter for report text, a bounded comma-separated accumulator, a capped
//! de-duplicating set, and environment variable expansion.

/// Characters that draw nothing or reorder the text around them: the Unicode
/// format characters, line and paragraph separators and blank fillers.
/// Variation selectors stay, because emoji and CJK names are written with them.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'
            | '\u{1160}'
            | '\u{17b4}'
            | '\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e00ff}'
            | '\u{e01f0}'..='\u{e0fff}'
    )
}

fn is_pictograph(c: char) -> bool {
    matches!(
        c,
        '\u{2194}'
            | '\u{2195}'
            | '\u{2300}'..='\u{23ff}'
            | '\u{2600}'..='\u{27bf}'
            | '\u{2b00}'..='\u{2bff}'
            | '\u{1f000}'..='\u{1faff}'
    )
}

/// The flags of England, Scotland and Wales: a black flag followed by
/// invisible tag characters. Only these three are recommended emoji, so any
/// other run of tags is hidden text.
const TAG_FLAGS: [&str; 3] = [
    "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
    "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
    "\u{1f3f4}\u{e0067}\u{e0062}\u{e0077}\u{e006c}\u{e0073}\u{e007f}",
];

/// Each character of `s`, and whether it may not appear in a report as it is:
/// a control, or an invisible one outside an emoji sequence.
fn mark_hidden(s: &str) -> Vec<(char, bool)> {
    let mut out: Vec<(char, bool)> = Vec::with_capacity(s.len());
    // The last character that was not an emoji modifier.
    let mut base = None;
    let mut flag_tags = 0;
    for (i, c) in s.char_indices() {
        let rest = &s[i + c.len_utf8()..];
        if TAG_FLAGS.iter().any(|flag| s[i..].starts_with(flag)) {
            flag_tags = TAG_FLAGS[0].chars().count();
        }
        // A zero width joiner between two pictographs builds one emoji.
        let joins_emoji = c == '\u{200d}'
            && base.is_some_and(is_pictograph)
            && rest.chars().next().is_some_and(is_pictograph);
        let hidden = c.is_control() || (is_invisible(c) && !joins_emoji && flag_tags == 0);
        out.push((c, hidden));
        flag_tags = flag_tags.saturating_sub(1);
        if !matches!(c, '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}') {
            base = Some(c);
        }
    }
    out
}

/// `s` with control and invisible characters replaced by '?', so a crafted
/// file or program name cannot inject terminal escapes or extra lines into a
/// report, nor make it read differently from what it holds.
pub fn printable(s: &str) -> String {
    mark_hidden(s)
        .into_iter()
        .map(|(c, hidden)| if hidden { '?' } else { c })
        .collect()
}

/// Escape `input` for embedding in a JSON double-quoted string.
pub fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for (ch, hidden) in mark_hidden(input) {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            // Valid in JSON as they are, but a terminal reads U+009B as CSI
            // and U+202E reorders what a person sees. Escaped, the text still
            // parses to the same value.
            c if hidden => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Bounded, comma-separated accumulator for the detail line of a check (for
/// example the names of failed units). The text never exceeds `cap - 1`
/// bytes: an item that does not fit is cut at a char boundary, and nothing
/// more is appended once the buffer is full.
pub struct Detail {
    buf: Vec<u8>,
    cap: usize,
    used: usize,
}

impl Detail {
    pub fn new(cap: usize) -> Self {
        Detail {
            buf: Vec::new(),
            cap,
            used: 0,
        }
    }

    pub fn used(&self) -> usize {
        self.used
    }

    pub fn append(&mut self, name: &str) {
        // No-op once the buffer is effectively full.
        if self.cap == 0 || self.used + 1 >= self.cap {
            return;
        }
        let sep = if self.used > 0 { ", " } else { "" };
        let piece = format!("{sep}{name}");
        let want = piece.len(); // intended length, like snprintf's return
        let space = self.cap - 1 - self.used; // bytes available for content
        let take = floor_char_boundary(&piece, want.min(space));
        self.buf.extend_from_slice(&piece.as_bytes()[..take]);
        self.used += want;
        if self.used >= self.cap {
            self.used = self.cap - 1;
        }
    }

    pub fn into_string(self) -> String {
        String::from_utf8(self.buf).unwrap_or_default()
    }
}

/// Push `value` into `set` unless it is already present or `set` has reached
/// `cap`. This is the small, capped, de-duplicating "string set" the desktop
/// config scanners use to collect missing commands / scripts.
pub fn push_unique_capped(set: &mut Vec<String>, value: &str, cap: usize) {
    if set.iter().any(|v| v == value) || set.len() >= cap {
        return;
    }
    set.push(value.to_string());
}

/// Expand $VAR / ${VAR} from the environment; undefined -> empty, lone '$' kept.
/// None when a value would take the result past `cap` bytes.
pub fn expand_env_vars(input: &str, cap: usize) -> Option<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '$' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        i += 1;
        let braced = i < chars.len() && chars[i] == '{';
        if braced {
            i += 1;
        }
        let mut name = String::new();
        while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
            name.push(chars[i]);
            i += 1;
        }
        if braced && i < chars.len() && chars[i] == '}' {
            i += 1;
        }
        if name.is_empty() {
            out.push('$');
            continue;
        }
        if let Ok(val) = std::env::var(&name) {
            if out.len() + val.len() > cap {
                return None;
            }
            out.push_str(&val);
        }
    }
    Some(out)
}

/// Largest byte index <= `index` that is a char boundary of `s`.
pub(crate) fn floor_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    let mut i = index;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand_env_vars(input: &str) -> String {
        super::expand_env_vars(input, 1024).unwrap()
    }

    #[test]
    fn escape_plain_and_specials() {
        assert_eq!(json_escape("plain"), "plain");
        assert_eq!(json_escape("a\"b\\c"), "a\\\"b\\\\c");
        assert_eq!(json_escape("tab\tnl\n"), "tab\\tnl\\n");
        assert_eq!(json_escape("\u{01}"), "\\u0001");
        assert_eq!(json_escape("\u{9b}31m"), "\\u009b31m");
        assert_eq!(json_escape("\u{7f}\u{80}\u{a0}"), "\\u007f\\u0080\u{a0}");
    }

    // Written as escapes: the literals would be invisible here too.
    const HIDDEN: [char; 12] = [
        '\u{202e}',
        '\u{2066}',
        '\u{2069}',
        '\u{200b}',
        '\u{200c}',
        '\u{200e}',
        '\u{2028}',
        '\u{2029}',
        '\u{2060}',
        '\u{feff}',
        '\u{ad}',
        '\u{e0041}',
    ];

    #[test]
    fn invisible_and_reordering_characters_are_marked() {
        // The hardening request: they must not reach the report unmarked.
        for c in HIDDEN {
            let text = format!("safe{c}gnp.exe");
            assert_eq!(printable(&text), "safe?gnp.exe", "U+{:04X}", c as u32);
        }
        assert_eq!(
            json_escape("a\u{202e}b\u{e0041}"),
            "a\\u202eb\\udb40\\udc41"
        );
    }

    #[test]
    fn ordinary_text_and_emoji_are_unchanged() {
        // The hardening request: letters, accents and emoji stay, joiners included.
        for text in [
            "canci\u{f3}n cafe\u{301} \u{65e5}\u{672c} \u{5e9}\u{5dc}\u{5d5}\u{5dd}",
            // family, technician with skin tone, rainbow flag
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
            "\u{1f469}\u{1f3fd}\u{200d}\u{1f4bb}",
            "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}",
            // flag of Scotland, which is spelled with tag characters
            "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
        ] {
            assert_eq!(printable(text), text);
            assert_eq!(json_escape(text), text);
        }
    }

    #[test]
    fn joiners_and_tags_outside_emoji_are_marked() {
        // The hardening request: the emoji exceptions do not let hidden text through.
        assert_eq!(printable("ab\u{200d}cd"), "ab?cd");
        assert_eq!(printable("\u{1f468}\u{200d}x"), "\u{1f468}?x");
        assert_eq!(printable("\u{1f3f4}\u{e0072}\u{e007f}"), "\u{1f3f4}??");
    }

    #[test]
    fn detail_basic() {
        let mut d = Detail::new(64);
        d.append("alpha");
        assert_eq!(d.used(), 5);
        d.append("beta");
        d.append("gamma");
        assert_eq!(d.used(), 18);
        assert_eq!(d.into_string(), "alpha, beta, gamma");
    }

    #[test]
    fn push_unique_capped_dedups_and_caps() {
        let mut s = Vec::new();
        push_unique_capped(&mut s, "a", 2);
        push_unique_capped(&mut s, "a", 2); // duplicate: ignored
        push_unique_capped(&mut s, "b", 2);
        push_unique_capped(&mut s, "c", 2); // at cap: ignored
        assert_eq!(s, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn env_vars_expand() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        std::env::set_var("OSD_TEST_EXPAND", "/v");
        std::env::remove_var("OSD_TEST_UNSET");
        assert_eq!(expand_env_vars("$OSD_TEST_EXPAND/a"), "/v/a");
        assert_eq!(expand_env_vars("${OSD_TEST_EXPAND}/a"), "/v/a");
        assert_eq!(expand_env_vars("x$OSD_TEST_UNSET/a"), "x/a"); // undefined -> empty
        assert_eq!(expand_env_vars("$(cmd) $ 5"), "$(cmd) $ 5"); // not variables
    }

    #[test]
    fn detail_zero_cap_is_noop() {
        let mut d = Detail::new(0);
        d.append("x");
        assert_eq!(d.used(), 0);
        assert_eq!(d.into_string(), "");
    }

    #[test]
    fn detail_truncation() {
        let mut d = Detail::new(8);
        d.append("aaa");
        d.append("bbbbbb"); // would overflow: written partial, used clamps
        assert!(d.used() <= 7);
        let before = d.used();
        d.append("ccc"); // no room left -> no-op
        assert_eq!(d.used(), before);
        let s = d.into_string();
        assert!(s.len() < 8);
        assert_eq!(s, "aaa, bb");
    }
}
