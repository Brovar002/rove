//! SFTP workers publish counters only. The view samples them at most ten times
//! per second, independently of the SSH packet rate.
use super::{Job, Rove};
use crate::{files::human_size, kit, tr::remote as text};
use gpui::{Context, Timer};
use std::sync::{Arc, atomic::Ordering};
use std::time::{Duration, Instant};

pub(super) struct Plan {
    total: u64,
    skipped: usize,
    started: Instant,
}

impl Job {
    pub(super) fn record(&self, done: u64, total: u64, skipped: usize) {
        self.plan.get_or_init(|| Plan {
            total,
            skipped,
            started: Instant::now(),
        });
        self.bytes.store(done, Ordering::Relaxed);
    }

    pub(super) fn observe_progress(self: &Arc<Self>, cx: &mut Context<Rove>) {
        let tick = self.clone();
        cx.spawn(async move |view, cx| {
            let mut last = (0, None);
            loop {
                Timer::after(Duration::from_millis(100)).await;
                let active = view.update(cx, |this, cx| {
                    if !this
                        .remote
                        .job
                        .as_ref()
                        .is_some_and(|job| Arc::ptr_eq(job, &tick))
                    {
                        return false;
                    }
                    // Refresh an average rate even if the transfer has stalled.
                    let state = (
                        tick.bytes.load(Ordering::Relaxed),
                        tick.plan.get().map(|plan| plan.started.elapsed().as_secs()),
                    );
                    if state != last {
                        last = state;
                        cx.notify();
                    }
                    true
                });
                if !active.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn summary(&self, title: &str) -> String {
        match self.plan.get() {
            Some(plan) if plan.skipped != 0 => text::TransferSkipped {
                title: &title,
                count: &plan.skipped,
            }
            .render(),
            _ => text::done(&title),
        }
    }

    pub(super) fn status(&self, transfer: bool) -> (String, Option<f32>) {
        if self.cancel.load(Ordering::Acquire) {
            return (text::STOPPING.get().into(), None);
        }
        let done = self.bytes.load(Ordering::Relaxed);
        if let Some(plan) = self.plan.get() {
            let (label, fraction) = describe(done, plan.total, plan.started.elapsed());
            return (label, Some(fraction));
        }
        let label = if transfer {
            text::MEASURING.get().into()
        } else if done != 0 {
            text::transferred(&human_size(done))
        } else {
            text::WORKING.get().into()
        };
        (label, None)
    }
}

fn describe(done: u64, total: u64, elapsed: Duration) -> (String, f32) {
    // All bytes may have arrived before the final rename has been confirmed.
    if done >= total {
        return (text::PUBLISHING.get().into(), 1.);
    }
    let fraction = done as f64 / total as f64;
    let percent = (u128::from(done) * 100) / u128::from(total);
    let mut label = format!("{percent}%   {} / {}", human_size(done), human_size(total));
    if done > 0 && elapsed >= Duration::from_millis(300) {
        let rate = done as f64 / elapsed.as_secs_f64();
        let eta = ((total - done) as f64 / rate).ceil() as u64;
        label.push_str("   ·   ");
        label.push_str(
            &text::TransferEstimate {
                rate: &human_size(rate.round() as u64),
                eta: &kit::duration(eta),
            }
            .render(),
        );
    }
    (label, fraction as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_status_distinguishes_scan_empty_publish_and_cancellation() {
        let job = Job::default();
        assert_eq!(job.status(true), (text::MEASURING.get().into(), None));
        job.record(0, 0, 2);
        assert_eq!(job.status(true), (text::PUBLISHING.get().into(), Some(1.0)));
        assert!(job.summary("test").contains('2'));
        job.cancel.store(true, Ordering::Release);
        assert_eq!(job.status(true), (text::STOPPING.get().into(), None));
    }

    #[test]
    fn transfer_estimates_only_start_with_measured_data_and_round_up() {
        let (label, ratio) = describe(2_000, 5_001, Duration::from_secs(2));
        assert!(label.starts_with("39%"));
        assert!(label.contains("1.0 KB"));
        assert!(label.contains("00:04"));
        assert!((ratio - 0.4).abs() < 0.001);
        assert!(!describe(0, 100, Duration::from_secs(2)).0.contains(':'));
        assert!(!describe(20, 100, Duration::ZERO).0.contains(':'));
        assert!(
            describe(u64::MAX - 1, u64::MAX, Duration::from_secs(1))
                .0
                .starts_with("99%")
        );
    }
}
