//! Finder pasteboard bridge. File names cross this boundary as native paths.
//! The caller owns move intent and decides when a generation is stale.

use objc2::ClassType;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSString, NSURL, ns_string};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, percent_encode};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};

const FILE_PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'.')
    .remove(b'-')
    .remove(b'_')
    .remove(b'~');

pub(crate) struct Board(Retained<NSPasteboard>);
pub(crate) struct Prepared(Retained<NSArray<ProtocolObject<dyn NSPasteboardWriting>>>);

impl Prepared {
    /// Build every URL before modifying the pasteboard. An unsupported name
    /// leaves both the previous clipboard contents and their owner intact.
    pub(crate) fn new(paths: &[PathBuf]) -> Result<Self, String> {
        let items: Vec<_> = paths
            .iter()
            .map(|path| make_item(path).map(ProtocolObject::from_retained))
            .collect::<Result<_, _>>()?;
        Ok(Self(NSArray::from_retained_slice(&items)))
    }
}

impl Board {
    pub(crate) fn system() -> Result<Self, String> {
        // SAFETY: +generalPasteboard has no arguments and returns an NSPasteboard.
        // AppKit can return nil in a sandbox without the pasteboard service.
        let board: Option<Retained<NSPasteboard>> =
            unsafe { objc2::msg_send![NSPasteboard::class(), generalPasteboard] };
        board
            .map(Self)
            .ok_or_else(|| crate::tr::clipboard::UNAVAILABLE.get().into())
    }

    pub(crate) fn generation(&self) -> isize {
        self.0.changeCount()
    }

    pub(crate) fn publish(&self, items: Prepared) -> Result<(), String> {
        self.0.clearContents();
        if self.0.writeObjects(&items.0) {
            Ok(())
        } else {
            Err(crate::tr::clipboard::COPY_FAILED.get().into())
        }
    }

    pub(crate) fn paths(&self) -> impl Iterator<Item = PathBuf> {
        self.0.pasteboardItems().into_iter().flat_map(|items| {
            (0..items.count()).filter_map(move |index| item_path(&items.objectAtIndex(index)))
        })
    }

    #[cfg(test)]
    pub(crate) fn with_private(run: impl FnOnce(&Self)) {
        objc2::rc::autoreleasepool(|_| {
            let board = Self(NSPasteboard::pasteboardWithUniqueName());
            run(&board);
            // SAFETY: releaseGlobally releases this unique test board's system
            // resources, never the default. It takes no arguments.
            unsafe {
                let _: () = objc2::msg_send![&*board.0, releaseGlobally];
            }
        });
    }
}

fn valid_entry(path: &Path) -> bool {
    path.is_absolute()
        && path.file_name().is_some()
        && !path.as_os_str().as_bytes().contains(&0)
        && !path
            .components()
            .any(|component| component == Component::ParentDir)
}

fn make_item(path: &Path) -> Result<Retained<NSPasteboardItem>, String> {
    if !valid_entry(path) {
        return Err(crate::tr::clipboard::ABSOLUTE_PATH_REQUIRED.get().into());
    }
    // Encode bytes directly. Passing the path through a Rust or Cocoa Unicode
    // string first would corrupt opaque names on some external volumes.
    let url = format!(
        "file://{}",
        percent_encode(path.as_os_str().as_bytes(), FILE_PATH)
    );
    let item = NSPasteboardItem::new();
    if !item.setString_forType(&NSString::from_str(&url), ns_string!("public.file-url")) {
        return Err(crate::tr::clipboard::PREPARATION_FAILED.get().into());
    }
    Ok(item)
}

fn item_path(item: &NSPasteboardItem) -> Option<PathBuf> {
    let value = item.stringForType(ns_string!("public.file-url"))?;
    // A Finder reference URL identifies an inode instead of spelling its path.
    // Resolve only this special case, keeping ordinary symlinks untouched.
    let path = local_file_path(&value.to_string())?;
    if path.starts_with("/.file") {
        let url = NSURL::URLWithString(&value)?;
        if url.isFileReferenceURL() {
            return local_file_path(&url.filePathURL()?.absoluteString()?.to_string());
        }
    }
    Some(path)
}

fn local_file_path(url: &str) -> Option<PathBuf> {
    let (scheme, rest) = url.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") || rest.contains(['?', '#']) {
        return None;
    }
    let raw = if let Some(authority) = rest.strip_prefix("//") {
        let slash = authority.find('/')?;
        let host = &authority[..slash];
        if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
            return None;
        }
        &authority[slash..]
    } else {
        rest
    };
    // Reject invalid or ambiguous URL escapes, including encoded separators.
    for escaped in raw.split('%').skip(1) {
        let code = escaped.get(..2)?;
        if !code.bytes().all(|byte| byte.is_ascii_hexdigit()) || code.eq_ignore_ascii_case("2f") {
            return None;
        }
    }
    let bytes = percent_decode_str(raw.trim_end_matches('/')).collect();
    let path = PathBuf::from(OsString::from_vec(bytes));
    valid_entry(&path).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the local macOS pasteboard service, uses a private board"]
    fn private_pasteboard_interoperates_with_cocoa_file_urls() {
        Board::with_private(|clipboard| {
            let paths = [
                PathBuf::from("/tmp/Тестовый файл #1.txt"),
                PathBuf::from("/tmp/Folder & 100%"),
            ];
            clipboard.publish(Prepared::new(&paths).unwrap()).unwrap();
            let board = &clipboard.0;
            // Verify Cocoa sees our entries as file URLs, and that the reverse
            // direction works when the producer writes native NSURL objects.
            let classes = NSArray::from_slice(&[NSURL::class()]);
            // SAFETY: NSURL conforms to NSPasteboardReading. No options are passed.
            let urls = unsafe { board.readObjectsForClasses_options(&classes, None) }.unwrap();
            assert_eq!(urls.count(), 2);
            for index in 0..urls.count() {
                let url = urls.objectAtIndex(index);
                assert!(url.downcast_ref::<NSURL>().unwrap().isFileURL());
            }
            let mut cocoa_files: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
                Vec::new();
            for path in ["/tmp/test #1.txt", "/tmp/file-100%"] {
                cocoa_files.push(ProtocolObject::from_retained(
                    NSURL::from_file_path(path).unwrap(),
                ));
            }
            board.clearContents();
            assert!(board.writeObjects(&NSArray::from_retained_slice(&cocoa_files)));
            assert_eq!(
                clipboard.paths().collect::<Vec<_>>(),
                [
                    PathBuf::from("/tmp/test #1.txt"),
                    PathBuf::from("/tmp/file-100%")
                ]
            );
        });
    }

    #[test]
    fn file_urls_roundtrip_opaque_names_and_finder_punctuation() {
        objc2::rc::autoreleasepool(|_| {
            for path in [
                PathBuf::from("/tmp/Отчёт 100% #1 ? 🦀.txt"),
                PathBuf::from(OsString::from_vec(b"/tmp/name-\xff\n%2F".to_vec())),
            ] {
                let item = make_item(&path).unwrap();
                assert_eq!(item_path(&item), Some(path));
            }
            let text = NSPasteboardItem::new();
            assert!(text.setString_forType(
                ns_string!("file:///tmp/hello"),
                ns_string!("public.utf8-plain-text")
            ));
            assert!(item_path(&text).is_none());
        });
    }

    #[test]
    fn rejects_nonlocal_ambiguous_and_invalid_urls() {
        for invalid in [
            "/tmp/plain",
            "https://example.test/a",
            "file://host/a",
            "file:relative",
            "file:///",
            "file:///tmp/a%00b",
            "file:///tmp/%2e%2e/b",
            "file:///tmp/a%2Fb",
            "file:///tmp/x%2",
            "file:///tmp/x?query",
            "file:///tmp/f#fragment",
        ] {
            assert!(local_file_path(invalid).is_none(), "{invalid}");
        }
        assert_eq!(
            local_file_path("file://localhost/tmp/some%20dir/"),
            Some("/tmp/some dir".into())
        );
    }
}
