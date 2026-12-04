//! What the integration tests of both engines have in common.

use colombo_sync_lib::run::runner::{self, ActiveRun, RunError};
use colombo_sync_lib::shared::domain::{Outcome, Preview, SavedSync, SyncMode};
use colombo_sync_lib::shared::error_messages::{self, Explanation};
use colombo_sync_lib::shared::mirror_guard;
use colombo_sync_lib::shared::preview_memo::{Admitted, PreviewMemo};
use colombo_sync_lib::shared::storage::Storage;
use colombo_sync_lib::wizard;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

pub fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

pub fn path_str(path: &Path) -> &str {
    path.to_str().unwrap()
}

pub fn set_modified(path: &Path, time: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

/// The app's data folder inside a test's temp folder.
pub fn storage_in(temp: &Path) -> Storage {
    Storage::at(temp.join("ColomboSync"))
}

pub fn saved(name: &str, a: &Path, b: &Path) -> SavedSync {
    SavedSync {
        id: 7,
        name: name.into(),
        source: path_str(a).into(),
        destination: path_str(b).into(),
        mode: SyncMode::Copy,
    }
}

pub fn saved_mirror(name: &str, a: &Path, b: &Path) -> SavedSync {
    SavedSync {
        mode: SyncMode::Mirror,
        ..saved(name, a, b)
    }
}

/// The Preview the app makes: `memo` applies the rules around the real engine's dry run, and
/// returns the preview with its token.
pub fn preview_in(
    memo: &PreviewMemo,
    a: &str,
    b: &str,
    mode: SyncMode,
) -> Result<(Preview, Option<String>), Explanation> {
    memo.preview(memo.begin(), a, b, mode, || {
        wizard::preview::dry_run(a, b, mode)
    })
}

/// Only the preview, for the tests that do not confirm a run.
pub fn preview(a: &str, b: &str, mode: SyncMode) -> Result<Preview, Explanation> {
    preview_in(&PreviewMemo::default(), a, b, mode).map(|(preview, _)| preview)
}

/// What a run needs before it starts: a real preview of `sync`, then the confirmation of the
/// user's click, with the consent a mirror asks for. The only way to an `Admitted`.
pub fn preview_and_admit(sync: &SavedSync) -> (Preview, Admitted) {
    let memo = PreviewMemo::default();
    let (preview, token) = preview_in(&memo, &sync.source, &sync.destination, sync.mode).unwrap();
    let admitted = memo.confirm(token.as_deref(), sync, true).unwrap();
    (preview, admitted)
}

/// A Mirror with an empty or missing A would empty B. The preview blocks it and `confirm`
/// refuses it, for both engines.
pub fn mirror_with_a_missing_or_empty_source_is_blocked_and_refused() {
    let temp = tempfile::tempdir().unwrap();
    let (a, b) = (temp.path().join("A"), temp.path().join("B"));
    write(&b.join("precious.txt"), "do not delete");
    let missing = temp.path().join("scollegato");
    let mirror = saved_mirror("Copia di A", &a, &b);
    let memo = PreviewMemo::default();
    let storage = storage_in(temp.path());
    let active = ActiveRun::default();
    let preview_a = || preview_in(&memo, path_str(&a), path_str(&b), SyncMode::Mirror);
    // The run that the user confirms. If the guard let it through, the engine would empty B.
    let confirm_run = |token: Option<&str>| {
        runner::confirm_and_run(&storage, &memo, &active, token, &mirror, true, |_| {}).err()
    };

    // A that exists and is empty: the guard blocks the preview, which gets no token.
    fs::create_dir_all(&a).unwrap();
    let (blocked, token) = preview_a().unwrap();
    assert_eq!(blocked.blocked.as_deref(), Some(mirror_guard::SOURCE_EMPTY));
    assert_eq!(token, None);

    // A that goes bad after a good preview: the guard blocks the run that would confirm it.
    let refused_after = |spoil: fn(&Path)| {
        write(&a.join("keep.txt"), "x");
        let (good, token) = preview_a().unwrap();
        assert_eq!(good.blocked, None);
        assert!(token.is_some());
        spoil(&a);
        assert_eq!(
            confirm_run(token.as_deref()),
            Some(RunError::Refused(Explanation::from(
                mirror_guard::SOURCE_EMPTY
            )))
        );
        assert!(b.join("precious.txt").exists());
        assert!(!storage.history_file().exists(), "nothing was recorded");
    };
    refused_after(|a| fs::remove_file(a.join("keep.txt")).unwrap()); // emptied
    refused_after(|a| fs::remove_dir_all(a).unwrap()); // unplugged

    // A that is not there at all is said as such, in Mirror too.
    let failure =
        preview_in(&memo, path_str(&missing), path_str(&b), SyncMode::Mirror).unwrap_err();
    assert_eq!(
        failure.title,
        format!("Non trovo la cartella A ({}).", path_str(&missing))
    );
}

/// `confirm_and_run` refuses a run without its preview and runs the confirmed sync, for both
/// engines.
pub fn confirm_and_run_runs_only_the_confirmed_sync() {
    let temp = tempfile::tempdir().unwrap();
    let (a, b) = (temp.path().join("A"), temp.path().join("B"));
    write(&a.join("uno.txt"), "uno");
    let storage = storage_in(temp.path());
    let sync = saved("Copia di A", &a, &b);
    let memo = PreviewMemo::default();
    let active = ActiveRun::default();
    let (_, token) = preview_in(&memo, &sync.source, &sync.destination, sync.mode).unwrap();

    let refused = runner::confirm_and_run(&storage, &memo, &active, None, &sync, true, |_| {});
    assert_eq!(
        refused.err(),
        Some(RunError::Refused(error_messages::run_without_preview()))
    );
    assert!(!b.exists(), "a refused run copies nothing");
    assert!(!storage.history_file().exists(), "nothing was recorded");

    let run = runner::confirm_and_run(
        &storage,
        &memo,
        &active,
        token.as_deref(),
        &sync,
        true,
        |_| {},
    )
    .unwrap();
    assert_eq!(run.outcome, Outcome::Ok);
    assert_eq!(
        (run.source.as_str(), run.destination.as_str()),
        (path_str(&a), path_str(&b))
    );
    assert_eq!(fs::read_to_string(b.join("uno.txt")).unwrap(), "uno");
}
