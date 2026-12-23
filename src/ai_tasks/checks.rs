//! Run each confirmed check on a disposable copy so generated files cannot
//! enter the review. The shell gets a fresh environment and a private HOME.
use super::*;
use crate::shell::ShellJob;
use std::time::{Duration, Instant};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
pub(super) struct Outcome {
    pub code: Option<i32>,
    pub output: String,
}
pub(super) fn run(
    workspace: Workspace,
    review: Review,
    command: String,
    cancel: &AtomicBool,
) -> io::Result<Outcome> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let copy = workspace.branch(&review, cancel)?;
    let _scratch = Scratch(copy.task_dir);
    let work = copy.working_root;
    let temp = work.join(".rove-tmp");
    fs::create_dir(&temp)?;
    let process = crate::platform::process::isolated_check(&work, &temp, &command)?;
    if cancel.load(Ordering::Acquire) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let job = ShellJob::spawn_process(process)?;
    let began = Instant::now();
    loop {
        let timed_out = began.elapsed() > Duration::from_secs(300);
        if timed_out || cancel.load(Ordering::Acquire) {
            job.cancel();
        }
        let result = job.snapshot();
        if result.finished {
            if timed_out {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    tr::tasks::CHECK_TIMEOUT.get(),
                ));
            }
            return Ok(Outcome {
                code: result.exit_code,
                output: result.output,
            });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires the local macOS sandbox-exec service"]
    fn check_reads_proposed_result_and_cannot_access_original() {
        let base = std::env::temp_dir().join(format!(
            "rove-check-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        ));
        fs::create_dir(&base).unwrap();
        let _fixture = Scratch(base.clone());
        let src = base.join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("item"), "original").unwrap();
        let w = Workspace::prepare_with_options(
            &src,
            &[],
            ai_workspace::WorkspaceOptions {
                store_root: Some(base.join("tasks")),
                ..Default::default()
            },
        )
        .unwrap();
        fs::write(w.working_root.join("item"), "proposed").unwrap();
        let command = format!(
            "grep -q proposed item && ! cat '{}' && echo changed > item && echo verified",
            src.join("item").display()
        );
        let result = run(
            w.clone(),
            w.review().unwrap(),
            command,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(result.code, Some(0), "{}", result.output);
        assert!(result.output.contains("verified"));
        assert_eq!(
            fs::read_to_string(w.working_root.join("item")).unwrap(),
            "proposed"
        );
        assert_eq!(fs::read_to_string(src.join("item")).unwrap(), "original");
        assert_eq!(fs::read_dir(base.join("tasks")).unwrap().count(), 1);
    }
}
