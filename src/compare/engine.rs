//! Compare names as native path components, then compare bytes (never mtime).
//! Directory rows are emitted after their descendants so equality is recursive.
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const BLOCK: usize = 64 * 1024;
const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 128;
const MAX_TEXT: usize = 128 * 1024;
const MAX_DIFF_ROWS: usize = 4000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Stamp {
    pub id: (u64, u64),
    pub size: u64,
    pub mode: u32,
    pub modified: (i64, i64),
    pub changed: (i64, i64),
}

impl Stamp {
    pub fn of(meta: &Metadata) -> Self {
        Self {
            id: (meta.dev(), meta.ino()),
            size: meta.len(),
            mode: meta.mode(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Status {
    Left,
    Right,
    Different,
    Type,
    Error,
    Equal,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Node {
    File(u64),
    Folder,
    Link(PathBuf),
    Unreadable,
}
#[derive(Clone, Debug)]
pub(super) struct Row {
    pub relative: PathBuf,
    pub nodes: [Option<Node>; 2],
    pub stamps: [Option<Stamp>; 2],
    pub status: Status,
    pub note: Option<String>,
}

impl Row {
    pub fn path(&self, roots: &[PathBuf; 2], side: usize) -> Option<PathBuf> {
        self.nodes[side]
            .as_ref()
            .map(|_| roots[side].join(&self.relative))
    }
    pub fn file(&self, side: usize) -> bool {
        matches!(self.nodes[side], Some(Node::File(_)))
    }
    pub fn has_diff(&self) -> bool {
        self.nodes
            .iter()
            .any(|n| matches!(n, Some(Node::File(_) | Node::Link(_))))
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Progress {
    pub entries: usize,
    pub bytes: u64,
    pub roots: [Option<Stamp>; 2],
}
pub(super) struct Batch {
    pub rows: Vec<Row>,
    pub progress: Progress,
    pub finished: bool,
    pub error: Option<String>,
}

struct Walker<'a, F> {
    roots: [PathBuf; 2],
    hidden: bool,
    cancel: &'a AtomicBool,
    emit: F,
    progress: Progress,
    rows: Vec<Row>,
    last: Instant,
    chunks: [Vec<u8>; 2],
}

enum Failure {
    Aborted,
    Limit,
    Read(String),
}

pub(super) fn run(
    roots: [PathBuf; 2],
    hidden: bool,
    cancel: &AtomicBool,
    emit: impl FnMut(Batch) -> bool,
) {
    let mut walker = Walker {
        roots,
        hidden,
        cancel,
        emit,
        progress: Progress::default(),
        rows: Vec::new(),
        last: Instant::now(),
        chunks: [vec![0; BLOCK], vec![0; BLOCK]],
    };
    let error = match walker.children(Path::new(""), [true, true], 0) {
        Ok(_) => None,
        Err(Failure::Read(error)) => Some(error),
        Err(Failure::Limit) => Some(crate::tr::compare::PATH_LIMIT_HINT.get().into()),
        Err(Failure::Aborted) => return,
    };
    if !cancel.load(Ordering::Relaxed) {
        (walker.emit)(Batch {
            rows: walker.rows,
            progress: walker.progress,
            finished: true,
            error,
        });
    }
}

impl<F: FnMut(Batch) -> bool> Walker<'_, F> {
    fn check(&mut self) -> Result<(), Failure> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Failure::Aborted);
        }
        if self.rows.len() >= 128 || self.last.elapsed() >= Duration::from_millis(75) {
            if !(self.emit)(Batch {
                rows: std::mem::take(&mut self.rows),
                progress: self.progress,
                finished: false,
                error: None,
            }) {
                return Err(Failure::Aborted);
            }
            self.last = Instant::now();
        }
        Ok(())
    }

    fn children(&mut self, parent: &Path, dirs: [bool; 2], depth: usize) -> Result<bool, Failure> {
        if depth >= MAX_DEPTH {
            return Err(Failure::Read(crate::tr::compare::DEPTH_LIMIT.get().into()));
        }
        let mut names = BTreeMap::new();
        // An incomplete directory listing must never turn into false "only left/right" rows.
        for (side, is_dir) in dirs.into_iter().enumerate() {
            if !is_dir {
                continue;
            }
            let path = if depth == 0 {
                self.roots[side].clone()
            } else {
                self.roots[side].join(parent)
            };
            let fail = |e: io::Error| Failure::Read(format!("{} — {e}", path.display()));
            let meta = fs::symlink_metadata(&path).map_err(fail)?;
            if !meta.is_dir() {
                return Err(Failure::Read(crate::tr::compare::expected_folder(
                    &path.display(),
                )));
            }
            if depth == 0 {
                self.progress.roots[side] = Some(Stamp::of(&meta));
            }
            for item in fs::read_dir(&path).map_err(fail)? {
                self.check()?;
                let name = item.map_err(fail)?.file_name();
                if crate::files::protected_entry(&name)
                    || (!self.hidden && name.as_encoded_bytes().starts_with(b"."))
                {
                    continue;
                }
                let present = names.entry(name).or_insert([false; 2]);
                if *present == [false; 2] {
                    if self.progress.entries >= MAX_ENTRIES {
                        return Err(Failure::Limit);
                    }
                    self.progress.entries += 1;
                }
                present[side] = true;
            }
        }
        let mut equal = true;
        for (name, present) in names {
            self.check()?;
            let relative = parent.join(name);
            let mut nodes = [None, None];
            let mut stamps = [None, None];
            let mut issue = None;
            for side in 0..2 {
                if present[side] {
                    let path = self.roots[side].join(&relative);
                    nodes[side] = Some(match node(&path) {
                        Ok((node, stamp)) => {
                            stamps[side] = Some(stamp);
                            node
                        }
                        Err(err) => {
                            issue = Some(format!("{} — {err}", path.display()));
                            Node::Unreadable
                        }
                    });
                }
            }
            let mut status = match (&nodes[0], &nodes[1]) {
                (Some(Node::Unreadable), _) | (_, Some(Node::Unreadable)) => Status::Error,
                (None, _) => Status::Right,
                (_, None) => Status::Left,
                (Some(Node::Folder), Some(Node::Folder)) => Status::Equal,
                (Some(Node::Link(a)), Some(Node::Link(b))) => {
                    if a.as_os_str() == b.as_os_str() {
                        Status::Equal
                    } else {
                        Status::Different
                    }
                }
                (Some(Node::File(a)), Some(Node::File(b))) => {
                    if a != b {
                        Status::Different
                    } else {
                        match self.files_equal(&relative, *a) {
                            Ok(true) => Status::Equal,
                            Ok(false) => Status::Different,
                            Err(Failure::Read(error)) => {
                                issue = Some(error);
                                Status::Error
                            }
                            Err(other) => return Err(other),
                        }
                    }
                }
                _ => Status::Type,
            };
            let folders = nodes
                .each_ref()
                .map(|node| matches!(node, Some(Node::Folder)));
            if status != Status::Error && folders.contains(&true) {
                match self.children(&relative, folders, depth + 1) {
                    Ok(false) if status == Status::Equal => status = Status::Different,
                    Ok(_) => {}
                    Err(Failure::Read(error)) => {
                        issue = Some(error);
                        status = Status::Error;
                    }
                    Err(other) => return Err(other),
                }
            }
            equal &= status == Status::Equal;
            self.rows.push(Row {
                relative,
                nodes,
                stamps,
                status,
                note: issue,
            });
        }
        Ok(equal)
    }

    fn files_equal(&mut self, relative: &Path, len: u64) -> Result<bool, Failure> {
        let [left, right] = self.roots.each_ref().map(|root| root.join(relative));
        let fail = |e: io::Error| Failure::Read(e.to_string());
        let (mut a, meta_a) = open_file(&left).map_err(fail)?;
        let (mut b, meta_b) = open_file(&right).map_err(fail)?;
        if meta_a.len() != len || meta_b.len() != len {
            return Err(Failure::Read(crate::tr::compare::FILE_CHANGED.get().into()));
        }
        let mut remaining = len;
        while remaining > 0 {
            self.check()?;
            let n = remaining.min(BLOCK as u64) as usize;
            a.read_exact(&mut self.chunks[0][..n]).map_err(fail)?;
            b.read_exact(&mut self.chunks[1][..n]).map_err(fail)?;
            self.progress.bytes = self.progress.bytes.saturating_add(n as u64);
            if self.chunks[0][..n] != self.chunks[1][..n] {
                return Ok(false);
            }
            remaining -= n as u64;
        }
        for (file, before) in [(a, meta_a), (b, meta_b)] {
            let after = file.metadata().map_err(fail)?;
            if after.len() != before.len()
                || after.ctime() != before.ctime()
                || after.ctime_nsec() != before.ctime_nsec()
            {
                return Err(Failure::Read(crate::tr::compare::FILE_CHANGED.get().into()));
            }
        }
        Ok(true)
    }
}

fn node(path: &Path) -> io::Result<(Node, Stamp)> {
    let meta = fs::symlink_metadata(path)?;
    let node = if meta.is_symlink() {
        Node::Link(fs::read_link(path)?)
    } else if meta.is_file() {
        Node::File(meta.len())
    } else if meta.is_dir() {
        Node::Folder
    } else {
        return Err(io::Error::other(
            crate::tr::compare::SPECIAL_FILE_SKIPPED.get(),
        ));
    };
    Ok((node, Stamp::of(&meta)))
}

fn open_file(path: &Path) -> io::Result<(File, Metadata)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other(
            crate::tr::compare::FILE_TYPE_CHANGED.get(),
        ));
    }
    Ok((file, meta))
}

fn read_text(path: &Path, node: &Option<Node>) -> Result<String, String> {
    match node {
        None => Ok(String::new()),
        Some(Node::Link(target)) => Ok(format!("→ {}\n", target.display())),
        Some(Node::File(_)) => {
            let (file, meta) = open_file(path).map_err(|e| e.to_string())?;
            let limit = crate::tr::compare::TEXT_TOO_LARGE.get();
            if meta.len() > MAX_TEXT as u64 {
                return Err(limit.into());
            }
            let mut bytes = Vec::new();
            file.take(MAX_TEXT as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            if bytes.len() > MAX_TEXT {
                return Err(limit.into());
            }
            if bytes.contains(&0) {
                return Err(crate::tr::compare::BINARY_PREVIEW_HINT.get().into());
            }
            String::from_utf8(bytes).map_err(|_| crate::tr::compare::INVALID_ENCODING.get().into())
        }
        _ => Err(crate::tr::compare::TEXT_UNAVAILABLE.get().into()),
    }
}

pub(super) fn diff(roots: &[PathBuf; 2], row: &Row) -> Result<Vec<String>, String> {
    if row.status == Status::Type {
        return Err(crate::tr::compare::TYPE_MISMATCH_HINT.get().into());
    }
    let left = read_text(&roots[0].join(&row.relative), &row.nodes[0])?;
    let right = read_text(&roots[1].join(&row.relative), &row.nodes[1])?;
    if left == right {
        return Ok(vec![
            if row.nodes.contains(&None) {
                crate::tr::compare::EMPTY_FILE.get()
            } else {
                crate::tr::compare::TEXT_MATCHES.get()
            }
            .into(),
        ]);
    }
    let changes = similar::TextDiff::configure()
        .timeout(Duration::from_millis(180))
        .diff_lines(&left, &right);
    let mut rows = Vec::new();
    for group in changes.grouped_ops(3) {
        let first = &group[0];
        rows.push(format!(
            "@@  −{}   +{}  @@",
            first.old_range().start + 1,
            first.new_range().start + 1
        ));
        for operation in group {
            for change in changes.iter_changes(&operation) {
                if rows.len() >= MAX_DIFF_ROWS {
                    rows.push(crate::tr::compare::DIFF_TRUNCATED.get().into());
                    return Ok(rows);
                }
                let text = change.value().strip_suffix('\n').unwrap_or(change.value());
                let mut line = format!("{} ", change.tag());
                line.extend(text.chars().take(2048));
                if text.chars().count() > 2048 {
                    line.push('…');
                }
                if change.missing_newline() {
                    line.push_str(crate::tr::compare::NO_NEWLINE.get());
                }
                rows.push(line.replace('\t', "    ").replace('\r', "␍"));
            }
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::AtomicUsize;

    struct Fixture([PathBuf; 2]);
    impl Fixture {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "rove-compare-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let dirs = [root.join("a"), root.join("b")];
            for path in &dirs {
                fs::create_dir_all(path).unwrap();
            }
            Self(dirs)
        }
        fn compare(&self, hidden: bool) -> BTreeMap<PathBuf, Row> {
            let mut rows = BTreeMap::new();
            let mut finished = false;
            run(self.0.clone(), hidden, &AtomicBool::new(false), |batch| {
                assert_eq!(batch.error, None);
                finished = batch.finished;
                rows.extend(
                    batch
                        .rows
                        .into_iter()
                        .map(|row| (row.relative.clone(), row)),
                );
                true
            });
            assert!(finished);
            rows
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0[0].parent().unwrap());
        }
    }

    #[test]
    fn same_size_is_not_equality_and_parent_status_is_recursive() {
        let tree = Fixture::new();
        let mut data = vec![b'a'; BLOCK * 2 + 1];
        for root in &tree.0 {
            fs::create_dir(root.join("x")).unwrap();
            fs::write(root.join("x/late"), &data).unwrap();
            fs::write(root.join("empty"), []).unwrap();
        }
        data[BLOCK * 2] = b'b';
        fs::write(tree.0[1].join("x/late"), &data).unwrap();
        fs::write(tree.0[1].join("x/only"), "file").unwrap();
        fs::write(tree.0[0].join(".hidden"), "file").unwrap();
        let rows = tree.compare(false);
        assert_eq!(rows[Path::new("x/late")].status, Status::Different);
        assert_eq!(rows[Path::new("x")].status, Status::Different);
        assert_eq!(rows[Path::new("x/only")].status, Status::Right);
        assert_eq!(rows[Path::new("empty")].status, Status::Equal);
        assert!(!rows.contains_key(Path::new(".hidden")));
        assert_eq!(
            tree.compare(true)[Path::new(".hidden")].status,
            Status::Left
        );
    }

    #[test]
    fn links_compare_the_literal_destination_and_special_files_are_not_opened() {
        let tree = Fixture::new();
        for root in &tree.0 {
            symlink(".", root.join("loop")).unwrap();
        }
        symlink("missing", tree.0[0].join("broken")).unwrap();
        symlink("./missing", tree.0[1].join("broken")).unwrap();
        fs::create_dir(tree.0[0].join("type")).unwrap();
        fs::write(tree.0[0].join("type/left"), "file").unwrap();
        fs::write(tree.0[1].join("type"), "file").unwrap();
        let name =
            std::ffi::CString::new(tree.0[0].join("pipe").as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: this is a fresh, NUL-terminated fixture path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let rows = tree.compare(false);
        assert_eq!(rows[Path::new("loop")].status, Status::Equal);
        assert_eq!(rows[Path::new("broken")].status, Status::Different);
        assert_eq!(rows[Path::new("type")].status, Status::Type);
        assert_eq!(rows[Path::new("type/left")].status, Status::Left);
        assert_eq!(rows[Path::new("pipe")].status, Status::Error);
    }

    #[test]
    fn text_diff_supports_unicode_single_side_and_rejects_binary_or_oversized_input() {
        let tree = Fixture::new();
        fs::write(tree.0[0].join("test"), "год\nбыло\n").unwrap();
        fs::write(tree.0[1].join("test"), "год\nстало\n").unwrap();
        fs::write(tree.0[1].join("new"), "добавлено\n").unwrap();
        fs::write(tree.0[0].join("bin"), [0, 1, 2]).unwrap();
        fs::write(tree.0[0].join("large"), vec![b'x'; MAX_TEXT + 1]).unwrap();
        let rows = tree.compare(false);
        let compare = |name: &str| diff(&tree.0, &rows[Path::new(name)]);
        let lines = compare("test").unwrap();
        assert!(lines.iter().any(|line| line.starts_with("- было")));
        assert!(lines.iter().any(|line| line.starts_with("+ стало")));
        assert!(
            compare("new")
                .unwrap()
                .iter()
                .any(|line| line.starts_with("+ добавлено"))
        );
        assert!(compare("bin").is_err());
        assert!(compare("large").is_err());
    }

    #[test]
    fn unreadable_root_and_cancellation_never_report_success() {
        let tree = Fixture::new();
        let mut roots = tree.0.clone();
        roots[1] = roots[1].join("gone");
        let mut count = 0;
        run(roots, false, &AtomicBool::new(false), |batch| {
            assert!(batch.finished && batch.error.is_some() && batch.rows.is_empty());
            count += 1;
            true
        });
        assert_eq!(count, 1);
        run(tree.0.clone(), false, &AtomicBool::new(true), |_| {
            panic!("cancelled run emitted results")
        });
    }
}
