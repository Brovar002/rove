//! Use a separate process to switch the global language without racing the
//! application tests that assert on English messages.
#[path = "../src/i18n.rs"]
mod i18n;
#[allow(dead_code)]
mod tr {
    include!(concat!(env!("OUT_DIR"), "/messages.rs"));
}

use i18n::Language;
use serde_json::Value;

#[test]
fn language_switch_updates_existing_labels_and_formats_named_fields() {
    let en: Value = serde_json::from_str(include_str!("../locales/en.json")).unwrap();
    let ru: Value = serde_json::from_str(include_str!("../locales/ru.json")).unwrap();
    let label = tr::agents::REFRESH_DIFF;
    assert_eq!(Language::default(), Language::En);
    assert_eq!(label.get(), en["agents"]["refresh_diff"]);
    assert_ne!(label.variants()[0], label.variants()[1]);

    for (language, messages) in [(Language::Ru, &ru), (Language::En, &en)] {
        i18n::set(language);
        assert_eq!(label.get(), messages["agents"]["refresh_diff"]);
        assert_eq!(Language::Ru.native_name(), ru["language"]["russian"]);
        assert_eq!(Language::En.native_name(), en["language"]["english"]);
        let field_hint = messages["bulk"]["unknown_field"].as_str().unwrap();
        let shortcut = if cfg!(target_os = "linux") {
            "Ctrl+J"
        } else {
            "⌘J"
        };
        assert_eq!(
            tr::bulk::UNKNOWN_FIELD.get(),
            field_hint.replace("⌘J", shortcut)
        );
        assert!(tr::bulk::UNKNOWN_FIELD.get().contains(shortcut));
        assert!(tr::rename_tools::FIELDS.get().contains(shortcut));
        for (group, title) in [
            ("duplicates", tr::duplicates::TITLE),
            ("organize", tr::organize::TITLE),
        ] {
            assert_eq!(title.get(), messages[group]["title"]);
        }
        assert_eq!(
            tr::operations::additional_errors(&23),
            messages["operations"]["additional_errors"]
                .as_str()
                .unwrap()
                .replace("%{count}", "23")
        );
        let status = tr::ssh::CHECK_COMMAND.get();
        assert_eq!(status, messages["ssh"]["check_command"]);
        assert!(status.contains("127"));
        assert_eq!(
            tr::ssh::Exit {
                host: &"test.example",
                status: &status,
            }
            .render(),
            messages["ssh"]["exit"]
                .as_str()
                .unwrap()
                .replace("%{host}", "test.example")
                .replace("%{status}", status)
        );
        assert_eq!(
            tr::panels::ItemCounts {
                files: &13,
                folders: &2
            }
            .render(),
            messages["panels"]["item_counts"]
                .as_str()
                .unwrap()
                .replace("%{files}", "13")
                .replace("%{folders}", "2")
        );
    }
}

#[test]
fn desktop_shortcuts_follow_the_target_in_both_languages() {
    for hint in tr::panels::QUICK_OPEN_HINT.variants() {
        let shortcut = if cfg!(target_os = "linux") {
            "Ctrl+P"
        } else {
            "⌘P"
        };
        assert!(hint.contains(shortcut));
    }
    for label in tr::panels::SHOW_IN_FINDER.variants() {
        assert_eq!(label.contains("Finder"), cfg!(target_os = "macos"));
    }
}
