//! Application-level locale, shared by UI and background operation messages.
//! Keep static labels allocation-free. Format arguments are evaluated once.
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Ru,
    #[default]
    #[serde(other)]
    En,
}

static ENGLISH: AtomicBool = AtomicBool::new(true);

pub fn set(lang: Language) {
    ENGLISH.store(lang == Language::En, Ordering::Relaxed);
}

pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

/// Keep the key until render time so long-running operations follow language changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Message {
    en: &'static str,
    ru: &'static str,
}

impl Message {
    pub const fn new(en: &'static str, ru: &'static str) -> Self {
        Self { en, ru }
    }

    pub fn get(self) -> &'static str {
        if english() { self.en } else { self.ru }
    }

    pub const fn variants(self) -> [&'static str; 2] {
        [self.en, self.ru]
    }
}

impl Language {
    pub fn native_name(self) -> &'static str {
        match self {
            Self::En => crate::tr::language::ENGLISH.get(),
            Self::Ru => crate::tr::language::RUSSIAN.get(),
        }
    }
}
