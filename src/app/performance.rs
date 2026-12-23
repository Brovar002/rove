//! Opt-in timing for isolated development launches. Never log file names,
//! argument values or directory contents.
use super::Rove;
use gpui::{Context, ScrollStrategy, Window};
use std::time::Instant;

pub(super) struct Probe {
    frames: usize,
    times: Vec<u64>,
    last: Option<Instant>,
}

impl Probe {
    pub(super) fn from_env() -> Option<Self> {
        if std::env::var("ROVE_BENCH_READY").as_deref() != Ok("1")
            || ["ROVE_STATE_DIR", "ROVE_TASKS_DIR"].iter().any(|key| {
                std::env::var_os(key)
                    .is_none_or(|value| !std::path::Path::new(&value).is_absolute())
            })
        {
            return None;
        }
        let frames = std::env::var("ROVE_BENCH_FRAMES")
            .ok()
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|n| (1..=600).contains(n))
            .unwrap_or(0);
        Some(Self {
            frames,
            times: Vec::with_capacity(frames),
            last: None,
        })
    }

    fn step(&mut self, now: Instant) -> bool {
        if let Some(last) = self.last.replace(now) {
            self.times.push(now.duration_since(last).as_micros() as u64);
        } else {
            eprintln!("ROVE_BENCH_READY");
        }
        if self.times.len() < self.frames {
            return true;
        }
        if self.frames > 0 {
            self.times.sort_unstable();
            let at = |pct: usize| self.times[(pct * self.frames).div_ceil(100) - 1];
            eprintln!(
                "ROVE_BENCH_SCROLL frames={} median_us={} p95_us={} max_us={}",
                self.frames,
                at(50),
                at(95),
                at(100)
            );
        }
        false
    }
}

impl Rove {
    pub(crate) fn observe_benchmark_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.probe.is_none()
            || self.panes.iter().any(|p| {
                let tab = p.tab();
                tab.loading || tab.error.is_some() || tab.directory_id.is_none()
            })
        {
            return;
        }
        let Some(mut probe) = self.probe.take() else {
            return;
        };
        let view = cx.entity().downgrade();
        window.on_next_frame(move |_, app| {
            if probe.step(Instant::now()) {
                let _ = view.update(app, |view, cx| {
                    let tab = view.panes[0].tab();
                    let row = ((probe.times.len() + 1) * 3) % tab.visible.len().max(1);
                    tab.scroll.scroll_to_item_strict(row, ScrollStrategy::Top);
                    view.probe = Some(probe);
                    cx.notify();
                });
            }
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_frame_is_excluded_and_probe_stops_at_requested_sample_count() {
        let mut p = Probe {
            frames: 2,
            times: Vec::new(),
            last: None,
        };
        let start = Instant::now();
        assert!(p.step(start));
        assert!(p.step(start + std::time::Duration::from_micros(20)));
        assert!(!p.step(start + std::time::Duration::from_micros(27)));
        assert_eq!(p.times, [7, 20]);
    }
}
