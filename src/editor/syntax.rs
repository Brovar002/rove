//! Lightweight, display-only lexer. Checkpoints retain lexical state across
//! scroll jumps, while token storage scales with the viewport, not file size.
use super::buffer::Document;
use std::cell::RefCell;
use std::ops::Range;
use std::path::Path;

const CHECKPOINT: usize = 64;
const SLOTS: usize = 128;
const MAX_SPANS: usize = 2048;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Language {
    #[default]
    Plain,
    Rust,
    JavaScript,
    TypeScript,
    Python,
    Shell,
    C,
    Go,
    Json,
    Toml,
    Yaml,
    Sql,
}

impl Language {
    fn detect(path: &Path) -> Self {
        let file = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if matches!(
            file.as_str(),
            ".bashrc"
                | ".zshrc"
                | ".profile"
                | ".bash_profile"
                | ".zprofile"
                | "dockerfile"
                | ".env"
        ) {
            return Self::Shell;
        }
        match path
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase()
            .as_str()
        {
            "rs" => Self::Rust,
            "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
            "ts" | "tsx" | "mts" | "cts" => Self::TypeScript,
            "py" | "pyi" | "pyw" => Self::Python,
            "sh" | "zsh" | "bash" | "fish" => Self::Shell,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "m" | "mm" => Self::C,
            "go" => Self::Go,
            "json" | "jsonc" | "jsonl" => Self::Json,
            "toml" | "ini" | "cfg" => Self::Toml,
            "yml" | "yaml" => Self::Yaml,
            "sql" => Self::Sql,
            _ => Self::Plain,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Plain => crate::tr::editor_extra::PLAIN_TEXT.get(),
            Self::Rust => "Rust",
            Self::Python => "Python",
            Self::JavaScript => "JavaScript",
            Self::TypeScript => "TypeScript",
            Self::Shell => "Shell",
            Self::Go => "Go",
            Self::C => "C/C++",
            Self::Json => "JSON",
            Self::Toml => "TOML",
            Self::Yaml => "YAML",
            Self::Sql => "SQL",
        }
    }
    fn config(self) -> bool {
        matches!(self, Self::Json | Self::Toml | Self::Yaml)
    }
    fn slash_comments(self) -> bool {
        matches!(
            self,
            Self::Rust | Self::JavaScript | Self::TypeScript | Self::C | Self::Go | Self::Json
        )
    }
    fn word(self, token: &str, following: Option<u8>) -> Option<Tone> {
        let reserved = match self {
            Self::Rust => {
                "as async await break const continue crate dyn else enum extern fn for if impl in let loop match mod move mut pub ref return self static struct super trait type unsafe use where while yield"
            }
            Self::Python => {
                "and as assert async await break class continue def del elif else except finally for from global if import in is lambda match case nonlocal not or pass raise return try while with yield"
            }
            Self::JavaScript | Self::TypeScript => {
                "abstract as async await break case catch class const continue debugger declare default delete do else enum export extends finally for from function get if implements import in instanceof interface keyof let new of private protected public readonly return set static super switch this throw try type typeof var void while with yield"
            }
            Self::Shell => {
                "if then else elif fi in case esac for select while do done until function time return exit break continue export local readonly declare source set unset trap test echo printf"
            }
            Self::Go => {
                "break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var"
            }
            Self::C => {
                "auto break case catch class const constexpr continue default delete do else enum explicit extern for goto if inline namespace new override private protected public return sizeof static struct switch template this throw try typedef typename union using virtual volatile while"
            }
            Self::Sql => {
                "alter and as asc begin by case commit create delete desc distinct drop else end except exists from group having in index inner insert into is join left like limit not on or order outer primary right rollback select set table then union update values view when where with"
            }
            _ => "",
        };
        if self.config() && matches!(following, Some(b':' | b'=')) {
            return Some(Tone::Key);
        }
        if matches!(
            token,
            "true"
                | "false"
                | "null"
                | "True"
                | "False"
                | "nil"
                | "None"
                | "undefined"
                | "NULL"
                | "nullptr"
        ) {
            return Some(Tone::Literal);
        }
        if self.config() {
            return None;
        }
        if reserved.split_ascii_whitespace().any(|k| {
            if self == Self::Sql {
                k.eq_ignore_ascii_case(token)
            } else {
                k == token
            }
        }) {
            Some(Tone::Keyword)
        } else if matches!(
            token,
            "bool"
                | "char"
                | "str"
                | "int"
                | "long"
                | "short"
                | "unsigned"
                | "float"
                | "double"
                | "void"
                | "usize"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "f32"
                | "f64"
                | "number"
                | "string"
                | "boolean"
                | "any"
                | "unknown"
        ) || (self != Self::Sql && token.as_bytes()[0].is_ascii_uppercase())
        {
            Some(Tone::Type)
        } else if following == Some(b'(') || (self == Self::Rust && following == Some(b'!')) {
            Some(Tone::Function)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tone {
    Keyword,
    Type,
    Literal,
    Number,
    Function,
    Key,
    Comment,
    String,
}
#[derive(Clone, Debug)]
pub(super) struct Span {
    pub range: Range<usize>,
    tone: Tone,
}
impl Span {
    pub fn color(&self) -> u32 {
        match self.tone {
            Tone::Keyword | Tone::Key => super::ACCENT,
            Tone::Type => 0xbca3f1,
            Tone::Literal => 0xf2ab93,
            Tone::Number => super::WARM,
            Tone::Function => 0x85cacf,
            Tone::Comment => super::MUTED,
            Tone::String => 0x89debf,
        }
    }
}
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    #[default]
    Code,
    Block(u32),
    Quote(u8),
    Triple(u8),
    Raw(u8),
}

fn next_nonspace(src: &[u8]) -> Option<u8> {
    src.iter().find(|c| !c.is_ascii_whitespace()).copied()
}
fn word_byte(c: u8) -> bool {
    c == b'_' || c.is_ascii_alphanumeric() || c >= 128
}

// Each boundary is either ASCII or the start/end of a complete word. No
// bytes from inside a Unicode sequence are exposed as token boundaries.
fn scan(lang: Language, text: &str, mut state: State, mut emit: impl FnMut(Span)) -> State {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let c = b[i];
        if state == State::Code {
            if (lang.slash_comments() && b[i..].starts_with(b"//"))
                || (matches!(
                    lang,
                    Language::Python | Language::Shell | Language::Toml | Language::Yaml
                ) && c == b'#')
                || (lang == Language::Sql && b[i..].starts_with(b"--"))
            {
                emit(Span {
                    range: i..b.len(),
                    tone: Tone::Comment,
                });
                break;
            }
            if (lang.slash_comments() || lang == Language::Sql) && b[i..].starts_with(b"/*") {
                state = State::Block(1);
                i += 2;
            } else if matches!(lang, Language::Python | Language::Toml)
                && matches!(c, b'"' | b'\'')
                && b[i..].starts_with(&[c; 3])
            {
                state = State::Triple(c);
                i += 3;
            } else if lang == Language::Rust
                && c == b'r'
                && matches!(b.get(i + 1), Some(b'"' | b'#'))
            {
                let n = b[i + 1..].iter().take_while(|&&v| v == b'#').count();
                if n > 255 || b.get(i + n + 1) != Some(&b'"') {
                    i += 1;
                    continue;
                }
                state = State::Raw(n as u8);
                i += 2 + n;
            } else if c == b'"'
                || c == b'\''
                || (c == b'`'
                    && matches!(
                        lang,
                        Language::Go
                            | Language::JavaScript
                            | Language::TypeScript
                            | Language::Shell
                    ))
            {
                if c == b'\''
                    && lang == Language::Rust
                    && b.get(i + 1).is_some_and(|&c| word_byte(c))
                {
                    let end = i + 1 + b[i + 1..].iter().take_while(|&&v| word_byte(v)).count();
                    if b.get(end) != Some(&b'\'') {
                        emit(Span {
                            range: i..end,
                            tone: Tone::Type,
                        });
                        i = end;
                        continue;
                    }
                }
                state = State::Quote(c);
                i += 1;
            } else if c.is_ascii_digit() {
                i += 1;
                while i < b.len()
                    && (b[i].is_ascii_alphanumeric()
                        || b[i] == b'_'
                        || (b[i] == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)))
                {
                    i += 1;
                }
                emit(Span {
                    range: start..i,
                    tone: Tone::Number,
                });
                continue;
            } else if word_byte(c) {
                i += 1;
                while i < b.len() && (word_byte(b[i]) || (lang.config() && b[i] == b'-')) {
                    i += 1;
                }
                if let Some(tone) = lang.word(&text[start..i], next_nonspace(&b[i..])) {
                    emit(Span {
                        range: start..i,
                        tone,
                    });
                }
                continue;
            } else {
                i += 1;
                continue;
            }
        }
        let block = matches!(state, State::Block(_));
        while i < b.len() {
            let rest = &b[i..];
            match state {
                State::Block(n) if rest.starts_with(b"*/") => {
                    state = if n == 1 {
                        State::Code
                    } else {
                        State::Block(n - 1)
                    };
                    i += 2;
                }
                State::Block(n) if lang == Language::Rust && rest.starts_with(b"/*") => {
                    state = State::Block(n + 1);
                    i += 2;
                }
                State::Triple(q) if rest.starts_with(&[q; 3]) => {
                    state = State::Code;
                    i += 3;
                }
                State::Raw(n)
                    if b[i] == b'"'
                        && rest[1..]
                            .iter()
                            .take(n as usize)
                            .filter(|&&c| c == b'#')
                            .count()
                            == n as usize =>
                {
                    state = State::Code;
                    i += 1 + n as usize;
                }
                State::Quote(q) if b[i] == q => {
                    state = State::Code;
                    i += 1;
                }
                State::Quote(_) | State::Triple(_) if b[i] == b'\\' => i = (i + 2).min(b.len()),
                _ => i += 1,
            }
            if state == State::Code {
                break;
            }
        }
        let tone = if block {
            Tone::Comment
        } else if lang.config() && matches!(next_nonspace(&b[i..]), Some(b':' | b'=')) {
            Tone::Key
        } else {
            Tone::String
        };
        emit(Span {
            range: start..i,
            tone,
        });
    }
    match state {
        State::Quote(q) if q != b'`' && lang != Language::Shell => State::Code,
        other => other,
    }
}

struct Row {
    index: usize,
    after: State,
    spans: Vec<Span>,
}
#[derive(Default)]
struct Cache {
    rows: Vec<Option<Row>>,
    starts: Vec<State>,
}

#[derive(Default)]
pub(super) struct Highlighter {
    language: Language,
    cache: RefCell<Cache>,
}
impl Highlighter {
    pub fn new(path: &Path) -> Self {
        Self {
            language: Language::detect(path),
            cache: Default::default(),
        }
    }
    pub fn name(&self) -> &'static str {
        self.language.name()
    }

    pub fn invalidate(&mut self, first: usize) {
        let cache = self.cache.get_mut();
        cache.starts.truncate(first / CHECKPOINT + 1);
        for slot in &mut cache.rows {
            if slot.as_ref().is_some_and(|row| row.index >= first) {
                *slot = None;
            }
        }
    }

    pub fn with_spans<T>(
        &self,
        doc: &Document,
        index: usize,
        apply: impl FnOnce(&[Span]) -> T,
    ) -> T {
        if self.language == Language::Plain {
            return apply(&[]);
        }
        let mut cache = self.cache.borrow_mut();
        if cache.rows.is_empty() {
            cache.rows.resize_with(SLOTS, || None);
            cache.starts.push(State::Code);
        }
        let slot = index % SLOTS;
        if let Some(row) = &cache.rows[slot]
            && row.index == index
        {
            return apply(&row.spans);
        }
        let checkpoint = (index / CHECKPOINT).min(cache.starts.len() - 1);
        let mut state = cache.starts[checkpoint];
        if index > 0
            && let Some(previous) = &cache.rows[(index - 1) % SLOTS]
            && previous.index + 1 == index
        {
            state = previous.after;
        } else {
            for n in checkpoint * CHECKPOINT..index {
                state = scan(self.language, &doc.text[doc.line(n)], state, |_| {});
                if n + 1 == cache.starts.len() * CHECKPOINT {
                    cache.starts.push(state);
                }
            }
        }
        let mut spans = Vec::new();
        let after = scan(self.language, &doc.text[doc.line(index)], state, |s| {
            if spans.len() < MAX_SPANS {
                spans.push(s);
            }
        });
        if index + 1 == cache.starts.len() * CHECKPOINT {
            cache.starts.push(after);
        }
        let row = cache.rows[slot].insert(Row {
            index,
            spans,
            after,
        });
        apply(&row.spans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::buffer::Selection;

    fn document(name: &str, text: &str) -> Document {
        let mut doc = Document::open(text, 1).unwrap();
        doc.syntax = Highlighter::new(Path::new(name));
        doc
    }

    fn tokens(doc: &Document, line: usize) -> Vec<(&str, Tone)> {
        let text = &doc.text[doc.line(line)];
        doc.syntax.with_spans(doc, line, |spans| {
            let mut last = 0;
            spans
                .iter()
                .map(|span| {
                    assert!(!span.range.is_empty() && span.range.start >= last);
                    last = span.range.end;
                    (&text[span.range.clone()], span.tone)
                })
                .collect()
        })
    }

    #[test]
    fn language_tokens_respect_quoted_comment_markers_and_non_ascii_names() {
        use Tone::*;
        for (name, line, expected) in [
            (
                "main.rs",
                "fn привет(x: u8) { let a = \"//\"; } // ok",
                vec![
                    ("fn", Keyword),
                    ("привет", Function),
                    ("u8", Type),
                    ("let", Keyword),
                    ("\"//\"", String),
                    ("// ok", Comment),
                ],
            ),
            (
                "script.py",
                "def f(): return '#'",
                vec![
                    ("def", Keyword),
                    ("f", Function),
                    ("return", Keyword),
                    ("'#'", String),
                ],
            ),
            (
                "file.TS",
                "const x: number = 42",
                vec![("const", Keyword), ("number", Type), ("42", Number)],
            ),
            (
                "settings.json",
                r#"{"key": "yes", "on": true}"#,
                vec![
                    ("\"key\"", Key),
                    ("\"yes\"", String),
                    ("\"on\"", Key),
                    ("true", Literal),
                ],
            ),
            (
                "config.yaml",
                "clé-1: 9 # note",
                vec![("clé-1", Key), ("9", Number), ("# note", Comment)],
            ),
            (
                "data.toml",
                "name = \"foo\"",
                vec![("name", Key), ("\"foo\"", String)],
            ),
            (
                "run.sh",
                "echo '# ok' # note",
                vec![("echo", Keyword), ("'# ok'", String), ("# note", Comment)],
            ),
            (
                "query.sql",
                "SELECT a FROM account -- x",
                vec![("SELECT", Keyword), ("FROM", Keyword), ("-- x", Comment)],
            ),
            ("plain.txt", "fn test() { return false; }", vec![]),
        ] {
            assert_eq!(tokens(&document(name, line), 0), expected, "{name}");
        }
    }

    #[test]
    fn multiline_constructs_recover_on_closing_delimiter() {
        use Tone::*;
        for (name, lines, closing) in [
            (
                "main.rs",
                "let a = r#\"x\n/* inside */\n\"#; let x = 1;",
                "\"#",
            ),
            ("main.py", "x = \"\"\"x\n# inside\n\"\"\"; return", "\"\"\""),
            ("main.js", "const template = `x\n// inside\n`; true", "`"),
        ] {
            let doc = document(name, lines);
            assert_eq!(tokens(&doc, 1), [(&doc.text[doc.line(1)], String)]);
            assert_eq!(tokens(&doc, 2)[0], (closing, String));
            assert!(tokens(&doc, 2).len() > 1);
        }
    }

    #[test]
    fn jumping_across_blocks_and_undo_invalidates_only_affected_lines() {
        let text = format!(
            "/* /* */\n{}*/\nfn run() {{}}",
            "let x = true;\r\n".repeat(CHECKPOINT * 4)
        );
        let mut doc = document("example.rs", &text);
        let row = CHECKPOINT * 3;
        assert_eq!(tokens(&doc, row), [("let x = true;", Tone::Comment)]);
        assert_eq!(tokens(&doc, doc.rows() - 1)[0], ("fn", Tone::Keyword));
        doc.replace(0..2, "//".into(), Selection::at(2)).unwrap();
        assert_eq!(tokens(&doc, row)[0], ("let", Tone::Keyword));
        doc.undo(false);
        assert_eq!(tokens(&doc, row)[0].1, Tone::Comment);
        doc.undo(true);
        assert_eq!(tokens(&doc, row)[0].1, Tone::Keyword);
        assert_eq!(doc.syntax.cache.borrow().rows.len(), SLOTS);
    }

    #[test]
    fn pathological_lines_keep_scanning_without_unbounded_paint_runs() {
        let doc = document("main.rs", &format!("{} /*\ninside", "1 ".repeat(10_000)));
        assert_eq!(tokens(&doc, 0).len(), MAX_SPANS);
        assert_eq!(tokens(&doc, 1), [("inside", Tone::Comment)]);
    }
}
