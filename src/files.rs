use std::fs;
use std::io;
use std::num::NonZeroU16;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileKind {
    Directory,
    Code,
    Document,
    Image,
    Archive,
    Audio,
    Video,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileEntry {
    pub path: PathBuf,
    pub identity: Option<(u64, u64)>,
    // Unix st_mode includes a nonzero file type even for permissions 000.
    pub mode: Option<NonZeroU16>,
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub kind: FileKind,
}

impl FileEntry {
    pub fn permissions(&self) -> Option<String> {
        self.mode.map(|mode| format_mode(mode.get() as _))
    }
}

fn format_mode(mode: libc::mode_t) -> String {
    let mut label = String::with_capacity(10);
    label.push(match mode & libc::S_IFMT {
        libc::S_IFREG => '-',
        libc::S_IFDIR => 'd',
        libc::S_IFLNK => 'l',
        libc::S_IFIFO => 'p',
        libc::S_IFSOCK => 's',
        libc::S_IFCHR => 'c',
        libc::S_IFBLK => 'b',
        _ => '?',
    });
    for (shift, flag, lower, upper) in [
        (6, libc::S_ISUID, 's', 'S'),
        (3, libc::S_ISGID, 's', 'S'),
        (0, libc::S_ISVTX, 't', 'T'),
    ] {
        let bits = mode >> shift;
        label.push(if bits & 4 != 0 { 'r' } else { '-' });
        label.push(if bits & 2 != 0 { 'w' } else { '-' });
        label.push(match (bits & 1 != 0, mode & flag != 0) {
            (true, true) => lower,
            (false, true) => upper,
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    label
}

pub fn read_directory(path: &Path, show_hidden: bool) -> io::Result<Vec<FileEntry>> {
    read_directory_including(path, show_hidden, None)
}

/// Reveal a single retained dotfile without exposing other hidden entries or
/// changing the global session preference.
pub(crate) fn read_directory_including(
    path: &Path,
    show_hidden: bool,
    extra: Option<&std::ffi::OsStr>,
) -> io::Result<Vec<FileEntry>> {
    read_directory_interruptible(path, show_hidden, extra, &AtomicBool::new(false))
}

pub(crate) fn read_directory_interruptible(
    path: &Path,
    show_hidden: bool,
    extra: Option<&std::ffi::OsStr>,
    cancel: &AtomicBool,
) -> io::Result<Vec<FileEntry>> {
    let check = || {
        if cancel.load(Ordering::Relaxed) {
            Err(io::Error::from(io::ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    };
    check()?;
    let mut entries = match crate::platform::listing::read(path, show_hidden, extra, cancel) {
        Ok(entries) => entries,
        Err(error) => {
            check()?;
            // Remote mounts and older filesystems may not implement bulk
            // attributes. Restart from the beginning with a fresh stream.
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied
                    | io::ErrorKind::NotFound
                    | io::ErrorKind::NotADirectory
            ) {
                return Err(error);
            }
            read_portable(path, show_hidden, extra, cancel)?
        }
    };
    check()?;
    order_entries(&mut entries);
    check()?;
    Ok(entries)
}

fn read_portable(
    path: &Path,
    show_hidden: bool,
    extra: Option<&std::ffi::OsStr>,
    cancel: &AtomicBool,
) -> io::Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let entry = entry?;
        let filename = entry.file_name();
        if !show_hidden
            && filename.as_encoded_bytes().starts_with(b".")
            && Some(filename.as_os_str()) != extra
        {
            continue;
        }
        let name = filename
            .into_string()
            .unwrap_or_else(|name| name.to_string_lossy().into_owned());
        entries.push(FileEntry {
            identity: None,
            mode: None,
            kind: FileKind::Other,
            path: entry.path(),
            name,
            is_dir: entry.file_type().is_ok_and(|kind| kind.is_dir()),
            is_symlink: false,
            size: 0,
            modified: None,
        });
    }
    // A small number of bounded workers overlap independent APFS metadata reads.
    // Small folders stay on the existing background executor.
    if entries.len() >= 8192 {
        let step = entries.len().div_ceil(4);
        std::thread::scope(|scope| {
            for chunk in entries.chunks_mut(step) {
                scope.spawn(|| fill_metadata(chunk, cancel));
            }
        });
    } else {
        fill_metadata(&mut entries, cancel);
    }
    Ok(entries)
}

/// Keep the same Unicode case conversion as filtering. For the common case of
/// lowercase ASCII names no temporary String is needed.
pub(crate) fn folded(name: &str) -> std::borrow::Cow<'_, str> {
    if name.is_ascii() && !name.bytes().any(|b| b.is_ascii_uppercase()) {
        name.into()
    } else {
        name.to_lowercase().into()
    }
}

fn order_entries(entries: &mut [FileEntry]) {
    // Borrow names while sorting an index. Compare the original filename bytes
    // only on a tie, including two distinct names with the same lossy display.
    let mut keys: Vec<_> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| (!e.is_dir, folded(&e.name), i))
        .collect();
    keys.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| {
            entries[a.2]
                .path
                .file_name()
                .cmp(&entries[b.2].path.file_name())
        })
    });
    // A sorted stream needs no permutation. Otherwise invert the sorted
    // positions once and move each record to its final slot in a cycle.
    if keys.iter().enumerate().all(|(i, key)| i == key.2) {
        return;
    }
    let mut destinations = vec![0; entries.len()];
    for (to, (_, _, from)) in keys.into_iter().enumerate() {
        destinations[from] = to;
    }
    for i in 0..destinations.len() {
        while destinations[i] != i {
            let to = destinations[i];
            entries.swap(i, to);
            destinations.swap(i, to);
        }
    }
}

fn fill_metadata(entries: &mut [FileEntry], cancel: &AtomicBool) {
    for e in entries {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        populate_metadata(e);
    }
}

pub(crate) fn populate_metadata(entry: &mut FileEntry) {
    let path = &entry.path;
    let Ok(link) = fs::symlink_metadata(path) else {
        entry.kind = classify(path, entry.is_dir);
        return;
    };
    entry.is_symlink = link.is_symlink();
    let target = if entry.is_symlink {
        fs::metadata(path).ok()
    } else {
        None
    };
    let metadata = target.as_ref().unwrap_or(&link);
    entry.identity = Some((link.dev(), link.ino()));
    entry.mode = NonZeroU16::new(link.mode() as u16);
    entry.is_dir = metadata.is_dir();
    entry.kind = classify(path, entry.is_dir);
    entry.size = metadata.len();
    entry.modified = metadata.modified().ok();
}

/// Uses decimal units, matching the storage sizes shown by macOS.
pub fn human_size(bytes: u64) -> String {
    if bytes < 1_000 {
        return format!("{bytes} B");
    }

    let units = ["KB", "MB", "GB", "TB", "PB", "EB"];
    let mut size = bytes as f64 / 1_000.0;
    let mut unit = 0;
    while size >= 1_000.0 && unit + 1 < units.len() {
        size /= 1_000.0;
        unit += 1;
    }
    format!("{size:.1} {}", units[unit])
}

pub fn compact_path(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home.filter(|home| !home.as_os_str().is_empty())
        && let Ok(relative) = path.strip_prefix(home)
    {
        return if relative.as_os_str().is_empty() {
            "~".into()
        } else {
            format!("~/{}", relative.display())
        };
    }
    path.to_string_lossy().into_owned()
}

/// Protect the entry itself as well as ancestors. In a linked Git
/// worktree, .git is a regular file, not a directory.
pub(crate) fn protected_entry(name: &std::ffi::OsStr) -> bool {
    let raw = name.as_encoded_bytes();
    [
        b".git".as_slice(),
        b".Trash",
        b".Trashes",
        b"Trash",
        b".hg",
        b".svn",
    ]
    .iter()
    .any(|name| raw.eq_ignore_ascii_case(name))
        || [b".rove-".as_slice(), b".Trash-"].iter().any(|prefix| {
            raw.get(..prefix.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        })
}

pub(crate) fn classify(path: &Path, is_dir: bool) -> FileKind {
    if is_dir {
        return FileKind::Directory;
    }

    let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
        return FileKind::Other;
    };
    let mut extension = std::borrow::Cow::Borrowed(extension);
    if extension.bytes().any(|c| c.is_ascii_uppercase()) {
        extension.to_mut().make_ascii_lowercase();
    }
    match extension.as_ref() {
        "rs" | "toml" | "lock" | "json" | "yaml" | "yml" | "xml" | "js" | "jsx" | "ts" | "tsx"
        | "py" | "rb" | "go" | "c" | "cpp" | "h" | "hpp" | "java" | "swift" | "kt" | "sh"
        | "bash" | "zsh" | "fish" | "sql" | "html" | "css" | "scss" | "svelte" | "vue" => {
            FileKind::Code
        }
        "txt" | "md" | "markdown" | "rst" | "pdf" | "rtf" | "doc" | "docx" | "odt" | "pages"
        | "csv" | "tsv" | "xls" | "xlsx" | "ods" | "numbers" | "key" | "ppt" | "pptx" | "log"
        | "epub" | "odp" => FileKind::Document,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "heic" | "heif" | "avif" | "tif"
        | "tiff" | "bmp" | "ico" | "icns" | "psd" | "raw" | "dng" | "jpe" | "jfif" | "cr2"
        | "nef" | "arw" => FileKind::Image,
        "zip" | "tar" | "gz" | "bz2" | "xz" | "7z" | "rar" | "tgz" | "zst" | "iso" | "dmg"
        | "tbz" | "tbz2" | "txz" | "pkg" => FileKind::Archive,
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "aiff" | "opus" | "aif" | "wma"
        | "alac" => FileKind::Audio,
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" | "mpeg" | "mpg" => FileKind::Video,
        _ => FileKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn organizer_extensions_use_the_same_categories_as_the_file_panels() {
        for (name, kind) in [
            ("Photo.jFIF", FileKind::Image),
            ("DSC0123.NEF", FileKind::Image),
            ("Camera.DnG", FileKind::Image),
            ("Song.AIF", FileKind::Audio),
            ("Mix.alac", FileKind::Audio),
            ("Slides.odp", FileKind::Document),
        ] {
            assert_eq!(classify(Path::new(name), false), kind);
        }
    }

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "rove-files-test-{}-{unique}-{sequence}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn directories_sort_before_files_without_case_sensitivity() {
        let directory = TestDirectory::new();
        fs::create_dir(directory.0.join("beta")).unwrap();
        fs::create_dir(directory.0.join("Alpha")).unwrap();
        fs::write(directory.0.join("zebra.txt"), b"hello").unwrap();
        fs::write(directory.0.join("Apple.RS"), b"fn main() {}").unwrap();

        let entries = read_directory(&directory.0, false).unwrap();
        let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta", "Apple.RS", "zebra.txt"]);
        assert_eq!(entries[0].kind, FileKind::Directory);
        assert_eq!(entries[2].kind, FileKind::Code);
        assert_eq!(entries[3].size, 5);
    }

    #[test]
    fn indirect_order_matches_case_folded_name_and_raw_byte_ties() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let mut entries: Vec<_> = (0..4096)
            .map(|i| {
                let name = match i % 7 {
                    0 => format!("Документ-{i}").into_bytes(),
                    1 => format!("Résumé-{i}").into_bytes(),
                    2 | 3 => vec![b'x', 0x80 + (i % 7) as u8],
                    _ => format!("Report-{}", i * 271 % 4096).into_bytes(),
                };
                FileEntry {
                    path: PathBuf::from(OsString::from_vec(name.clone())),
                    name: String::from_utf8_lossy(&name).into_owned(),
                    identity: None,
                    mode: None,
                    kind: FileKind::Other,
                    is_dir: i % 9 == 0,
                    is_symlink: false,
                    size: 0,
                    modified: None,
                }
            })
            .collect();
        let mut expected = entries.clone();
        expected.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.path.clone()));
        order_entries(&mut entries);
        assert_eq!(entries, expected);
    }

    #[test]
    fn recovery_reveals_only_the_requested_hidden_name() {
        let directory = TestDirectory::new();
        for name in [".held", ".sibling", "visible"] {
            fs::write(directory.0.join(name), b"").unwrap();
        }
        let items = super::read_directory_including(
            &directory.0,
            false,
            Some(std::ffi::OsStr::new(".held")),
        )
        .unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|e| e.name == ".held"));
        assert!(!items.iter().any(|e| e.name == ".sibling"));
    }

    #[test]
    fn hidden_entries_are_optional_and_directory_errors_are_reported() {
        let directory = TestDirectory::new();
        fs::write(directory.0.join(".hidden"), b"").unwrap();
        fs::write(directory.0.join("visible"), b"").unwrap();

        assert_eq!(read_directory(&directory.0, false).unwrap().len(), 1);
        assert_eq!(read_directory(&directory.0, true).unwrap().len(), 2);
        assert!(read_directory(&directory.0.join("missing"), false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_keep_their_identity_and_broken_links_remain_visible() {
        use std::os::unix::fs::symlink;

        let directory = TestDirectory::new();
        fs::create_dir(directory.0.join("target")).unwrap();
        symlink("target", directory.0.join("folder-link")).unwrap();
        symlink("missing", directory.0.join("broken-link")).unwrap();

        let entries = read_directory(&directory.0, false).unwrap();
        let folder_link = entries
            .iter()
            .find(|entry| entry.name == "folder-link")
            .unwrap();
        assert!(folder_link.is_symlink);
        assert!(folder_link.is_dir);
        assert_eq!(folder_link.kind, FileKind::Directory);
        assert!(folder_link.permissions().unwrap().starts_with('l'));

        let broken_link = entries
            .iter()
            .find(|entry| entry.name == "broken-link")
            .unwrap();
        assert!(broken_link.is_symlink);
        assert!(!broken_link.is_dir);
        assert!(broken_link.permissions().unwrap().starts_with('l'));
    }

    #[test]
    fn permission_labels_include_type_and_special_bits() {
        assert_eq!(format_mode(libc::S_IFREG), "----------");
        assert_eq!(format_mode(libc::S_IFREG | 0o644), "-rw-r--r--");
        assert_eq!(format_mode(libc::S_IFDIR | 0o755), "drwxr-xr-x");
        assert_eq!(format_mode(libc::S_IFLNK | 0o755), "lrwxr-xr-x");
        assert_eq!(format_mode(libc::S_IFREG | 0o6755), "-rwsr-sr-x");
        assert_eq!(format_mode(libc::S_IFREG | 0o6644), "-rwSr-Sr--");
        assert_eq!(format_mode(libc::S_IFDIR | 0o1777), "drwxrwxrwt");
        assert_eq!(format_mode(libc::S_IFDIR | 0o1700), "drwx-----T");
    }

    #[test]
    fn permissions_use_the_listing_snapshot() {
        use std::os::unix::fs::PermissionsExt;

        let directory = TestDirectory::new();
        let file = directory.0.join("example");
        fs::write(&file, b"example").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        let mut entry = read_directory(&directory.0, false).unwrap().pop().unwrap();
        drop(directory);
        assert_eq!(entry.permissions().as_deref(), Some("-rw-r-----"));
        entry.mode = None;
        assert_eq!(entry.permissions(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_filenames_keep_the_original_path() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let directory = TestDirectory::new();
        let path = directory
            .0
            .join(OsString::from_vec(b"file-\xff.txt".to_vec()));
        fs::write(&path, b"content").unwrap();

        let entries = read_directory(&directory.0, false).unwrap();
        assert_eq!(entries[0].path, path);
        assert_eq!(fs::read(&entries[0].path).unwrap(), b"content");
    }

    #[test]
    fn home_abbreviation_respects_path_components() {
        let home = Path::new("/Users/river");
        assert_eq!(compact_path(home, Some(home)), "~");
        assert_eq!(compact_path(&home.join("Code"), Some(home)), "~/Code");
        assert_eq!(
            compact_path(Path::new("/Users/riverbank/Code"), Some(home)),
            "/Users/riverbank/Code"
        );
    }

    #[test]
    fn optimized_listing_matches_reference_across_names_and_metadata() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let fixture = TestDirectory::new();
        let d = &fixture.0;
        fs::create_dir(d.join("📁")).unwrap();
        fs::write(d.join("same"), b"A").unwrap();
        fs::write(d.join("Тест.JpG"), b"data").unwrap();
        fs::write(d.join(".secret"), b"hidden").unwrap();
        // APFS rejects invalid UTF-8 before an entry can be created.
        if let Err(error) = fs::write(d.join(std::ffi::OsStr::from_bytes(b"bad-\xFF")), b"raw") {
            assert!(
                cfg!(target_os = "macos") && error.raw_os_error() == Some(libc::EILSEQ),
                "{error}"
            );
        }
        fs::hard_link(d.join("same"), d.join("hard")).unwrap();
        symlink("same", d.join("alias")).unwrap();
        symlink("📁", d.join("folder-alias")).unwrap();
        symlink("gone", d.join("broken")).unwrap();
        let flag = AtomicBool::new(false);
        for (hidden, extra) in [
            (true, None),
            (false, None),
            (false, Some(std::ffi::OsStr::new(".secret"))),
        ] {
            let mut reference = read_portable(d, hidden, extra, &flag).unwrap();
            order_entries(&mut reference);
            assert_eq!(
                read_directory_interruptible(d, hidden, extra, &flag).unwrap(),
                reference
            );
        }
        flag.store(true, Ordering::Relaxed);
        assert_eq!(
            read_directory_interruptible(d, true, None, &flag)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn sizes_use_decimal_units_through_exabytes() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1_000), "1.0 KB");
        assert_eq!(human_size(1_500_000), "1.5 MB");
        assert_eq!(human_size(u64::MAX), "18.4 EB");
    }
}
