//! Shared local and SFTP selection rules. Matching never rewrites an OS path.
use crate::tr::transfer_controls as text;
use regex::bytes::{RegexSet, RegexSetBuilder};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

const MAX_LEN: usize = 1024;
const MAX_MASKS: usize = 64;

#[derive(Clone, Debug, Default)]
pub(crate) struct Options {
    include: Option<Arc<Masks>>,
    exclude: Option<Arc<Masks>>,
    pub skip_identical: bool,
    pub resume: bool,
}

#[derive(Debug)]
pub(crate) struct MaskError {
    pub field: usize,
    pub message: String,
}

impl Options {
    pub(crate) fn new(
        include: &str,
        exclude: &str,
        skip_identical: bool,
        resume: bool,
    ) -> Result<Self, MaskError> {
        Ok(Self {
            include: Masks::compile(include).map_err(|message| MaskError { field: 0, message })?,
            exclude: Masks::compile(exclude).map_err(|message| MaskError { field: 1, message })?,
            skip_identical,
            resume,
        })
    }

    pub(crate) fn filtered(&self) -> bool {
        self.include.is_some() || self.exclude.is_some()
    }

    pub(crate) fn patterns(&self) -> (&str, &str) {
        (
            self.include.as_ref().map_or("", |m| &m.input),
            self.exclude.as_ref().map_or("", |m| &m.input),
        )
    }

    /// The caller passes a file relative to the selected root, or the
    /// basename for a directly selected file. Exclusions take precedence.
    pub(crate) fn includes(&self, relative: &Path) -> bool {
        self.include.as_ref().is_none_or(|m| m.matches(relative))
            && self.exclude.as_ref().is_none_or(|m| {
                !m.matches(relative) && !relative.ancestors().skip(1).any(|p| m.matches(p))
            })
    }

    pub(crate) fn excludes_dir(&self, relative: &Path) -> bool {
        self.exclude.as_ref().is_some_and(|m| m.matches(relative))
    }
}

#[derive(Debug)]
struct Masks {
    input: String,
    text: RegexSet,
    raw: RegexSet,
}

impl Masks {
    fn compile(value: &str) -> Result<Option<Arc<Self>>, String> {
        if value.len() > MAX_LEN || value.chars().any(char::is_control) {
            return Err(text::INVALID_MASK.get().to_owned());
        }
        let input = value.trim();
        if input.is_empty() {
            return Ok(None);
        }
        let invalid = || text::INVALID_MASK.get().to_owned();
        let parts: Vec<_> = input
            .split([';', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty()
            || parts.len() > MAX_MASKS
            || parts.iter().any(|s| {
                s.trim_end_matches('/')
                    .split('/')
                    .any(|p| matches!(p, "" | "." | ".."))
            })
        {
            return Err(invalid());
        }
        let compile = |unicode: bool| {
            let patterns = parts.iter().map(|mask| glob(mask.trim_end_matches('/')));
            RegexSetBuilder::new(patterns)
                .case_insensitive(true)
                .unicode(unicode)
                .dot_matches_new_line(true)
                .size_limit(2 * 1024 * 1024)
                .dfa_size_limit(2 * 1024 * 1024)
                .build()
                .map_err(|_| invalid())
        };
        Ok(Some(Arc::new(Self {
            input: input.to_owned(),
            text: compile(true)?,
            raw: compile(false)?,
        })))
    }
    fn matches(&self, path: &Path) -> bool {
        if path.as_os_str().is_empty() {
            return false;
        }
        let bytes = path.as_os_str().as_bytes();
        if path.to_str().is_some() {
            self.text.is_match(bytes)
        } else {
            self.raw.is_match(bytes)
        }
    }
}

// '*' and '?' match within a component. A '**/' may match zero directories.
fn glob(mask: &str) -> String {
    let mut result = String::from(r"\A");
    if !mask.contains('/') {
        result.push_str("(?:.*/)?");
    }
    let mut chars = mask.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.next_if_eq(&'*').is_some() => {
                if chars.next_if_eq(&'/').is_some() {
                    result.push_str("(?:.*/)?");
                } else {
                    result.push_str(".*");
                }
            }
            '*' => result.push_str("[^/]*"),
            '?' => result.push_str("[^/]"),
            other => result.push_str(&regex::escape(&other.to_string())),
        }
    }
    result.push_str(r"\z");
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn neutral_options_do_not_change_simple_copy_or_move() {
        let o = Options::default();
        assert!(!o.filtered() && !o.resume && !o.skip_identical);
        assert!(o.includes(Path::new(".env")) && !o.excludes_dir(Path::new("target")));
    }
    #[test]
    fn masks_match_unicode_files_and_keep_directory_boundaries() {
        let o = Options::new(
            "src/**/*.rs; файл-?.txt, [literal].js",
            "tests; **/tmp; *.g.rs",
            true,
            true,
        )
        .unwrap();
        for path in [
            "src/a.rs",
            "src/dir/B.RS",
            "проект/Файл-я.TXT",
            "[literal].js",
        ] {
            assert!(o.includes(Path::new(path)), "{path}");
        }
        for path in [
            "other/src/b.rs",
            "src/tests/yes.rs",
            "src/a.g.rs",
            "src/a/tmp/x.rs",
            "файл-аб.txt",
            "literal.js",
        ] {
            assert!(!o.includes(Path::new(path)), "{path}");
        }
        assert!(!o.excludes_dir(Path::new("src")));
        assert!(o.excludes_dir(Path::new("deep/tests")));
        assert!(
            !Options::new("src/*.rs", "", false, false)
                .unwrap()
                .includes(Path::new("src/sub/item.rs"))
        );
        assert_eq!(o.patterns().1, "tests; **/tmp; *.g.rs");
    }
    #[test]
    fn invalid_masks_are_rejected_before_enqueue() {
        for value in [
            "../a",
            "/etc",
            ";;,",
            "a//b",
            "a\n",
            "\tb",
            "a/../b",
            "./foo",
            "a\nb",
            &"*".repeat(MAX_LEN + 1),
            &"a;".repeat(MAX_MASKS + 1),
        ] {
            assert_eq!(Options::new("", value, false, false).unwrap_err().field, 1);
            assert_eq!(Options::new(value, "", false, false).unwrap_err().field, 0);
        }
    }
    #[test]
    fn an_exclusion_wins_when_more_than_one_include_matches() {
        let o = Options::new(
            "**/*.rs; **/main.*",
            "cache; build/*; **/lib.rs",
            true,
            false,
        )
        .unwrap();
        for path in ["main.rs", "src/main.js", "a/b/main.rs", "src/build/x.rs"] {
            assert!(o.includes(Path::new(path)), "{path}");
        }
        for path in [
            "cache/main.rs",
            "src/cache/main.rs",
            "lib.rs",
            "src/LIB.RS",
            "build/sub/code.rs",
        ] {
            assert!(!o.includes(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn wildcard_does_not_convert_raw_names_to_replacement_characters() {
        let raw = Path::new(std::ffi::OsStr::from_bytes(b"bad-\xff.txt"));
        let o = Options::new("*.txt", "bad-�.txt", false, false).unwrap();
        assert!(o.includes(raw));
        assert!(!o.includes(Path::new("bad-�.txt")));
    }
}
