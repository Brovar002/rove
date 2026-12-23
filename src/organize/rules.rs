//! Parse folder rules once per edit. File metadata can supply text, never path syntax.
use crate::{
    files::FileKind,
    metadata::{self, Facts},
    tr::{bulk, organize as tr},
};
use regex::{Regex, RegexBuilder};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Layout {
    Downloads,
    Photos,
    Documents,
    Music,
}

impl Layout {
    pub(super) const CHOICES: [Self; 4] =
        [Self::Downloads, Self::Photos, Self::Documents, Self::Music];
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Downloads => tr::DOWNLOADS.get(),
            Self::Photos => tr::PHOTOS.get(),
            Self::Documents => tr::DOCUMENTS.get(),
            Self::Music => tr::MUSIC.get(),
        }
    }

    pub(super) fn values(self) -> [String; 2] {
        let typed = || format!("{}/{{type}}/{{name}}{{ext}}", self.label());
        match self {
            Self::Downloads => ["{kind}/{name}{ext}".into(), "*".into()],
            Self::Photos => [
                "{year}/{month}/{date}_{time}_{n:03}{ext}".into(),
                metadata::PHOTO_SUFFIXES.iter().map(|suffix| format!("*.{suffix}")).collect::<Vec<_>>().join(","),
            ],
            Self::Documents => [
                typed(),
                "*.pdf,*.txt,*.rtf,*.doc,*.docx,*.xls,*.xlsx,*.ppt,*.pptx,*.csv,*.tsv,*.odt,*.ods,*.odp,*.pages,*.numbers,*.key,*.md,*.epub".into(),
            ],
            Self::Music => [
                typed(),
                "*.mp3,*.flac,*.wav,*.m4a,*.ogg,*.aac,*.aif,*.aiff,*.opus,*.wma,*.alac".into(),
            ],
        }
    }
}

fn category(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Image => tr::PHOTOS.get(),
        FileKind::Document => tr::DOCUMENTS.get(),
        FileKind::Audio => tr::MUSIC.get(),
        FileKind::Video => tr::VIDEOS.get(),
        FileKind::Archive => tr::ARCHIVES.get(),
        FileKind::Code => tr::CODE.get(),
        _ => tr::OTHER.get(),
    }
}

fn mask(value: &str) -> Result<Regex, &'static str> {
    let bad = tr::MASK_ERROR.get();
    if value.len() > 2048 || value.contains('/') {
        return Err(bad);
    }
    let mut patterns = Vec::new();
    for pattern in value
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        patterns.push(
            regex::escape(pattern)
                .replace("\\*", ".*")
                .replace("\\?", "."),
        );
    }
    if patterns.is_empty() {
        patterns.push(".*".into());
    }
    RegexBuilder::new(&format!(r"\A(?:{})\z", patterns.join("|")))
        .case_insensitive(true)
        .dot_matches_new_line(true)
        .size_limit(1024 * 1024)
        .build()
        .map_err(|_| bad)
}

enum Field {
    Text(String),
    Name,
    Ext,
    Type,
    Kind,
    Number(usize),
    Metadata(String),
}

pub(super) struct Rule {
    parts: Vec<Vec<Field>>,
    mask: Regex,
    metadata: bool,
    dates: bool,
}

fn valid(part: &str) -> bool {
    !part.trim().is_empty()
        && !matches!(part, "." | "..")
        && !part.contains('/')
        && !part
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        && !crate::files::protected_entry(OsStr::new(part))
}

impl Rule {
    pub fn parse(pattern: &str, filter: &str) -> Result<Self, &'static str> {
        let bad = tr::PATH_ERROR.get();
        if pattern.len() > 4096 || !(2..=32).contains(&pattern.split('/').count()) {
            return Err(bad);
        }
        let mut metadata = false;
        let mut dates = false;
        let mut parts = Vec::new();
        for part in pattern.split('/') {
            if !valid(part) {
                return Err(bad);
            }
            let mut fields = Vec::new();
            let mut rest = part;
            while !rest.is_empty() {
                let (literal, tail) = rest.split_once('{').unwrap_or((rest, ""));
                if literal.contains('}') {
                    return Err(tr::FIELD_ERROR.get());
                }
                if !literal.is_empty() {
                    fields.push(Field::Text(literal.to_string()));
                }
                if literal.len() == rest.len() {
                    break;
                }
                let (tag, next) = tail.split_once('}').ok_or(bulk::UNCLOSED_FIELD.get())?;
                rest = next;
                fields.push(match tag {
                    "name" => Field::Name,
                    "ext" => Field::Ext,
                    "type" => Field::Type,
                    "kind" => Field::Kind,
                    "n" => Field::Number(1),
                    n if n.starts_with("n:") => Field::Number(
                        n[2..]
                            .parse::<usize>()
                            .ok()
                            .filter(|v| (1..=12).contains(v))
                            .ok_or(bulk::INVALID_DIGITS.get())?,
                    ),
                    k if metadata::is_field(k) => {
                        metadata = true;
                        dates |= metadata::uses_capture_date(k);
                        Field::Metadata(k.to_owned())
                    }
                    _ => return Err(tr::FIELD_ERROR.get()),
                });
            }
            parts.push(fields);
        }
        Ok(Self {
            parts,
            mask: mask(filter)?,
            metadata,
            dates,
        })
    }

    pub fn matches(&self, name: &str) -> bool {
        self.mask.is_match(name)
    }

    pub fn uses_metadata(&self) -> bool {
        self.metadata
    }

    pub fn render(
        &self,
        path: &Path,
        kind: FileKind,
        n: usize,
    ) -> Result<(PathBuf, bool, bool), &'static str> {
        let original = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(bulk::INVALID_NAME_ENCODING.get())?;
        let (stem, ext) = original
            .rfind('.')
            .filter(|&i| i > 0 && i + 1 < original.len())
            .map_or((original, ""), |i| original.split_at(i));
        let facts = if self.metadata {
            Some(Facts::read(path).map_err(|_| tr::METADATA_MISSING.get())?)
        } else {
            None
        };
        let mut result = PathBuf::new();
        for part in &self.parts {
            let mut name = String::new();
            for field in part {
                match field {
                    Field::Text(s) => name.push_str(s),
                    Field::Name => name.push_str(stem),
                    Field::Ext => name.push_str(ext),
                    Field::Type => {
                        if ext.is_empty() {
                            name.push_str(tr::NO_TYPE.get())
                        } else {
                            name.push_str(&ext[1..].to_ascii_uppercase())
                        }
                    }
                    Field::Kind => name.push_str(category(kind)),
                    Field::Number(width) => name.push_str(&format!("{n:0width$}")),
                    Field::Metadata(k) => {
                        let text = facts
                            .as_ref()
                            .and_then(|facts| facts.value(k))
                            .ok_or(tr::METADATA_MISSING.get())?;
                        if !valid(&text) {
                            return Err(tr::PATH_ERROR.get());
                        }
                        name.push_str(&text);
                    }
                }
                if name.len() > 1023 {
                    return Err(bulk::NAME_TOO_LONG.get());
                }
            }
            if !valid(&name) {
                return Err(tr::PATH_ERROR.get());
            }
            #[cfg(target_os = "linux")]
            if name.len() > 255 {
                return Err(bulk::NAME_TOO_LONG.get());
            }
            if name.encode_utf16().count() > 255 {
                return Err(bulk::NAME_TOO_LONG.get());
            }
            result.push(name);
        }
        if result.as_os_str().len() > 4096 {
            return Err(tr::PATH_ERROR.get());
        }
        Ok((
            result,
            self.dates && facts.as_ref().is_some_and(|f| !f.captured()),
            facts.as_ref().is_some_and(Facts::unknown_format),
        ))
    }
}
