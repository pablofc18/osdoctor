#[derive(Clone, Debug)]
pub(super) enum Value {
    Object(Vec<(String, Value)>),
    Array(Vec<Value>),
    String(String),
    Other,
}

pub(super) fn parse(text: &str) -> Option<Value> {
    // jsoncpp, Waybar's parser, skips one byte order mark, only at the start.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Waybar rewrites every `\x` this way before it parses, because JSON has
    // no such escape.
    let text = text.replace("\\x", "\\u00");
    let mut p = Parser {
        input: text.chars().collect(),
        pos: 0,
    };
    let value = p.value(0)?;
    p.space()?;
    (p.pos == p.input.len()).then_some(value)
}

#[cfg(test)]
pub(super) fn token_string(input: &[char], pos: &mut usize) -> Option<String> {
    let mut parser = Parser {
        input: input.to_vec(),
        pos: *pos,
    };
    let value = parser.string(true)?;
    *pos = parser.pos;
    Some(value)
}

struct Parser {
    input: Vec<char>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.input.get(self.pos).copied()
    }
    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }
    fn space(&mut self) -> Option<()> {
        loop {
            match (self.peek(), self.input.get(self.pos + 1).copied()) {
                (Some(c), _) if c.is_whitespace() => self.pos += 1,
                (Some('/'), Some('/')) => {
                    self.pos += 2;
                    while let Some(c) = self.next() {
                        if c == '\n' {
                            break;
                        }
                    }
                }
                (Some('/'), Some('*')) => {
                    self.pos += 2;
                    loop {
                        match (self.next(), self.peek()) {
                            (Some('*'), Some('/')) => {
                                self.pos += 1;
                                break;
                            }
                            (Some(_), _) => {}
                            (None, _) => return Some(()),
                        }
                    }
                }
                _ => return Some(()),
            }
        }
    }
    fn hex(&mut self) -> Option<u32> {
        let mut n = 0;
        for _ in 0..4 {
            n = n * 16 + self.next()?.to_digit(16)?;
        }
        Some(n)
    }
    fn string(&mut self, allow_unterminated: bool) -> Option<String> {
        if self.next()? != '"' {
            return None;
        }
        let mut out = String::new();
        loop {
            let Some(ch) = self.next() else {
                return allow_unterminated.then_some(out);
            };
            match ch {
                '"' => return Some(out),
                '\\' => match self.next() {
                    None if allow_unterminated => {
                        out.push('\\');
                        return Some(out);
                    }
                    None => return None,
                    Some(escape) => match escape {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{8}'),
                        'f' => out.push('\u{c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let mut n = self.hex()?;
                            if (0xd800..=0xdbff).contains(&n) {
                                if self.next()? != '\\' || self.next()? != 'u' {
                                    return None;
                                }
                                let low = self.hex()?;
                                if !(0xdc00..=0xdfff).contains(&low) {
                                    return None;
                                }
                                n = 0x10000 + ((n - 0xd800) << 10) + low - 0xdc00;
                            }
                            out.push(char::from_u32(n)?);
                        }
                        _ => return None,
                    },
                },
                // jsoncpp, Waybar's parser, refuses these since 1.9.7, so
                // Waybar does not start with such a config.
                c if c < ' ' => return None,
                c => out.push(c),
            }
        }
    }
    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > 64 {
            return None;
        }
        self.space()?;
        match self.peek()? {
            '"' => Some(Value::String(self.string(false)?)),
            '{' => {
                self.next();
                let mut map = Vec::new();
                let mut positions = std::collections::HashMap::new();
                loop {
                    self.space()?;
                    if self.peek()? == '}' {
                        self.next();
                        break;
                    }
                    let key = self.string(false)?;
                    self.space()?;
                    if self.next()? != ':' {
                        return None;
                    }
                    let value = self.value(depth + 1)?;
                    if let Some(&index) = positions.get(&key) {
                        map[index] = (key, value);
                    } else {
                        positions.insert(key.clone(), map.len());
                        map.push((key, value));
                    }
                    self.space()?;
                    match self.next()? {
                        '}' => break,
                        ',' => {}
                        _ => return None,
                    }
                }
                Some(Value::Object(map))
            }
            '[' => {
                self.next();
                let mut values = Vec::new();
                loop {
                    self.space()?;
                    if self.peek()? == ']' {
                        self.next();
                        break;
                    }
                    values.push(self.value(depth + 1)?);
                    self.space()?;
                    match self.next()? {
                        ']' => break,
                        ',' => {}
                        _ => return None,
                    }
                }
                Some(Value::Array(values))
            }
            _ => {
                let start = self.pos;
                while matches!(self.peek(), Some(c) if !c.is_whitespace() && !matches!(c, ',' | ']' | '}' | '/'))
                {
                    self.pos += 1;
                }
                let word: String = self.input[start..self.pos].iter().collect();
                if matches!(word.as_str(), "true" | "false" | "null") || word.parse::<f64>().is_ok()
                {
                    Some(Value::Other)
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse, Value};

    #[test]
    fn issue_59_decodes_json_string_escapes() {
        let Some(Value::String(value)) = parse(
            r#""quote: \" slash: \/ backslash: \\ controls: \b\f\n\r\t unicode: \u0061\ud83d\udd0b""#,
        ) else {
            panic!("the JSONC string should parse");
        };
        assert_eq!(
            value,
            "quote: \" slash: / backslash: \\ controls: \u{8}\u{c}\n\r\t unicode: a🔋"
        );
    }

    #[test]
    fn issue_73_reads_hexadecimal_escapes_like_waybar() {
        // The values are what Waybar 0.16.0 with jsoncpp 1.9.8 reads. The
        // second one is odd but real: Waybar replaces the text `\x` even
        // behind another backslash.
        for (json, expected) in [
            (
                r#""21\xb0C ~/scripts/\x62at.sh""#,
                "21\u{b0}C ~/scripts/bat.sh",
            ),
            (r#""a\\x62""#, "a\\u0062"),
        ] {
            let Some(Value::String(value)) = parse(json) else {
                panic!("{json} should parse");
            };
            assert_eq!(value, expected);
        }
    }

    #[test]
    fn issue_73_refuses_raw_control_characters_like_waybar() {
        // The issue took them for accepted, but Waybar 0.16.0 with jsoncpp
        // 1.9.8 stops on them: "Control character in string".
        assert!(parse("\"a b\"").is_some());
        for c in ['\t', '\n', '\u{1b}'] {
            assert!(parse(&format!("\"a{c}b\"")).is_none(), "{c:?}");
        }
    }
}
