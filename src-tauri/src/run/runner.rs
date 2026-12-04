//! A Run end to end: copy engine + progress + storage + history. No Tauri types.

use super::progress::{Progress, StdoutFollower};
use crate::engine::{self, Verdict};
use crate::shared::domain::{Counts, Outcome, Run, SavedSync, SyncMode};
use crate::shared::error_messages::{self, Explanation};
use crate::shared::history_store;
use crate::shared::preview_memo::{Admitted, PreviewMemo};
use crate::shared::storage::Storage;
use chrono::Local;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// The engine process of the Run in progress, shared so another thread can stop it.
#[derive(Default)]
pub struct ActiveRun {
    child: Mutex<Option<Child>>,
    cancelled: AtomicBool,
    exit_when_done: AtomicBool,
}

impl ActiveRun {
    /// A Run is in flight: from the engine's start until its history line is written.
    pub fn is_running(&self) -> bool {
        self.slot().is_some()
    }

    /// Kills the engine process; the Run then ends as `Cancelled`. `false` when nothing is running.
    /// `exit_when_done` (the app is closing) is remembered either way, so the caller of `run` can
    /// exit after the history line is written; when `false` is returned there is no run left to
    /// wait for.
    pub fn cancel(&self, exit_when_done: bool) -> bool {
        let mut slot = self.slot();
        if exit_when_done {
            self.exit_when_done.store(true, Ordering::SeqCst);
        }
        let Some(child) = slot.as_mut() else {
            return false;
        };
        self.cancelled.store(true, Ordering::SeqCst);
        let _ = child.kill();
        true
    }

    pub fn exit_when_done(&self) -> bool {
        self.exit_when_done.load(Ordering::SeqCst)
    }

    fn slot(&self) -> MutexGuard<'_, Option<Child>> {
        self.child.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the engine; what it writes comes back from the returned reader.
    fn start(
        &self,
        mode: SyncMode,
        source: &str,
        destination: &str,
        log: &Path,
    ) -> Result<Box<dyn Read + Send>, StartError> {
        let mut slot = self.slot();
        if slot.is_some() {
            return Err(StartError::Busy);
        }
        let (child, stdout) =
            engine::spawn(mode, source, destination, log).map_err(StartError::Failed)?;
        self.cancelled.store(false, Ordering::SeqCst);
        self.exit_when_done.store(false, Ordering::SeqCst);
        *slot = Some(child);
        Ok(stdout)
    }

    /// Waits for the engine to exit without holding the lock, so `cancel` stays possible.
    fn wait(&self) -> io::Result<ExitStatus> {
        loop {
            {
                let mut slot = self.slot();
                let child = slot
                    .as_mut()
                    .ok_or_else(|| io::Error::other("no engine process"))?;
                if let Some(status) = child.try_wait()? {
                    return Ok(status);
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

/// Frees the `ActiveRun` slot when `run` ends on any path, and makes sure the engine process is gone.
struct SlotGuard<'a>(&'a ActiveRun);

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.slot().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

enum StartError {
    /// Another Run is in flight.
    Busy,
    /// The engine process could not be started.
    Failed(io::Error),
}

/// Why `run` returned no `Run`.
#[derive(Debug)]
pub enum RunError {
    /// Another Run took the slot first. The engine did not start and nothing was recorded.
    Busy,
    /// The Run could not be prepared, followed or recorded.
    Failed(Explanation),
}

impl From<Explanation> for RunError {
    fn from(explanation: Explanation) -> Self {
        Self::Failed(explanation)
    }
}

/// Progress is reported at most this often (the engine can print thousands of lines a second).
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// Confirms the preview of `sync` and starts its Run, back to back. The check of A in `confirm`
/// and the start of the engine have a short gap between them.
///
/// The outer `Err` means the Run was refused and nothing started: another Run is in flight, or
/// `PreviewMemo::confirm` said no. The inner `Result` is the answer of `run`. A caller that acts
/// after a Run, such as closing the app, acts only on the inner one.
///
/// A Run in flight is refused before `confirm`, so the preview usually stays valid for a retry.
/// Another Run can still take the slot after that check. `run` then says `Busy`, which is also
/// an outer `Err`. In that rare race `confirm` has used up the preview.
pub fn confirm_and_run(
    storage: &Storage,
    memo: &PreviewMemo,
    active: &ActiveRun,
    token: Option<&str>,
    sync: &SavedSync,
    consent: bool,
    on_progress: impl FnMut(&Progress),
) -> Result<Result<Run, Explanation>, Explanation> {
    if active.is_running() {
        return Err(error_messages::run_already_in_progress());
    }
    let admitted = memo.confirm(token, sync, consent)?;
    match run(storage, admitted, active, on_progress) {
        Err(RunError::Busy) => Err(error_messages::run_already_in_progress()),
        Err(RunError::Failed(explanation)) => Ok(Err(explanation)),
        Ok(run) => Ok(Ok(run)),
    }
}

/// Real run. `Ok(Run)` means the history line is written. Its outcome is `Ok`, `Error` or
/// `Cancelled`, also when the engine cannot be started.
///
/// It returns `Err(RunError::Busy)` when another Run holds the slot. In that case nothing started.
/// It returns `Err(RunError::Failed)` when the logs folder cannot be made, when the engine
/// cannot be followed, or when the history cannot be written.
///
/// The caller must hold an `Admitted` from `PreviewMemo::confirm`. That call checked the token,
/// the consent, the path rules and MirrorGuard for the sync it holds. `run` takes A, B, the mode,
/// the name and the id from `admitted`, and does not check them again.
/// The counts of `admitted` give the total of `on_progress`. `run` calls it at most every
/// `PROGRESS_EVERY` while the engine writes, and once more when the engine output ends.
pub fn run(
    storage: &Storage,
    admitted: Admitted,
    active: &ActiveRun,
    mut on_progress: impl FnMut(&Progress),
) -> Result<Run, RunError> {
    let counts = admitted.counts();
    let sync = admitted.sync();
    let (source, destination, mode) = (sync.source.as_str(), sync.destination.as_str(), sync.mode);
    let started = Local::now();
    let log = storage.log_file(&sync.name, started.naive_local());
    fs::create_dir_all(storage.logs_dir()).map_err(|_| error_messages::cannot_prepare_logs())?;

    let clock = Instant::now();
    // Every way a Run can end is made and written to the history here.
    let save = |verdict: Verdict| -> Result<Run, RunError> {
        let (outcome, counts, partial, cause) = match verdict {
            Verdict::Ok => (Outcome::Ok, counts, None, None),
            Verdict::Cancelled { partial } => {
                (Outcome::Cancelled, Counts::default(), Some(partial), None)
            }
            Verdict::Error { cause, partial } => {
                (Outcome::Error, Counts::default(), Some(partial), cause)
            }
        };
        let run = Run {
            sync_id: Some(sync.id),
            sync_name: sync.name.clone(),
            source: source.to_string(),
            destination: destination.to_string(),
            mode,
            new: counts.new,
            updated: counts.updated,
            deleted: counts.deleted,
            duration_ms: clock.elapsed().as_millis() as u64,
            outcome,
            started_at: started.to_rfc3339(),
            log_path: log.to_string_lossy().into_owned(),
            partial,
            cause,
        };
        history_store::append(&storage.history_file(), &run)
            .map_err(|_| error_messages::cannot_write_history())?;
        Ok(run)
    };
    let mut stdout = match active.start(mode, source, destination, &log) {
        Ok(stdout) => stdout,
        Err(StartError::Busy) => return Err(RunError::Busy),
        // The engine could not even start: a failed Run like any other, in the history.
        Err(StartError::Failed(error)) => {
            return save(Verdict::Error {
                cause: engine::missing_engine(&error),
                partial: 0,
            });
        }
    };
    let _slot = SlotGuard(active);
    let total = counts.total();
    let mut follower = StdoutFollower::default();
    let progress = |follower: &StdoutFollower| {
        Progress::new(
            sync.name.clone(),
            follower.done().min(total),
            total,
            clock.elapsed().as_millis() as u64,
            follower.current_file(),
        )
    };
    let mut last_report: Option<Instant> = None;
    let mut chunk = [0u8; 8192];
    // Ends at EOF: the engine exited or was killed.
    while let Ok(n @ 1..) = stdout.read(&mut chunk) {
        follower.feed(&chunk[..n]);
        if last_report.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) {
            last_report = Some(Instant::now());
            on_progress(&progress(&follower));
        }
    }
    // The state the throttle may have skipped, so the UI ends on the real count.
    on_progress(&progress(&follower));
    let status = active
        .wait()
        .map_err(|_| error_messages::cannot_follow_engine())?;

    let cancelled = active.cancelled.load(Ordering::SeqCst);
    let code = engine::exit_code(status).map_err(|_| error_messages::cannot_follow_engine())?;
    save(engine::verdict(code, cancelled, &log, source, destination))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::domain::{Preview, sample_sync};
    use std::process::{Command, Stdio};

    /// A process that outlives the test, in the slot of `active`: a Run is in flight until the
    /// returned guard drops and kills it.
    fn run_in_flight(active: &ActiveRun) -> SlotGuard<'_> {
        #[cfg(windows)]
        let mut idle = Command::new("ping");
        #[cfg(windows)]
        idle.args(["-n", "60", "127.0.0.1"]);
        #[cfg(unix)]
        let mut idle = Command::new("sleep");
        #[cfg(unix)]
        idle.arg("60");
        let child = idle.stdout(Stdio::null()).spawn().unwrap();
        *active.slot() = Some(child);
        SlotGuard(active)
    }

    /// Real folders, a memo holding a good preview of them, and the token of that preview.
    fn previewed() -> (tempfile::TempDir, Storage, PreviewMemo, SavedSync, String) {
        let temp = tempfile::tempdir().unwrap();
        let (a, b) = (temp.path().join("A"), temp.path().join("B"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("uno.txt"), "uno").unwrap();
        let sync = SavedSync {
            source: a.to_str().unwrap().into(),
            destination: b.to_str().unwrap().into(),
            ..sample_sync()
        };
        let memo = PreviewMemo::default();
        let (_, token) = memo
            .preview(
                memo.begin(),
                &sync.source,
                &sync.destination,
                sync.mode,
                || Ok(Preview::default()),
            )
            .unwrap();
        let storage = Storage::at(temp.path().join("ColomboSync"));
        (temp, storage, memo, sync, token.unwrap())
    }

    #[test]
    fn a_run_refused_because_another_is_in_flight_keeps_its_preview() {
        let (_temp, storage, memo, sync, token) = previewed();
        let active = ActiveRun::default();
        let in_flight = run_in_flight(&active);

        let result = confirm_and_run(&storage, &memo, &active, Some(&token), &sync, false, |_| {});

        assert_eq!(
            result.err(),
            Some(error_messages::run_already_in_progress())
        );
        drop(in_flight);
        assert!(
            memo.confirm(Some(&token), &sync, false).is_ok(),
            "the token still confirms once the slot is free"
        );
    }

    #[test]
    fn a_run_that_finds_the_slot_taken_says_busy_and_records_nothing() {
        let (_temp, storage, memo, sync, token) = previewed();
        let admitted = memo.confirm(Some(&token), &sync, false).unwrap();
        let active = ActiveRun::default();
        let _in_flight = run_in_flight(&active);

        let result = run(&storage, admitted, &active, |_| {});

        assert!(matches!(result, Err(RunError::Busy)), "{result:?}");
        assert!(!storage.history_file().exists(), "nothing was recorded");
    }

    #[test]
    fn a_run_that_confirm_refuses_is_refused_before_anything_starts() {
        let (_temp, storage, memo, sync, _) = previewed();
        let active = ActiveRun::default();

        let result = confirm_and_run(&storage, &memo, &active, None, &sync, false, |_| {});

        assert_eq!(result.err(), Some(error_messages::run_without_preview()));
        assert!(!active.is_running());
        assert!(!storage.history_file().exists(), "nothing was recorded");
    }

    #[test]
    fn exit_request_is_remembered_even_when_no_run_is_active() {
        let active = ActiveRun::default();
        assert!(!active.cancel(false));
        assert!(!active.exit_when_done());
        assert!(!active.cancel(true), "nothing to stop");
        assert!(active.exit_when_done());
    }
}
