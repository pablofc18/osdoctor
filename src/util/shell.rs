//! Static inspection of `sh -c` command strings. Waybar `exec`/`on-*` fields
//! are run through `/bin/sh -c`, so the program they launch is the first word
//! after any `NAME=value` assignments, unless that word is shell syntax that
//! cannot be resolved without running it.

/// Shell builtins and reserved words. A command starting with one of these
/// is not checked against PATH: it runs inside the shell (cd, test, export),
/// or the real program comes later (exec, command, if ... then ...).
const SHELL_WORDS: &[&str] = &[
    "!", ".", ":", "[", "[[", "alias", "bg", "break", "builtin", "case", "cd", "command",
    "continue", "declare", "do", "done", "echo", "elif", "else", "esac", "eval", "exec", "exit",
    "export", "false", "fg", "fi", "for", "function", "if", "jobs", "kill", "let", "local",
    "printf", "pwd", "read", "readonly", "return", "select", "set", "shift", "source", "test",
    "then", "time", "trap", "true", "type", "typeset", "ulimit", "umask", "unalias", "unset",
    "until", "wait", "while",
];

/// True for a `NAME=value` environment assignment prefix (`GDK_BACKEND=x11`).
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// Strip the surrounding quotes of a word that is one quoted string.
fn unquote(word: &str) -> &str {
    for q in ['"', '\''] {
        if let Some(inner) = word.strip_prefix(q).and_then(|w| w.strip_suffix(q)) {
            if !inner.contains(q) {
                return inner;
            }
        }
    }
    word
}

/// Characters that end a word in sh: operators, redirections, subshells, and
/// the newline, which ends a command as `;` does.
const OPERATORS: &[char] = &['&', '|', ';', '(', ')', '<', '>', '\n'];

/// Where the word at the start of `text` ends: at a blank or an operator that
/// is not quoted, escaped or inside `${...}`.
fn word_end(text: &str) -> usize {
    let (mut single, mut double, mut braces) = (false, false, 0usize);
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '\'' if single => single = false,
            _ if single => {}
            '\\' => {
                chars.next();
            }
            '"' => double = !double,
            '\'' if !double => single = true,
            '$' if chars.peek().is_some_and(|&(_, next)| next == '{') => {
                chars.next();
                braces += 1;
            }
            '}' if braces > 0 => braces -= 1,
            _ if double || braces > 0 => {}
            c if c == ' ' || c == '\t' || OPERATORS.contains(&c) => return i,
            _ => {}
        }
    }
    text.len()
}

/// The word naming the program `sh -c cmd` would execute, quotes included, or
/// None when it cannot be resolved statically: an empty command, a builtin or
/// reserved word, or a word that starts with shell syntax (operators,
/// redirections, subshells, groups).
pub fn raw_command_word(cmd: &str) -> Option<&str> {
    let mut rest = cmd;
    // Whether an earlier command of the line set a variable.
    let mut variables_set = false;
    loop {
        rest = rest.trim_start_matches([' ', '\t', '\n']);
        let (word, after) = rest.split_at(word_end(rest));
        if is_assignment(word) {
            rest = after;
            // `A=1 app` sets A for app only; `A=1; app` sets it in the shell.
            for separator in [";", "&&", "\n"] {
                if let Some(next) = after.strip_prefix(separator) {
                    rest = next;
                    variables_set = true;
                }
            }
            continue;
        }
        let name = unquote(word);
        if name.is_empty()
            || word.starts_with(['{', '}'])
            || SHELL_WORDS.contains(&name)
            || (variables_set && word.contains('$'))
        {
            return None;
        }
        return Some(word);
    }
}

/// [`raw_command_word`] as a report shows it, without surrounding quotes.
pub fn command_word(cmd: &str) -> Option<&str> {
    raw_command_word(cmd).map(unquote)
}

/// Why the value of a word is unknown.
#[derive(Debug, PartialEq, Eq)]
pub enum Unexpanded {
    /// It holds syntax that only running the shell resolves.
    Syntax,
    /// A variable would take it past the size limit.
    TooLong,
}

/// Deepest nesting of `${NAME:-default}` that is followed.
const MAX_NESTING: usize = 16;

/// The text sh turns `word` into: quotes and escapes removed, `$NAME`,
/// `${NAME}`, `${NAME-default}` and `${NAME:-default}` expanded. Command
/// substitutions, patterns, other `${...}` forms, `~user` and values sh would
/// split into several words are not resolved. A leading `~/` is kept.
pub fn expand_word(word: &str, cap: usize) -> Result<String, Unexpanded> {
    if word
        .strip_prefix('~')
        .is_some_and(|r| !r.is_empty() && !r.starts_with('/'))
    {
        return Err(Unexpanded::Syntax);
    }
    let mut expander = Expander {
        chars: word.chars().peekable(),
        cap,
    };
    expander.expand(false, 0)
}

struct Expander<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    cap: usize,
}

impl Expander<'_> {
    /// Expand to the end of the word or, when `depth` is not 0, to the `}`
    /// that closes a default value. `quoted` is whether it starts inside
    /// double quotes.
    fn expand(&mut self, quoted: bool, depth: usize) -> Result<String, Unexpanded> {
        if depth > MAX_NESTING {
            return Err(Unexpanded::Syntax);
        }
        let mut double = quoted;
        let mut out = String::new();
        loop {
            let Some(c) = self.chars.next() else {
                // An open quote or brace: sh refuses the command.
                return if double || depth > 0 {
                    Err(Unexpanded::Syntax)
                } else {
                    Ok(out)
                };
            };
            match c {
                '}' if depth > 0 && double == quoted => return Ok(out),
                '"' => double = !double,
                '\'' if !double => loop {
                    match self.chars.next().ok_or(Unexpanded::Syntax)? {
                        '\'' => break,
                        c => out.push(c),
                    }
                },
                '\\' => {
                    let next = self.chars.next().ok_or(Unexpanded::Syntax)?;
                    if double
                        && !matches!(next, '$' | '`' | '"' | '\\')
                        && !(next == '}' && depth > 0)
                    {
                        out.push('\\');
                    }
                    out.push(next);
                }
                '$' => out.push_str(&self.variable(double, depth)?),
                '`' => return Err(Unexpanded::Syntax),
                // A blank gets here only inside a default value, which sh then
                // splits into a program and its arguments.
                '*' | '?' | '[' | ' ' | '\t' | '\n' if !double => return Err(Unexpanded::Syntax),
                c => out.push(c),
            }
            if out.len() > self.cap {
                return Err(Unexpanded::TooLong);
            }
        }
    }

    /// The value of the variable after a `$`.
    fn variable(&mut self, double: bool, depth: usize) -> Result<String, Unexpanded> {
        let braced = self.chars.next_if_eq(&'{').is_some();
        let mut name = String::new();
        while let Some(c) = self
            .chars
            .next_if(|&c| c == '_' || c.is_ascii_alphanumeric())
        {
            name.push(c);
        }
        if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
            return Err(Unexpanded::Syntax);
        }
        let mut value = match std::env::var(&name) {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            Err(std::env::VarError::NotUnicode(_)) => return Err(Unexpanded::Syntax),
        };
        // sh splits an unquoted value at blanks and expands its patterns.
        if !double
            && value
                .as_ref()
                .is_some_and(|v| v.contains([' ', '\t', '\n', '*', '?', '[']))
        {
            return Err(Unexpanded::Syntax);
        }
        if braced && self.chars.next_if_eq(&'}').is_none() {
            if self.chars.next_if_eq(&':').is_some() {
                value = value.filter(|v| !v.is_empty());
            }
            if self.chars.next() != Some('-') {
                return Err(Unexpanded::Syntax);
            }
            let default = self.expand(double, depth + 1)?;
            value = value.or(Some(default));
        }
        Ok(value.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_quoted_programs() {
        assert_eq!(command_word("firefox --new-window"), Some("firefox"));
        assert_eq!(command_word("  \t kitty"), Some("kitty"));
        assert_eq!(command_word("\"~/bin/run\" arg"), Some("~/bin/run"));
        assert_eq!(command_word("'app'"), Some("app"));
    }

    #[test]
    fn operators_end_the_word() {
        assert_eq!(command_word("foo; bar"), Some("foo"));
        assert_eq!(command_word("foo&&bar"), Some("foo"));
        assert_eq!(command_word("foo|grep x"), Some("foo"));
        assert_eq!(command_word("foo>/dev/null"), Some("foo"));
        assert_eq!(command_word("$(foo)"), Some("$"));
    }

    #[test]
    fn a_newline_ends_a_command() {
        // The bug: a script followed or preceded by a newline was looked up
        // with the newline in its name, and reported missing.
        assert_eq!(command_word("~/scripts/x.sh\n"), Some("~/scripts/x.sh"));
        assert_eq!(command_word("\n \n~/scripts/x.sh"), Some("~/scripts/x.sh"));
        assert_eq!(
            command_word("~/scripts/x.sh\nnotify-send done"),
            Some("~/scripts/x.sh")
        );
        assert_eq!(command_word("cd\n~/scripts/x.sh"), None);
        // sh keeps a carriage return in the name, so the file is not found.
        assert_eq!(command_word("~/scripts/x.sh\r\n"), Some("~/scripts/x.sh\r"));
    }

    #[test]
    fn env_assignments_are_skipped() {
        assert_eq!(command_word("GDK_BACKEND=x11 app"), Some("app"));
        assert_eq!(command_word("A=1 _B=2 app -x"), Some("app"));
        assert_eq!(command_word("A=1"), None);
        // Not assignments: no valid name before '='.
        assert_eq!(command_word("=x app"), Some("=x"));
        assert_eq!(command_word("1A=x app"), Some("1A=x"));
    }

    #[test]
    fn shell_syntax_is_not_a_program() {
        assert_eq!(command_word("cd ~ && foo"), None);
        assert_eq!(command_word("[ -f x ] && foo"), None);
        assert_eq!(command_word("test -f x"), None);
        assert_eq!(command_word("&& foo"), None);
        assert_eq!(command_word("(cd /tmp; foo)"), None);
        assert_eq!(command_word("{ foo; }"), None);
        assert_eq!(command_word("exec foo"), None);
        assert_eq!(command_word(""), None);
        assert_eq!(command_word("\"\""), None);
    }

    #[test]
    fn quotes_and_escapes_keep_a_word_together() {
        assert_eq!(command_word("\"a b\" c"), Some("a b"));
        assert_eq!(command_word("a\\ b c"), Some("a\\ b"));
        assert_eq!(command_word("\"$A\"/b c"), Some("\"$A\"/b"));
        assert_eq!(command_word("${A:-b c}/d; e"), Some("${A:-b c}/d"));
        assert_eq!(command_word("A='x y' app"), Some("app"));
        assert_eq!(command_word("'a;b' c"), Some("a;b"));
        // The quotes around the whole word are not one pair.
        assert_eq!(command_word("\"a\"/\"b\""), Some("\"a\"/\"b\""));
    }

    #[test]
    fn a_variable_set_earlier_in_the_line_is_not_guessed() {
        assert_eq!(command_word("A=1; app"), Some("app"));
        assert_eq!(command_word("A=1 && app"), None);
        assert_eq!(command_word("A=1\napp"), Some("app"));
        assert_eq!(command_word("D=~/x; $D/scripts/a"), None);
        assert_eq!(
            command_word("D=~/x $HOME/scripts/a"),
            Some("$HOME/scripts/a")
        );
        assert_eq!(command_word("A=$(foo bar) app"), None);
    }

    #[test]
    fn words_expand_like_sh() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        std::env::set_var("OSD_TEST_WORD", "/w");
        std::env::set_var("OSD_TEST_SPACED", "/a b");
        std::env::set_var("OSD_TEST_EMPTY", "");
        std::env::remove_var("OSD_TEST_UNSET");
        let words = [
            "$OSD_TEST_WORD/x",
            "\"$OSD_TEST_WORD\"/x",
            "\"${OSD_TEST_WORD}/my scripts/x\"",
            "$OSD_TEST_WORD/my\\ scripts/x",
            "\"a\\b\\$c\\\"d\"",
            "'$OSD_TEST_WORD'/x",
            "\"$OSD_TEST_SPACED\"/x",
            "${OSD_TEST_UNSET:-$OSD_TEST_WORD/.config}/x",
            "\"${OSD_TEST_UNSET:-$OSD_TEST_WORD/.config}/x\"",
            "${OSD_TEST_WORD:-/other}/x",
            "${OSD_TEST_EMPTY:-/d}/x",
            "${OSD_TEST_EMPTY-/d}/x",
            "${OSD_TEST_UNSET-${OSD_TEST_UNSET:-/n}}/x",
            "$OSD_TEST_UNSET/x",
            "\"a\\}b\"",
            "${OSD_TEST_UNSET:-\"/a b\"}/x",
            "${OSD_TEST_UNSET:-/a\\ b}/x",
            "\"${OSD_TEST_UNSET:-/a b}/x\"",
        ];
        for word in words {
            // sh itself is the reference.
            let sh = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("printf %s {word}")])
                .output()
                .unwrap();
            assert_eq!(
                expand_word(word, 1024).as_deref(),
                Ok(&*String::from_utf8(sh.stdout).unwrap()),
                "{word}"
            );
        }
        for word in [
            "$(x)",
            "$",
            "`x`",
            "a*",
            "a?",
            "[a]",
            "~user/x",
            "$1",
            "${#A}",
            "${A%b}",
            "${A:=b}",
            "${A",
            "\"a",
            "'a",
            "$OSD_TEST_SPACED/x",
            "${A:-$(x)}",
            "${OSD_TEST_UNSET:-$OSD_TEST_WORD/x --flag}",
            "${OSD_TEST_UNSET-~/x\t--flag}",
            "${OSD_TEST_UNSET:-${OSD_TEST_EMPTY:-/x --flag}}",
        ] {
            assert_eq!(expand_word(word, 1024), Err(Unexpanded::Syntax), "{word}");
        }
        assert_eq!(expand_word("~/x", 9), Ok("~/x".to_string()));
        assert_eq!(expand_word("$OSD_TEST_WORD/x", 1), Err(Unexpanded::TooLong));
        let deep = format!("{}{}", "${A:-".repeat(100_000), "}".repeat(100_000));
        assert_eq!(expand_word(&deep, 1024), Err(Unexpanded::Syntax));
    }
}
