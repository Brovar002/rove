//! One short-lived search worker per palette. Only the best matches cross to GPUI.
use std::collections::{BinaryHeap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const MAX_PATHS: usize = 500_000;
const TOP: usize = 150;
struct Candidate {
    relative: PathBuf,
    key: String,
    folder: bool,
}
impl Candidate {
    fn new(relative: PathBuf, folder: bool) -> Self {
        let key = relative.to_string_lossy().to_lowercase();
        Self {
            relative,
            key,
            folder,
        }
    }
}
pub(super) struct Results {
    pub query: String,
    pub hits: Vec<(PathBuf, bool)>,
    pub scanned: usize,
    pub skipped: usize,
    pub done: bool,
    pub limited: bool,
}

// A full basename beats a prefix, a contiguous fragment and then a subsequence.
// Penalize large gaps, path depth and crossing components.
pub(super) fn score(key: &str, needle: &str) -> Option<usize> {
    let name = key.rsplit('/').next().unwrap_or(key);
    let depth = key.len().saturating_sub(name.len()).min(100);
    if needle.is_empty() {
        return Some(depth);
    }
    if name == needle {
        return Some(depth);
    }
    if name.starts_with(needle) {
        return Some(110 + depth + name.len().min(64));
    }
    if let Some(pos) = name.find(needle) {
        return Some(300 + pos + depth);
    }
    if let Some(pos) = key.find(needle) {
        return Some(480 + pos + depth);
    }
    for (text, base) in [(name, 650), (key, 1150)] {
        let mut tail = text;
        let mut cost = base + depth;
        let mut hit = true;
        for c in needle.chars() {
            if let Some(i) = tail.find(c) {
                cost += i.min(50) * 2;
                if i > 0 && !matches!(tail.as_bytes()[i - 1], b'.' | b'/' | b'-' | b'_' | b' ') {
                    cost += 8;
                }
                tail = &tail[i + c.len_utf8()..];
            } else {
                hit = false;
                break;
            }
        }
        if hit {
            return Some(cost);
        }
    }
    None
}

#[derive(Default)]
struct Index {
    paths: Vec<Candidate>,
    skipped: usize,
    limited: bool,
}
impl Index {
    fn results(&self, query: &str, done: bool, mut stale: impl FnMut() -> bool) -> Option<Results> {
        let needle = query.trim().to_lowercase();
        let mut best = BinaryHeap::with_capacity(TOP + 1);
        for (i, item) in self.paths.iter().enumerate() {
            if i % 1024 == 0 && stale() {
                return None;
            }
            if let Some(rank) = score(&item.key, &needle) {
                let value = (rank, &item.key, i);
                if best.len() < TOP {
                    best.push(value);
                } else if value < *best.peek().unwrap() {
                    *best.peek_mut().unwrap() = value;
                }
            }
        }
        let hits = best
            .into_sorted_vec()
            .into_iter()
            .map(|(_, _, i)| {
                let hit = &self.paths[i];
                (hit.relative.clone(), hit.folder)
            })
            .collect();
        Some(Results {
            hits,
            query: query.to_owned(),
            scanned: self.paths.len(),
            skipped: self.skipped,
            limited: self.limited,
            done,
        })
    }

    fn scan(&mut self, root: &Path, hidden: bool, mut report: impl FnMut(&Self) -> bool) {
        let mut dirs = VecDeque::from([(PathBuf::new(), 0u16)]);
        while let Some((dir, depth)) = dirs.pop_front() {
            if !report(self) {
                return;
            }
            let Ok(entries) = std::fs::read_dir(root.join(&dir)) else {
                self.skipped += 1;
                continue;
            };
            for entry in entries {
                let Ok(entry) = entry else {
                    self.skipped += 1;
                    continue;
                };
                let name = entry.file_name();
                if !hidden && name.as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let Ok(kind) = entry.file_type() else {
                    self.skipped += 1;
                    continue;
                };
                let relative = dir.join(name);
                if kind.is_dir() {
                    if depth < 128 {
                        dirs.push_back((relative.clone(), depth + 1))
                    } else {
                        self.limited = true;
                    }
                }
                self.paths.push(Candidate::new(relative, kind.is_dir()));
                if self.paths.len() >= MAX_PATHS {
                    self.limited = true;
                    return;
                }
                if self.paths.len().is_multiple_of(256) && !report(self) {
                    return;
                }
            }
        }
    }
}

pub(super) fn start(
    root: PathBuf,
    hidden: bool,
) -> std::io::Result<(Sender<String>, async_channel::Receiver<Results>)> {
    let (send, queries) = mpsc::channel::<String>();
    let (out, results) = async_channel::bounded(1);
    std::thread::Builder::new()
        .name("rove-quick-open".into())
        .spawn(move || {
            let mut index = Index::default();
            let mut query = String::new();
            let mut last = Instant::now();
            index.scan(&root, hidden, |index| {
                if out.is_closed() {
                    return false;
                }
                if drain(&queries, &mut query) || last.elapsed() > Duration::from_millis(140) {
                    if let Some(r) = index.results(&query, false, || out.is_closed()) {
                        let _ = out.force_send(r);
                    }
                    last = Instant::now();
                }
                true
            });
            while !out.is_closed() {
                drain(&queries, &mut query);
                let mut next = None;
                let response = index.results(&query, true, || {
                    next = queries.try_recv().ok();
                    out.is_closed() || next.is_some()
                });
                if let Some(q) = next {
                    query = q;
                    continue;
                }
                if let Some(r) = response {
                    let _ = out.force_send(r);
                }
                let Ok(q) = queries.recv() else { break };
                query = q;
            }
        })?;
    Ok((send, results))
}
fn drain(queue: &Receiver<String>, query: &mut String) -> bool {
    let mut changed = false;
    for q in queue.try_iter() {
        *query = q;
        changed = true
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fuzzy_prefers_basename_and_understands_unicode() {
        let mut index = Index::default();
        for path in [
            "env/src/test.rs",
            "test.rs/other",
            "src/t_e_s_t.rs",
            "проекты/Заметки.md",
        ] {
            index.paths.push(Candidate::new(path.into(), false));
        }
        let hits = index.results("test.rs", true, || false).unwrap().hits;
        assert_eq!(hits[0].0, Path::new("env/src/test.rs"));
        assert_eq!(index.results("змтк", true, || false).unwrap().hits.len(), 1);
        assert!(score("name", "mna").is_none());
    }
    #[test]
    fn traversal_ignores_hidden_and_never_follows_directory_links() {
        let root = std::env::temp_dir().join(format!("rove-jump-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/.hidden"), "").unwrap();
        std::os::unix::fs::symlink(&root, root.join("src/loop")).unwrap();
        let mut index = Index::default();
        index.scan(&root, false, |_| true);
        assert_eq!(index.paths.len(), 2);
        let mut all = Index::default();
        all.scan(&root, true, |_| true);
        assert_eq!(all.paths.len(), 3);
        std::fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn large_index_bounds_ranked_results_and_honors_cancel() {
        let index = Index {
            paths: (0..200_000)
                .map(|i| Candidate::new(format!("src/{i}/readme.md").into(), false))
                .collect(),
            ..Default::default()
        };
        let start = Instant::now();
        let hits = index.results("rdm", true, || false).unwrap();
        eprintln!("200k fuzzy matches, top {TOP} in {:?}", start.elapsed());
        assert_eq!(hits.hits.len(), TOP);
        assert!(index.results("absent", true, || true).is_none());
    }
}
