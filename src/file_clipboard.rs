//! A cut belongs to this Rove window and this clipboard generation.
//! External files always start as copy requests.
use crate::operations::SourceIds;
use crate::platform::clipboard::{Board, Prepared};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub struct Paste {
    pub paths: Vec<PathBuf>,
    pub cut: Option<SourceIds>,
    pub generation: isize,
}

struct Cut {
    generation: isize,
    paths: SourceIds,
}

#[derive(Default)]
pub struct FileClipboard {
    cut: Option<Cut>,
    // The system clipboard belongs to the user. Never clear it on completion.
    // Ignore stale references even if another file later reuses a moved name.
    consumed: Option<isize>,
    #[cfg(target_os = "linux")]
    pending: std::collections::VecDeque<Request>,
    #[cfg(target_os = "linux")]
    pub(crate) wayland: Option<crate::platform::clipboard::wayland::Clipboard>,
    #[cfg(target_os = "linux")]
    pub(crate) pumping: bool,
}

impl FileClipboard {
    #[cfg(target_os = "macos")]
    pub fn write(&mut self, paths: &[PathBuf], cut: Option<SourceIds>) -> Result<(), String> {
        let board = Board::system()?;
        self.write_to(&board, paths, cut)
    }

    fn write_to(
        &mut self,
        board: &Board,
        paths: &[PathBuf],
        cut: Option<SourceIds>,
    ) -> Result<(), String> {
        if paths.is_empty() {
            return Err(crate::tr::common::SELECTION_REQUIRED.get().into());
        }
        let items = Prepared::new(paths)?;
        self.cut = None;
        self.consumed = None;
        board.publish(items)?;
        if let Some(paths) = cut {
            self.cut = Some(Cut {
                generation: board.generation(),
                paths,
            });
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub fn read(&mut self) -> Result<Paste, String> {
        let board = Board::system()?;
        self.read_from(&board)
    }

    fn read_from(&mut self, board: &Board) -> Result<Paste, String> {
        let generation = board.generation();
        self.invalidate_if_changed(generation);
        if self.consumed == Some(generation) {
            return Err(crate::tr::clipboard::FILES_ALREADY_MOVED.get().into());
        }
        let mut unique = HashSet::new();
        let paths = board.paths().filter(|p| unique.insert(p.clone())).collect();
        self.validate_paste(paths, generation, board.generation())
    }

    fn validate_paste(
        &mut self,
        paths: Vec<PathBuf>,
        generation: isize,
        current: isize,
    ) -> Result<Paste, String> {
        if current != generation {
            self.invalidate_if_changed(current);
            return Err(crate::tr::clipboard::PASTE_STALE.get().into());
        }
        if paths.is_empty() {
            self.cut = None;
            return Err(crate::tr::clipboard::EMPTY.get().into());
        }
        // Some clipboard providers resolve their representations lazily.
        // Only the exact set we put there can ever authorize a move.
        if self.cut.as_ref().is_some_and(|cut| {
            cut.paths.len() != paths.len() || !paths.iter().all(|p| cut.paths.contains_key(p))
        }) {
            self.cut = None;
            return Err(crate::tr::clipboard::CUT_SELECTION_CHANGED.get().into());
        }
        Ok(Paste {
            paths,
            generation,
            cut: self.cut.as_ref().map(|cut| cut.paths.clone()),
        })
    }

    pub fn finish_cut(&mut self, generation: isize) {
        if self
            .cut
            .as_ref()
            .is_some_and(|cut| cut.generation == generation)
        {
            self.cut = None;
            self.consumed = Some(generation);
        }
    }

    pub fn cancel_cut(&mut self) -> bool {
        let cancelled = self.cut.take().is_some();
        #[cfg(target_os = "linux")]
        {
            self.cancel_queued_cuts(cancelled)
        }
        #[cfg(target_os = "macos")]
        cancelled
    }

    pub fn is_cut(&self, path: &Path) -> bool {
        self.cut
            .as_ref()
            .is_some_and(|cut| cut.paths.contains_key(path))
    }

    /// Check only the ownership counter while cuts are highlighted. Reading
    /// pasteboard contents is reserved for an explicit Paste command.
    pub fn refresh(&mut self) -> bool {
        if self.cut.is_none() {
            return false;
        }
        match Board::system() {
            Ok(board) => self.invalidate_if_changed(board.generation()),
            Err(_) => self.cut.take().is_some(),
        }
    }

    fn invalidate_if_changed(&mut self, generation: isize) -> bool {
        if self.consumed != Some(generation) {
            self.consumed = None;
        }
        // A provider can lose ownership while the next publish is in flight.
        // Invalidate only the old cut. A user cancellation also revokes queued cuts.
        self.cut
            .take_if(|cut| cut.generation != generation)
            .is_some()
    }
}

// The front entry remains on the UI thread during I/O. Escape can revoke
// unpublished cuts and dependent pastes before their results reach the UI.
#[cfg(target_os = "linux")]
mod queued {
    use super::{Board, Cut, FileClipboard, Paste, PathBuf, SourceIds};
    use crate::operations::volume::Id;
    use crate::tr::clipboard as tr;

    pub(crate) enum Request {
        Write(Vec<PathBuf>, Option<SourceIds>),
        Read(PathBuf, Id),
        Cancelled,
    }

    pub(crate) enum Reply {
        Offer(usize, super::Prepared),
        Written(usize, isize),
        Read(Paste, Board),
    }

    pub(crate) enum Completion {
        Notice(String),
        Transfer(Paste, PathBuf, Id),
        Ignored,
    }

    impl FileClipboard {
        pub(crate) fn enqueue(&mut self, request: Request) -> bool {
            self.pending.push_back(request);
            self.pending.len() == 1
        }

        pub(crate) fn next_work(
            &mut self,
        ) -> Option<impl FnOnce() -> Result<Reply, String> + Send + 'static + use<>> {
            while matches!(self.pending.front(), Some(Request::Cancelled)) {
                self.pending.pop_front();
            }
            let paths = match self.pending.front_mut()? {
                Request::Write(paths, _) => Some(std::mem::take(paths)),
                Request::Read(..) => None,
                Request::Cancelled => unreachable!(),
            };
            let native = self.wayland.is_some();
            Some(move || {
                // Touch only detached state on the background executor.
                let mut local = FileClipboard::default();
                let board = Board::system()?;
                if let Some(paths) = paths {
                    if native {
                        if paths.is_empty() {
                            return Err(crate::tr::common::SELECTION_REQUIRED.get().into());
                        }
                        return Ok(Reply::Offer(paths.len(), super::Prepared::new(&paths)?));
                    }
                    local.write_to(&board, &paths, None)?;
                    Ok(Reply::Written(paths.len(), board.generation()))
                } else {
                    local
                        .read_from(&board)
                        .map(|paste| Reply::Read(paste, board))
                }
            })
        }

        pub(super) fn cancel_queued_cuts(&mut self, mut cancel: bool) -> bool {
            let mut cancelled = cancel;
            for request in &mut self.pending {
                if let Request::Write(_, ids) = request {
                    cancel = ids.is_some();
                    cancelled |= cancel;
                }
                if cancel {
                    *request = Request::Cancelled;
                }
            }
            cancelled
        }

        pub(crate) fn complete(&mut self, result: Result<Reply, String>) -> Completion {
            let result = result.and_then(|reply| match reply {
                Reply::Offer(count, item)
                    if matches!(self.pending.front(), Some(Request::Write(..))) =>
                {
                    self.wayland
                        .as_mut()
                        .expect("active file offer")
                        .publish(item)
                        .map(|id| Reply::Written(count, id))
                }
                other => Ok(other),
            });
            match (self.pending.pop_front(), result) {
                (Some(Request::Write(_, ids)), Ok(Reply::Written(count, generation))) => {
                    self.consumed = None;
                    self.cut = ids.map(|paths| Cut { generation, paths });
                    Completion::Notice(if self.cut.is_some() {
                        tr::cut_hint(&count)
                    } else {
                        tr::copied_hint(&count)
                    })
                }
                (Some(Request::Write(..)), Err(error)) => {
                    // A queued Paste must not act on old files if Copy failed.
                    self.cut = None;
                    while matches!(self.pending.front(), Some(Request::Read(..))) {
                        self.pending.pop_front();
                    }
                    Completion::Notice(error)
                }
                (Some(Request::Read(destination, expected)), Ok(Reply::Read(paste, board))) => {
                    self.invalidate_if_changed(paste.generation);
                    if self.consumed == Some(paste.generation) {
                        return Completion::Notice(tr::FILES_ALREADY_MOVED.get().into());
                    }
                    match self.validate_paste(paste.paths, paste.generation, board.generation()) {
                        Ok(verified) => Completion::Transfer(verified, destination, expected),
                        Err(error) => Completion::Notice(error),
                    }
                }
                (Some(Request::Read(..)), Err(error)) => Completion::Notice(error),
                _ => Completion::Ignored,
            }
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;

        fn transaction(cut: bool) -> (Request, isize, Reply) {
            let file = PathBuf::from("/from/item");
            let ids = cut
                .then(|| SourceIds::new(std::collections::HashMap::from([(file.clone(), (2, 3))])));
            let board = Board::private();
            let paths = vec![file];
            let mut worker = FileClipboard::default();
            worker.write_to(&board, &paths, None).unwrap();
            let paste = worker.read_from(&board).unwrap();
            (
                Request::Write(paths, ids),
                paste.generation,
                Reply::Read(paste, board),
            )
        }

        #[test]
        fn fast_paste_follows_publish_and_keeps_the_original_destination() {
            for cut in [false, true] {
                let mut queue = FileClipboard::default();
                let (write, generation, read) = transaction(cut);
                assert!(queue.enqueue(write));
                assert!(queue.next_work().is_some());
                assert!(!queue.enqueue(Request::Read("/target".into(), (4, 5))));
                queue.complete(Ok(Reply::Written(1, generation)));
                assert!(queue.next_work().is_some());
                let Completion::Transfer(paste, path, id) = queue.complete(Ok(read)) else {
                    panic!("Expected a transfer");
                };
                assert_eq!(path, PathBuf::from("/target"));
                assert_eq!(id, (4, 5));
                assert_eq!(paste.cut.is_some(), cut);
                assert!(queue.next_work().is_none());
            }
        }

        #[test]
        fn escape_during_publish_or_read_discards_a_delayed_move() {
            for during_read in [false, true] {
                let mut queue = FileClipboard::default();
                let (write, generation, read) = transaction(true);
                queue.enqueue(write);
                assert!(queue.next_work().is_some());
                queue.enqueue(Request::Read("/target".into(), (4, 5)));
                let published = Ok(Reply::Written(1, generation));
                let late = if during_read {
                    queue.complete(published);
                    assert!(queue.next_work().is_some());
                    Ok(read)
                } else {
                    published
                };
                assert!(queue.cancel_cut());
                assert!(matches!(queue.complete(late), Completion::Ignored));
                assert!(queue.cut.is_none());
                assert!(queue.next_work().is_none());
            }
        }

        #[test]
        fn failed_copy_never_pastes_an_old_offer() {
            let mut queue = FileClipboard::default();
            let (write, _, _) = transaction(false);
            queue.enqueue(write);
            assert!(queue.next_work().is_some());
            queue.enqueue(Request::Read("/target".into(), (4, 5)));
            queue.complete(Err("busy".to_owned()));
            assert!(queue.next_work().is_none());
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use queued::{Completion, Request};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the local clipboard service, uses a private board"]
    fn private_pasteboard_roundtrips_multiple_files_and_consumes_only_its_cut() {
        Board::with_private(|board| {
            let mut clipboard = FileClipboard::default();
            let paths = [
                PathBuf::from("/tmp/Тестовый файл #1.txt"),
                PathBuf::from("/tmp/Folder & 100%"),
            ];
            let ids = SourceIds::new(std::collections::HashMap::from([
                (paths[0].clone(), (1, 25)),
                (paths[1].clone(), (1, 42)),
            ]));
            clipboard
                .write_to(board, &paths, Some(ids.clone()))
                .unwrap();
            let paste = clipboard.read_from(board).unwrap();
            assert_eq!(paste.paths, paths);
            assert_eq!(paste.cut.as_ref(), Some(&ids));
            assert!(paths.iter().all(|path| clipboard.is_cut(path)));
            let invalid = PathBuf::from("../invalid");
            assert!(clipboard.write_to(board, &[invalid], None).is_err());
            assert_eq!(clipboard.read_from(board).unwrap().cut.as_ref(), Some(&ids));
            // A second app can copy the same names without inheriting cut intent.
            let mut other = FileClipboard::default();
            other.write_to(board, &paths, None).unwrap();
            let external = clipboard.read_from(board).unwrap();
            assert_ne!(external.generation, paste.generation);
            assert!(external.cut.is_none());
            assert_eq!(external.paths, paths);
            clipboard.write_to(board, &paths, Some(ids)).unwrap();
            clipboard.finish_cut(paste.generation);
            let current = clipboard.read_from(board).unwrap();
            assert!(current.cut.is_some());
            clipboard.finish_cut(current.generation);
            assert!(clipboard.read_from(board).is_err());
            assert_eq!(other.read_from(board).unwrap().paths, paths);
        });
    }

    #[test]
    fn move_intent_requires_the_same_paths_and_an_unchanged_generation() {
        let file = PathBuf::from("/data/original");
        let ids = SourceIds::new(std::collections::HashMap::from([(file.clone(), (1, 25))]));
        for (paths, current) in [
            (vec![file.clone()], 11),
            (vec!["/data/replacement".into()], 10),
            (vec![], 10),
        ] {
            let mut clipboard = FileClipboard {
                cut: Some(Cut {
                    generation: 10,
                    paths: ids.clone(),
                }),
                ..Default::default()
            };
            assert!(clipboard.validate_paste(paths, 10, current).is_err());
            assert!(!clipboard.is_cut(&file));
        }
    }

    #[test]
    fn late_completion_cannot_consume_a_new_cut_or_reactivate_an_old_one() {
        let file = Path::new("/tmp/alpha");
        let mut clipboard = FileClipboard {
            cut: Some(Cut {
                generation: 7,
                paths: SourceIds::new(std::collections::HashMap::from([(file.to_owned(), (1, 2))])),
            }),
            ..Default::default()
        };
        clipboard.finish_cut(6);
        assert!(clipboard.is_cut(file));
        assert!(!clipboard.invalidate_if_changed(7));
        clipboard.finish_cut(7);
        assert_eq!(clipboard.consumed, Some(7));
        assert!(!clipboard.is_cut(file));
        clipboard.invalidate_if_changed(8);
        assert!(clipboard.consumed.is_none());
        clipboard.cut = Some(Cut {
            generation: 9,
            paths: SourceIds::new(std::collections::HashMap::from([(file.to_owned(), (1, 2))])),
        });
        assert!(clipboard.invalidate_if_changed(10));
        assert!(!clipboard.is_cut(file));
    }
}
