//! One set of suffixes for the creation dialog, worker, reader and recovery.
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Format {
    Zip,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
}

impl Format {
    pub(crate) const ALL: [Self; 5] =
        [Self::Zip, Self::Tar, Self::TarGz, Self::TarBz2, Self::TarXz];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::TarBz2 => "TAR.BZ2",
            Self::TarXz => "TAR.XZ",
        }
    }

    fn suffixes(self) -> &'static [&'static str] {
        match self {
            Self::Zip => &[".zip"],
            Self::Tar => &[".tar"],
            Self::TarGz => &[".tar.gz", ".tgz"],
            Self::TarBz2 => &[".tar.bz2", ".tbz2", ".tbz"],
            Self::TarXz => &[".tar.xz", ".txz"],
        }
    }

    pub(crate) fn suffix(self) -> &'static str {
        self.suffixes()[0]
    }

    pub(crate) fn from_path(path: &Path) -> Option<Self> {
        Self::split(path.file_name()?.to_str()?).map(|(format, _)| format)
    }

    fn split(name: &str) -> Option<(Self, &str)> {
        for format in Self::ALL {
            for suffix in format.suffixes() {
                if let Some((stem, ext)) =
                    name.split_at_checked(name.len().saturating_sub(suffix.len()))
                    && ext.eq_ignore_ascii_case(suffix)
                {
                    return Some((format, stem));
                }
            }
        }
        None
    }

    pub(crate) fn next(self, reverse: bool) -> Self {
        let i = Self::ALL.iter().position(|f| *f == self).unwrap();
        let n = Self::ALL.len();
        Self::ALL[(i + if reverse { n - 1 } else { 1 }) % n]
    }

    pub(crate) fn replace_suffix(self, input: &str) -> String {
        let stem = Self::split(input).map_or(input, |(_, stem)| stem);
        format!("{stem}{}", self.suffix())
    }

    pub(crate) fn output_name(self, input: &str) -> Option<String> {
        let parsed = Self::split(input);
        let stem = parsed.map_or(input, |(_, stem)| stem);
        if matches!(stem.trim(), "" | "." | "..")
            || input.contains(['/', '\\', ':'])
            || input.chars().any(char::is_control)
        {
            return None;
        }
        // Keep a typed alias (such as .tgz) intact, including its case.
        Some(if parsed.is_some_and(|(format, _)| format == self) {
            input.to_owned()
        } else {
            self.replace_suffix(input)
        })
    }

    pub(crate) fn staged_name(self) -> String {
        format!("incoming{}", self.suffix())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cycling_replaces_the_whole_suffix_and_retains_the_stem() {
        let mut format = Format::Zip;
        let mut name = "План.東京.txt.zip".to_owned();
        for next in Format::ALL.into_iter().skip(1).chain([Format::Zip]) {
            assert_eq!(format.next(false), next);
            assert_eq!(next.next(true), format);
            name = next.replace_suffix(&name);
            assert_eq!(name, format!("План.東京.txt{}", next.suffix()));
            assert_eq!(Format::from_path(Path::new(&name)), Some(next));
            assert_eq!(next.output_name("План.東京.txt"), Some(name.clone()));
            format = next;
        }
        assert_eq!(
            Format::TarGz.output_name("Plan.TGZ").as_deref(),
            Some("Plan.TGZ")
        );
        assert_eq!(Format::Zip.replace_suffix("hi.TBZ2"), "hi.zip");
        assert_eq!(Format::TarXz.replace_suffix("photo.TxZ"), "photo.tar.xz");
        assert_eq!(Format::Tar.replace_suffix("é.文件"), "é.文件.tar");
    }

    #[test]
    fn malformed_names_and_empty_stems_cannot_be_submitted() {
        for invalid in [
            "",
            " ",
            "dir/name",
            "bad\0name",
            ".",
            "..",
            ".zip",
            ".TAR.GZ",
            ".txz",
        ] {
            assert_eq!(Format::Zip.output_name(invalid), None);
        }
    }
}
