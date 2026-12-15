//! Paths expand once as complete shell words. Rove still requires a separate Enter.
use super::SavedCommand;
use crate::tr::automation as text;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub(super) const MAX_COMMANDS: usize = 24;
const MAX_EXPANDED: usize = 32 * 1024;

#[derive(Clone, Copy)]
enum Slot {
    Cwd,
    Item,
    Selected,
    Other,
}

pub(super) fn validate(cmd: &SavedCommand) -> Result<(), &'static str> {
    if cmd.name.trim().is_empty() || cmd.name.len() > 128 || cmd.name.chars().any(char::is_control)
    {
        return Err(text::INVALID_NAME.get());
    }
    parse(&cmd.template, |_, _| Ok(())).map(|_| ())
}

fn parse(
    template: &str,
    mut emit: impl FnMut(&mut String, Slot) -> Result<(), &'static str>,
) -> Result<String, &'static str> {
    if template.trim().is_empty() || template.len() > 4096 || template.chars().any(char::is_control)
    {
        return Err(text::INVALID_COMMAND.get());
    }
    if !template.contains(['{', '}']) {
        return Ok(template.to_owned());
    }
    // Quoted/escaped placeholders and nested shell contexts would defeat
    // regular shell quoting. Keep templates with paths deliberately simple.
    let mut out = String::new();
    let mut quotes = None;
    let mut escaped = false;
    for (i, word) in template.split(' ').enumerate() {
        if i > 0 {
            if escaped && word.starts_with('{') {
                return Err(text::PLACEHOLDER_RULE.get());
            }
            out.push(' ');
            escaped = false;
        }
        let slot = match word {
            "{cwd}" => Some(Slot::Cwd),
            "{item}" => Some(Slot::Item),
            "{selected}" => Some(Slot::Selected),
            "{other}" => Some(Slot::Other),
            _ => None,
        };
        if let Some(slot) = slot {
            if quotes.is_some() || out.trim().is_empty() {
                return Err(text::PLACEHOLDER_RULE.get());
            }
            emit(&mut out, slot)?;
        } else {
            if word.contains(['{', '}', '\u{60}'])
                || word.contains("$(")
                || word.contains("<<")
                || word.contains("$'")
            {
                return Err(text::PLACEHOLDER_RULE.get());
            }
            for ch in word.chars() {
                if escaped {
                    escaped = false;
                } else if ch == '\\' && quotes != Some('\'') {
                    escaped = true;
                } else if quotes == Some(ch) {
                    quotes = None;
                } else if quotes.is_none() && matches!(ch, '\'' | '"') {
                    quotes = Some(ch);
                }
            }
            out.push_str(word);
        }
        if out.len() > MAX_EXPANDED {
            return Err(text::TOO_LONG.get());
        }
    }
    if quotes.is_some() || escaped {
        return Err(text::PLACEHOLDER_RULE.get());
    }
    Ok(out)
}

fn quote(out: &mut String, path: &Path) -> Result<(), &'static str> {
    let s = path
        .to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or_else(|| text::INVALID_PATH.get())?;
    if out.len().saturating_add(s.len()) > MAX_EXPANDED {
        return Err(text::TOO_LONG.get());
    }
    out.push('\'');
    out.push_str(&s.replace('\'', "'\\''"));
    out.push('\'');
    Ok(())
}

pub(super) fn expand(
    template: &str,
    cwd: &Path,
    item: Option<&Path>,
    selected: &HashSet<PathBuf>,
    other: Option<&Path>,
) -> Result<String, &'static str> {
    parse(template, |out, slot| match slot {
        Slot::Cwd => quote(out, cwd),
        Slot::Item => quote(out, item.ok_or_else(|| text::ITEM_REQUIRED.get())?),
        Slot::Other => quote(out, other.ok_or_else(|| text::OTHER_REQUIRED.get())?),
        Slot::Selected if selected.is_empty() => {
            quote(out, item.ok_or_else(|| text::ITEM_REQUIRED.get())?)
        }
        Slot::Selected => {
            if selected.len() > MAX_EXPANDED / 3 {
                return Err(text::TOO_LONG.get());
            }
            let mut paths: Vec<_> = selected.iter().collect();
            paths.sort_unstable();
            for (i, path) in paths.into_iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                quote(out, path)?;
            }
            Ok(())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arguments_are_sorted_quoted_and_expanded_only_once() {
        let item = Path::new("/tmp/it's $(echo test); * {other}");
        let marked = HashSet::from([PathBuf::from("/b \"foo\""), PathBuf::from("/a *")]);
        let result = expand(
            "printf '%s' {cwd} {item} {selected} {other}",
            Path::new("/foo bar"),
            Some(item),
            &marked,
            Some(Path::new("/dest")),
        )
        .unwrap();
        assert_eq!(
            shlex::split(&result).unwrap(),
            [
                "printf",
                "%s",
                "/foo bar",
                item.to_str().unwrap(),
                "/a *",
                "/b \"foo\"",
                "/dest"
            ]
        );
        assert_eq!(
            expand(
                "ls {selected}",
                Path::new("/"),
                Some(Path::new("/a b")),
                &HashSet::new(),
                None
            )
            .unwrap(),
            "ls '/a b'"
        );
    }
    #[test]
    fn missing_context_malformed_templates_and_unsafe_names_fail_closed() {
        for value in [
            "cat '{cwd}'",
            "cat \" {cwd} \"",
            "cat {unknown}",
            "cat {item}",
            "cat {other}",
            "cat {selected}",
            "cat {cwd}/suffix",
            "cat {cwd}\nfoo",
            "cat $(echo {cwd} )",
            "{cwd}",
        ] {
            assert!(
                expand(value, Path::new("/"), None, &HashSet::new(), None).is_err(),
                "{value}"
            );
        }
        assert!(
            expand(
                "cat {cwd}",
                Path::new("/folder\nfoo"),
                None,
                &HashSet::new(),
                None
            )
            .is_err()
        );
        assert!(
            expand(
                "cat {cwd}",
                Path::new(&"a".repeat(MAX_EXPANDED)),
                None,
                &HashSet::new(),
                None
            )
            .is_err()
        );
    }
}
