//! File panel text is cached per window, independently of the listing size.
//! Only text is reused. Actions always resolve the live row and its native path.
use super::navigation::fit_name;
use crate::files::{self, FileEntry};
use chrono::{DateTime, Datelike, Local, Timelike};
use gpui::SharedString;
use std::borrow::Cow;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

const SLOTS: usize = 128;
const MAX_NAME_BYTES: usize = 1024;

#[derive(Default)]
pub(crate) struct RowLabels {
    panes: [Vec<Option<Slot>>; 2],
    last_reset: Option<Instant>,
}

struct Slot {
    name: SharedString,
    fields: Fields,
    text: Labels,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Fields {
    columns: usize,
    slash: bool,
    symlink: bool,
    directory: Option<&'static str>,
    bytes: u64,
    modified: Option<SystemTime>,
}

impl Fields {
    fn new(entry: &FileEntry, columns: usize, icons: bool) -> Self {
        Self {
            columns,
            slash: entry.is_dir && !icons,
            symlink: entry.is_symlink,
            directory: entry.is_dir.then(|| crate::tr::common::DIRECTORY_TAG.get()),
            bytes: entry.size,
            modified: entry.modified,
        }
    }

    fn format(self, filename: &str) -> Labels {
        let path = Path::new(filename);
        let extension = if self.directory.is_some() {
            None
        } else {
            path.extension().and_then(|value| value.to_str())
        };
        let stem = extension
            .and_then(|_| path.file_stem()?.to_str())
            .unwrap_or(filename);
        let mut name = Cow::Borrowed(stem);
        if self.slash {
            name.to_mut().push('/');
        }
        if self.symlink {
            name.to_mut().push('@');
        }
        let display = fit_name(&name, self.columns);
        let ext = fit_name(extension.unwrap_or_default(), 6);
        let truncated = display != name || ext != extension.unwrap_or_default();
        let size = match self.directory {
            Some(label) => label.into(),
            None => files::human_size(self.bytes).into(),
        };
        let date = self.modified.map_or_else(
            || "—".into(),
            |value| {
                let time = DateTime::<Local>::from(value);
                format!(
                    "{:02}.{:02}.{:02} {:02}:{:02}",
                    time.day(),
                    time.month(),
                    time.year().rem_euclid(100),
                    time.hour(),
                    time.minute()
                )
                .into()
            },
        );
        Labels {
            name: display.into(),
            extension: ext.into(),
            hint: truncated.then(|| SharedString::new(filename)),
            size,
            date,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Labels {
    pub name: SharedString,
    pub extension: SharedString,
    pub hint: Option<SharedString>,
    pub size: SharedString,
    pub date: SharedString,
}

impl RowLabels {
    pub(super) fn begin_frame(&mut self, now: Instant) {
        // Local timestamps can change independently of filesystem metadata
        // after changing the system time zone. Expire them without a timer.
        if self
            .last_reset
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
        {
            for slots in &mut self.panes {
                slots.clear();
            }
            self.last_reset = Some(now);
        }
    }

    pub(super) fn get(
        &mut self,
        pane: usize,
        row: usize,
        entry: &FileEntry,
        columns: usize,
        icons: bool,
    ) -> Labels {
        let fields = Fields::new(entry, columns, icons);
        if entry.name.len() > MAX_NAME_BYTES {
            return fields.format(&entry.name);
        }
        // Direct mapping also reuses rows during a one-line scroll. A new
        // tab, filter or sort can reuse an index, so compare every text input.
        let slots = &mut self.panes[pane];
        let index = row % SLOTS;
        if slots.len() <= index {
            slots.resize_with(index + 1, || None);
        }
        let slot = &mut slots[index];
        if let Some(hit) = slot
            && hit.fields == fields
            && hit.name == entry.name
        {
            return hit.text.clone();
        }
        let text = fields.format(&entry.name);
        *slot = Some(Slot {
            name: text
                .hint
                .clone()
                .unwrap_or_else(|| SharedString::new(entry.name.as_str())),
            fields,
            text: text.clone(),
        });
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;

    fn file(name: &str) -> FileEntry {
        FileEntry {
            path: Path::new("/test").join(name),
            name: name.into(),
            size: 12_345,
            is_dir: false,
            identity: None,
            mode: None,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_730_000_000)),
            is_symlink: false,
            kind: files::FileKind::Other,
        }
    }

    #[test]
    fn text_reuse_tracks_metadata_width_and_directory_style() {
        let mut cache = RowLabels::default();
        let mut entry = file("Пример.txt");
        let labels = cache.get(0, 3, &entry, 12, true);
        assert_eq!(labels.name, "Пример");
        assert_eq!(labels.extension, "txt");
        assert!(labels.hint.is_none());
        let same = cache.get(0, 3, &entry, 12, true);
        assert!(std::ptr::eq(labels.name.as_str(), same.name.as_str()));
        assert!(std::ptr::eq(labels.date.as_str(), same.date.as_str()));
        let narrow = cache.get(0, 3, &entry, 4, true);
        assert_eq!(narrow.hint.as_ref().unwrap().as_str(), entry.name);
        assert_ne!(narrow.name, labels.name);
        entry.name = "renamed.longextension".into();
        entry.size = 657;
        entry.modified = None;
        let renamed = cache.get(0, 3, &entry, 12, true);
        assert_eq!(renamed.hint.as_ref().unwrap().as_str(), entry.name);
        assert_eq!(renamed.name, "renamed");
        assert_eq!(renamed.size, "657 B");
        assert_eq!(renamed.date, "—");
        entry.name = "data.tmp".into();
        entry.is_dir = true;
        entry.is_symlink = true;
        let folder = cache.get(0, 3, &entry, 12, false);
        assert_eq!(folder.name, "data.tmp/@");
        assert!(folder.extension.is_empty());
        assert_eq!(cache.get(0, 3, &entry, 12, true).name, "data.tmp@");
        entry.is_symlink = false;
        assert_eq!(cache.get(0, 3, &entry, 12, true).name, "data.tmp");
    }

    #[test]
    fn both_panes_stay_bounded_and_refresh_local_dates() {
        let start = Instant::now();
        let mut cache = RowLabels::default();
        cache.begin_frame(start);
        for pane in 0..2 {
            let entry = file(if pane == 0 { "left.txt" } else { "right.txt" });
            for i in 0..SLOTS * 2 {
                let row = cache.get(pane, 1_000_000 + i, &entry, 20, true);
                assert_eq!(row.name, if pane == 0 { "left" } else { "right" });
            }
            assert_eq!(cache.panes[pane].len(), SLOTS);
        }
        let huge = file(&"a".repeat(MAX_NAME_BYTES + 1));
        assert!(cache.get(0, 1, &huge, 12, false).hint.is_some());
        assert_eq!(cache.panes[0][1].as_ref().unwrap().name, "left.txt");
        cache.begin_frame(start + Duration::from_millis(999));
        assert_eq!(cache.panes[0].len(), SLOTS);
        cache.begin_frame(start + Duration::from_secs(1));
        assert!(cache.panes.iter().all(Vec::is_empty));
    }

    #[test]
    #[ignore = "opt-in timing for text preparation in two 32-row viewports"]
    fn row_label_throughput() {
        const ROWS: usize = 32;
        const FRAMES: usize = 1000;
        let entries = (0..ROWS * 2)
            .map(|i| {
                let mut item = if i % 3 == 0 {
                    file(&format!("Архив за весну — снимок №{i:04}.heic"))
                } else {
                    file(&format!("report-{i:04}.txt"))
                };
                item.size *= i as u64 + 1;
                item
            })
            .collect::<Vec<_>>();
        let mut cache = RowLabels::default();
        cache.begin_frame(Instant::now());
        for (i, item) in entries.iter().enumerate() {
            assert_eq!(
                cache.get(i / ROWS, i % ROWS, item, 22, true),
                Fields::new(item, 22, true).format(&item.name)
            );
        }
        for cached in [false, true] {
            let start = Instant::now();
            for _ in 0..FRAMES {
                if cached {
                    cache.begin_frame(Instant::now());
                }
                for (i, item) in entries.iter().enumerate() {
                    let item = black_box(item);
                    let labels = if cached {
                        cache.get(i / ROWS, i % ROWS, item, 22, true)
                    } else {
                        Fields::new(item, 22, true).format(&item.name)
                    };
                    black_box(labels);
                }
            }
            eprintln!(
                "{} row labels per frame, cached={cached}, {:.2} us/frame",
                ROWS * 2,
                start.elapsed().as_secs_f64() * 1_000_000.0 / FRAMES as f64
            );
        }
    }
}
