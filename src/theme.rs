//! Theme colors for application chrome. Terminal ANSI pixels and file previews
//! are deliberately left as-is. The GPUI thread paints all windows together.
use serde::{Deserialize, Serialize};
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Theme {
    Dusk,
    Pine,
    #[default]
    #[serde(other)]
    Arch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Density {
    Compact,
    Spacious,
    #[default]
    #[serde(other)]
    Classic,
}
impl Density {
    pub fn height(self) -> f32 {
        match self {
            Self::Compact => 21.,
            Self::Classic => 25.,
            Self::Spacious => 30.,
        }
    }
}

thread_local! { static CURRENT: Cell<Theme> = const { Cell::new(Theme::Arch) }; }
pub fn set(value: Theme) {
    CURRENT.set(value);
}

// Each row gives the same role across the three palettes.
// The original colors act as keys, so existing UI surfaces share this palette.
impl Theme {
    pub(crate) fn resolve(self, key: u32) -> u32 {
        let options = match key {
            0x101419 => [0x0b1016, 0x13121d, 0x0c1517], // window
            0x151b21 => [0x131a22, 0x1d1b29, 0x131f21], // panels
            0x1b252e | 0x1d2831 | 0x1e2b35 => [0x1a2530, 0x272338, 0x1c2d30], // raised
            0x303f4b | 0x354854 => [0x2d394a, 0x39364e, 0x2b4143], // rules
            0x24313b => [0x212c39, 0x302b40, 0x203235], // thin dividers
            0xd6e0e8 => [0xdbe4f1, 0xe7e2f5, 0xdbece8],
            0x8293a1 | 0x8c9fad => [0x90a1b7, 0xa39cb8, 0x8ea9a6],
            0x9db7c7 => [0xb4c5dc, 0xc3b9dd, 0xb5cfc9],
            0x62b5df | 0x69b7e3 => [0x63c6fa, 0xbca3ff, 0x58d7bc],
            0x1793d1 => [0x239ed9, 0x9875e5, 0x27ad98],
            0x355365 | 0x476479 | 0x4a6070 => [0x3e617d, 0x645480, 0x395f60],
            0xc3dce8 => [0x75d0fb, 0xcdbaff, 0x81e3c9],
            0x14212a => [0x0a2031, 0x21172e, 0x0b2825],
            0x253441 | 0x202c36 | 0x1c2a35 | 0x1b2a34 => [0x202e3f, 0x302944, 0x223839],
            0x1b2832 | 0x223542 | 0x192a36 | 0x253b4b | 0x1c3746 => [0x22374b, 0x3a3051, 0x234340],
            0x18394b => [0x19384b, 0x3a3051, 0x20433e], // current workspace
            0x183731 => [0x17332f, 0x293539, 0x223738], // repository
            0x89debf => [0x89debf, 0x9fe0c8, 0xa2e9cf], // branch label
            0x254556 | 0x294451 => [0x285472, 0x5c477e, 0x1f5951],
            0xd8d6ba => [0xffd485, 0xffce88, 0xf6d888],
            _ => return key,
        };
        options[match self {
            Self::Arch => 0,
            Self::Dusk => 1,
            Self::Pine => 2,
        }]
    }
}

#[inline]
pub fn value(key: u32) -> u32 {
    CURRENT.get().resolve(key)
}

#[inline]
pub fn rgb(key: u32) -> gpui::Rgba {
    gpui::rgb(value(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn luminance(c: u32) -> f64 {
        let channel = |shift: u32| {
            let v = ((c >> shift) & 255) as f64 / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }
    #[test]
    fn essential_text_contrast() {
        for theme in [Theme::Arch, Theme::Pine, Theme::Dusk] {
            for (fg, bg) in [
                (0xd6e0e8, 0x151b21),
                (0x8293a1, 0x151b21),
                (0x62b5df, 0x151b21),
                (0xc3dce8, 0x14212a),
                (0xd8d6ba, 0x151b21),
            ] {
                assert!(
                    (luminance(theme.resolve(fg)) + 0.05) / (luminance(theme.resolve(bg)) + 0.05)
                        >= 4.5,
                    "{theme:?} {fg:x}"
                );
            }
        }
    }
}
