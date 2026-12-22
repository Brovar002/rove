# Translating Rove

Rove starts in English and remembers the language selected in Settings. The shared catalogs are [en.json](../locales/en.json) and [ru.json](../locales/ru.json). Each is an object of groups containing named messages.

The build merges platform messages from [macOS English](../locales/macos.en.json), [macOS Russian](../locales/macos.ru.json), [Linux English](../locales/linux.en.json) and [Linux Russian](../locales/linux.ru.json) into the matching shared catalog. A platform can replace a label or provide a message for its own services. Use the same keys in both languages and keep platform-specific messages out of the other backend. The Linux build converts shortcut glyphs in message templates to text before inserting user values.

## Edit a translation

Find the same group and key in both catalogs. Keep the key stable when changing the wording. Preserve the named fields, shortcuts and intentional line breaks. A translator can move a field or reuse it. For literal braces, such as the rename pattern `{name}`, type the braces directly. Only `%{name}` represents a substitution.

Run `cargo check --locked` after editing. [The build script](../build.rs) checks duplicate keys, missing or empty translations and mismatched field names. It generates Rust code in Cargo's output directory. The running app does not load JSON files from disk. Rebuild the app to pick up a catalog edit.

## Add a message

Use lower-case snake_case for groups, keys and fields. Choose names that describe what the message does. Reuse an existing message if it means the same thing in the same context. Prefer complete sentences over fragments that force translators into a fixed word order.

- A static label such as `agents.refresh_diff` becomes `crate::tr::agents::REFRESH_DIFF.get()`. This returns a borrowed string. Long-running operations can store the `Message` constant and call `.get()` when drawing the status.
- A message with one field, such as `operations.additional_errors`, becomes `crate::tr::operations::additional_errors(&count)`. Values implement Rust's `Display` trait.
- A message with several fields gets a struct with named fields. For example, the `panels.item_counts` label uses the following expression.

```rust
crate::tr::panels::ItemCounts {
    folders: &counts.dirs,
    files: &counts.files,
}
.render()
```

Keep file names, shell output, provider responses and protocol identifiers intact. Use Unicode fixtures for tests that exercise file systems, editor offsets and text input. Keep source comments and contributor documentation in English.

## Check the UI

Switch languages with `⌘,` and inspect the same pane, operation and dialog in each language. Check narrow windows, keyboard hints, and messages with long file names. Restart to confirm the language choice persists. Adding a third language also requires extending the build script, [locale selection](../src/i18n.rs) and the language choices in Settings and Quick Open.
