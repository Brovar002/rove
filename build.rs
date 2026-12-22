//! Compile the message catalogs into static labels and checked format functions.
//! No locale file access or template parsing is needed at runtime.
use serde::de::{Deserialize, Deserializer, Error, MapAccess, Visitor};
use std::collections::BTreeMap;
use std::fmt::{self, Write};
use std::{env, fs, marker::PhantomData, path::PathBuf};

// A normal JSON map silently accepts the last value of a duplicate key.
struct UniqueMap<T>(BTreeMap<String, T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for UniqueMap<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Object<T> {
            type Value = UniqueMap<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with unique snake_case keys")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = BTreeMap::new();
                while let Some((key, value)) = map.next_entry::<String, T>()? {
                    if !identifier(&key) || entries.insert(key.clone(), value).is_some() {
                        return Err(A::Error::custom(format!("invalid or duplicate key: {key}")));
                    }
                }
                Ok(UniqueMap(entries))
            }
        }
        deserializer.deserialize_map(Object(PhantomData))
    }
}

fn identifier(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

type Catalog = BTreeMap<String, UniqueMap<String>>;

fn load(path: &str) -> Catalog {
    println!("cargo:rerun-if-changed={path}");
    let bytes = fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_slice::<UniqueMap<UniqueMap<String>>>(&bytes)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .0
}

fn check_keys<T>(group: &str, en: &BTreeMap<String, T>, ru: &BTreeMap<String, T>) {
    for key in en.keys().chain(ru.keys()) {
        assert!(en.contains_key(key), "{group}{key} missing in en.json");
        assert!(ru.contains_key(key), "{group}{key} missing in ru.json");
    }
}

// Use %{name} for substitutions. Single braces in user-facing examples are literal.
fn template(key: &str, message: &str) -> (String, std::collections::BTreeSet<String>) {
    assert!(!message.trim().is_empty(), "{key}: empty translation");
    let mut args = std::collections::BTreeSet::new();
    let mut output = String::new();
    let mut rest = message;
    loop {
        let (literal, tail) = rest.split_once("%{").unwrap_or((rest, ""));
        output.push_str(&literal.replace('{', "{{").replace('}', "}}"));
        if literal.len() == rest.len() {
            break;
        }
        let (name, suffix) = tail
            .split_once('}')
            .unwrap_or_else(|| panic!("{key}: unclosed field"));
        assert!(identifier(name), "{key}: invalid field {name:?}");
        args.insert(name.to_owned());
        write!(output, "{{{name}}}").unwrap();
        rest = suffix;
    }
    (output, args)
}

// Only translate the built-in shortcut hints, never paths or user input.
fn catalog(lang: &str, target: &str) -> Catalog {
    let mut catalog = load(&format!("locales/{lang}.json"));
    for (group, UniqueMap(native)) in load(&format!("locales/{target}.{lang}.json")) {
        let messages = &mut catalog.get_mut(&group).expect("unknown platform group").0;
        messages.extend(native);
    }
    if target == "linux" {
        for UniqueMap(messages) in catalog.values_mut() {
            for message in messages.values_mut() {
                if message.contains(['⌘', '⌃', '⌥', '⇧']) {
                    *message = message
                        .replace("⇧⌘", "⌘⇧")
                        .replace("⌘⌫", "Ctrl+Shift+⌫")
                        .replace(['⌘', '⌃'], "Ctrl+")
                        .replace('⌥', "Alt+")
                        .replace("⇧ ", "Shift ")
                        .replace('⇧', "Shift+");
                }
            }
        }
    }
    catalog
}

fn main() {
    let os = env::var("CARGO_CFG_TARGET_OS").expect("Cargo target OS");
    let en = catalog("en", &os);
    let ru = catalog("ru", &os);
    check_keys("", &en, &ru);
    let mut code = String::new();
    for (group, UniqueMap(messages)) in en {
        let translations = &ru[&group].0;
        check_keys(&format!("{group}."), &messages, translations);
        writeln!(code, "pub(crate) mod {group} {{").unwrap();
        for (key, english) in messages {
            let id = format!("{group}.{key}");
            let russian = &translations[&key];
            let (en_format, fields) = template(&id, &english);
            let (ru_format, other) = template(&id, russian);
            assert_eq!(fields, other, "{id}: placeholders differ between locales");
            if fields.is_empty() {
                let constant = key.to_ascii_uppercase();
                writeln!(code, "pub(crate) const {constant}: crate::i18n::Message = crate::i18n::Message::new({english:?}, {russian:?});").unwrap();
            } else {
                let body = if en_format == ru_format {
                    format!("format!({en_format:?})")
                } else {
                    format!(
                        "if crate::i18n::english() {{ format!({en_format:?}) }}
                        else {{ format!({ru_format:?}) }}"
                    )
                };
                if fields.len() == 1 {
                    let field = fields.first().unwrap();
                    writeln!(code, "pub(crate) fn {key}({field}: &dyn std::fmt::Display) -> String {{ {body} }}").unwrap();
                } else {
                    // Named fields keep arguments unambiguous even if both translations are reordered.
                    let name: String = key
                        .split('_')
                        .filter(|s| !s.is_empty())
                        .map(|w| w[..1].to_uppercase() + &w[1..])
                        .collect();
                    writeln!(code, "pub(crate) struct {name}<'a> {{").unwrap();
                    for field in &fields {
                        writeln!(code, "pub {field}: &'a dyn std::fmt::Display,").unwrap();
                    }
                    let names = fields.into_iter().collect::<Vec<_>>().join(", ");
                    writeln!(
                        code,
                        "}} impl {name}<'_> {{
                        pub(crate) fn render(self) -> String {{
                            let Self {{ {names} }} = self;
                            {body}
                        }}
                    }}"
                    )
                    .unwrap();
                }
            }
        }
        code.push_str("}\n");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("messages.rs"), code).unwrap();
}
