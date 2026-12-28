//! Boundaries and byte offsets belong to the source file. Replacement
//! characters and expanded tabs only affect the display.
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Codec {
    Utf8,
    Windows1251,
    Koi8R,
    Utf16Le,
    Utf16Be,
}

impl Codec {
    pub const CHOICES: [Option<Self>; 6] = [
        None,
        Some(Self::Utf8),
        Some(Self::Windows1251),
        Some(Self::Koi8R),
        Some(Self::Utf16Le),
        Some(Self::Utf16Be),
    ];

    pub fn detect(prefix: &[u8]) -> Self {
        match prefix {
            [0xff, 0xfe, ..] => Self::Utf16Le,
            [0xfe, 0xff, ..] => Self::Utf16Be,
            _ => Self::Utf8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Windows1251 => "Windows-1251",
            Self::Koi8R => "KOI8-R",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
        }
    }

    fn unit(self, bytes: &[u8], at: usize) -> Option<u16> {
        let pair = *bytes.get(at..)?.first_chunk()?;
        Some(if self == Self::Utf16Le {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        })
    }

    /// The window starts at an even file offset. Move a cut forward past
    /// any scalar crossing it, applying the same rule to both pages.
    pub fn align(self, bytes: &[u8], at: usize) -> usize {
        let at = at.min(bytes.len());
        match self {
            Self::Utf8 => {
                for start in at.saturating_sub(3)..at {
                    let len = match bytes[start] {
                        0xc2..=0xdf => 2,
                        0xe0..=0xef => 3,
                        0xf0..=0xf4 => 4,
                        _ => continue,
                    };
                    let end = start + len;
                    if end > at
                        && end <= bytes.len()
                        && std::str::from_utf8(&bytes[start..end]).is_ok()
                    {
                        return end;
                    }
                }
                at
            }
            Self::Utf16Le | Self::Utf16Be => {
                let at = at.next_multiple_of(2).min(bytes.len());
                if at >= 2
                    && matches!(self.unit(bytes, at - 2), Some(0xd800..=0xdbff))
                    && matches!(self.unit(bytes, at), Some(0xdc00..=0xdfff))
                {
                    at + 2
                } else {
                    at
                }
            }
            Self::Windows1251 | Self::Koi8R => at,
        }
    }

    pub fn bom(self, bytes: &[u8]) -> usize {
        match (self, bytes) {
            (Self::Utf8, [0xef, 0xbb, 0xbf, ..]) => 3,
            (Self::Utf16Le, [0xff, 0xfe, ..]) | (Self::Utf16Be, [0xfe, 0xff, ..]) => 2,
            _ => 0,
        }
    }

    pub fn decode(self, bytes: &[u8]) -> (Cow<'_, str>, bool) {
        let codec = match self {
            Self::Utf8 => {
                let text = String::from_utf8_lossy(bytes);
                let lossy = matches!(text, Cow::Owned(_));
                return (text, lossy);
            }
            Self::Windows1251 => encoding_rs::WINDOWS_1251,
            Self::Koi8R => encoding_rs::KOI8_R,
            Self::Utf16Le => encoding_rs::UTF_16LE,
            Self::Utf16Be => encoding_rs::UTF_16BE,
        };
        codec.decode_without_bom_handling(bytes)
    }

    /// Convert a regex match boundary in a decoded window to a file offset.
    pub fn offset(self, bytes: &[u8], text: &str, pos: usize, lossy: bool) -> usize {
        match self {
            Self::Utf8 if !lossy => pos,
            Self::Utf8 => {
                let mut left = pos;
                let mut raw = 0;
                for chunk in bytes.utf8_chunks() {
                    if left <= chunk.valid().len() {
                        return raw + left;
                    }
                    left = left.saturating_sub(
                        chunk.valid().len() + char::REPLACEMENT_CHARACTER.len_utf8(),
                    );
                    raw += chunk.valid().len() + chunk.invalid().len();
                }
                bytes.len()
            }
            Self::Utf16Le | Self::Utf16Be => {
                (text[..pos].encode_utf16().count() * 2).min(bytes.len())
            }
            Self::Windows1251 | Self::Koi8R => text[..pos].chars().count(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Codec;
    #[test]
    fn source_offsets_preserve_replacements_and_surrogates() {
        let bytes = b"\xe1\x80a\xffb";
        let (s, lossy) = Codec::Utf8.decode(bytes);
        assert!(lossy);
        assert_eq!(
            Codec::Utf8.offset(bytes, &s, s.find('b').unwrap(), lossy),
            4
        );
        for codec in [Codec::Utf16Le, Codec::Utf16Be] {
            let bytes = "a🦀b"
                .encode_utf16()
                .flat_map(|u| {
                    if codec == Codec::Utf16Le {
                        u.to_le_bytes()
                    } else {
                        u.to_be_bytes()
                    }
                })
                .collect::<Vec<_>>();
            assert_eq!(codec.align(&bytes, 3), 6);
            assert_eq!(codec.align(&bytes, 4), 6);
            let (s, lossy) = codec.decode(&bytes);
            assert_eq!(codec.offset(&bytes, &s, s.find('b').unwrap(), lossy), 6);
        }
    }

    #[test]
    fn russian_legacy_charsets_do_not_guess_or_lose_offsets() {
        for (codec, enc) in [
            (Codec::Windows1251, encoding_rs::WINDOWS_1251),
            (Codec::Koi8R, encoding_rs::KOI8_R),
        ] {
            let (bytes, _, _) = enc.encode("Привет!");
            let (text, lossy) = codec.decode(&bytes);
            assert_eq!(text, "Привет!");
            assert!(!lossy);
            assert_eq!(codec.offset(&bytes, &text, 12, false), 6);
        }
    }
}
