//! SFTP workers publish counters only. The view samples them at most ten times
//! per second, independently of the SSH packet rate.
use super::{Job, Rove};
use crate::{files::human_size, kit, tr::remote as text};
use gpui::{Context, Timer};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

impl Job {
    pub(super) fn observe_progress(self: &Arc<Self>, cx: &mut Context<Rove>) {
        let tick = self.clone();
        cx.spawn(async move |view, cx| {
            let mut last = 0;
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
                    let state = tick.bytes.load(Ordering::Relaxed);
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

    pub(super) fn status(&self) -> (String, Option<f32>) {
        if self.cancel.load(Ordering::Acquire) {
            return (text::STOPPING.get().into(), None);
        }
        let done = self.bytes.load(Ordering::Relaxed);
        let label = if done != 0 {
            text::transferred(&human_size(done))
        } else {
            text::WORKING.get().into()
        };
        (label, None)
    }
}

pub(crate) fn describe(done: u64, total: u64, elapsed: Duration) -> (String, f32) {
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
    fn preview_status_tracks_cancellation() {
        let job = Job::default();
        assert_eq!(job.status(), (text::WORKING.get().into(), None));
        job.cancel.store(true, Ordering::Release);
        assert_eq!(job.status(), (text::STOPPING.get().into(), None));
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
