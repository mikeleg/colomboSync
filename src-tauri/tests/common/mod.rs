//! What the integration tests of both engines have in common.

use colombo_sync_lib::shared::domain::{Preview, SavedSync, SyncMode};
use colombo_sync_lib::shared::error_messages::Explanation;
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
