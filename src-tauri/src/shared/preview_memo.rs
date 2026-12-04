//! The only gate between a Preview and a Run. `preview` applies the path rules and MirrorGuard
//! around the dry run the wizard gives it, and remembers the result. `confirm` checks the same
//! rules once more and gives the Run an `Admitted` with its counts.

use crate::shared::domain::{Counts, Preview, SavedSync, SyncMode};
use crate::shared::error_messages::{self, Explanation};
use crate::shared::{mirror_guard, path_rules};
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// What a run needs from the preview it confirms.
struct Remembered {
    token: String,
    source: String,
    destination: String,
    mode: SyncMode,
    counts: Counts,
}

#[derive(Default)]
struct Memo {
    /// Previews started so far, in the order they were asked: the number of the newest one. Tokens
    /// differ even within the same process.
    started: u64,
    last: Option<Remembered>,
}

/// The last preview asked for, with the token the UI gets for it. A run takes its counts from
/// here, never from what the UI sends back.
///
/// A run is refused unless it brings the token of that preview, for the same A, B and mode.
/// When the run would delete from B, it also needs the consent of the user.
///
/// "Last" is the order the previews were asked in, not the order they finish in. A slow preview
/// of a share can end after a newer one. It must not take the place of the newer one.
#[derive(Default)]
pub struct PreviewMemo(Mutex<Memo>);

/// The number of a preview, taken by `PreviewMemo::begin` when its request arrives. `preview`
/// uses it up. The app has one managed `PreviewMemo`, and a `Ticket` is meant for the memo that
/// gave it. Only `begin` makes one.
#[derive(Debug)]
pub struct Ticket(u64);

/// The proof that `PreviewMemo::confirm` admitted a run. Only `confirm` makes it, and one proof
/// starts one run: `runner::run` takes it by value. It holds the confirmed sync and the counts
/// the run reports. The run reads its folders and mode from here, so it cannot use others.
#[derive(Debug, PartialEq)]
pub struct Admitted {
    sync: SavedSync,
    counts: Counts,
}

impl Admitted {
    pub fn sync(&self) -> &SavedSync {
        &self.sync
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }
}

impl PreviewMemo {
    /// A preview is requested: it is now the only one that can confirm a run, so any earlier
    /// token goes stale at once, whether this preview ends well, blocked or in an error. Call it
    /// on the task that receives the request, before the preview waits for a blocking thread.
    /// Two requests then keep their order, whatever order the threads run them in.
    pub fn begin(&self) -> Ticket {
        let mut memo = self.memo();
        memo.started += 1;
        memo.last = None;
        Ticket(memo.started)
    }

    /// Previews A to B and remembers the result for the run that confirms it. `dry_run` is the
    /// engine's dry run, which `shared/` cannot name. It is not called when A, B or the mode
    /// already say no. It runs without the memo locked, so a slow share blocks nobody.
    ///
    /// Returns the preview and its token. The token is `None` when MirrorGuard blocks the
    /// preview (`Preview.blocked`) and when a newer preview has overtaken this one.
    pub fn preview(
        &self,
        ticket: Ticket,
        source: &str,
        destination: &str,
        mode: SyncMode,
        dry_run: impl FnOnce() -> Result<Preview, Explanation>,
    ) -> Result<(Preview, Option<String>), Explanation> {
        path_rules::check_destination(source, destination)?;
        // A that cannot be read says why (unplugged disk, share down, no permission): that is not
        // the same as an A with nothing in it, and the engine would only fail on it.
        fs::metadata(source)
            .map_err(|error| error_messages::explain_source_error(&error, source, destination))?;
        // An empty A would empty B: answer "blocked" without running the engine.
        if mode == SyncMode::Mirror
            && let Some(reason) = mirror_guard::source_problem(Path::new(source))
        {
            let blocked = Preview {
                blocked: Some(reason.to_string()),
                ..Preview::default()
            };
            return Ok((blocked, None));
        }

        let mut preview = dry_run()?;
        if mode == SyncMode::Mirror {
            preview.blocked = mirror_guard::counts_problem(preview.counts()).map(str::to_string);
        }
        let token = self.remember(ticket.0, source, destination, mode, &preview);
        Ok((preview, token))
    }

    /// Keeps the finished `preview` (number `started`, from its `Ticket`) as the one a run can
    /// confirm, and returns its token. A blocked preview confirms nothing, so it gets `None`.
    /// A preview that a newer one has overtaken also gets `None` and changes nothing.
    fn remember(
        &self,
        started: u64,
        source: &str,
        destination: &str,
        mode: SyncMode,
        preview: &Preview,
    ) -> Option<String> {
        let mut memo = self.memo();
        if started != memo.started || preview.blocked.is_some() {
            return None;
        }
        let token = format!(
            "{started:x}-{:016x}",
            RandomState::new().build_hasher().finish()
        );
        memo.last = Some(Remembered {
            token: token.clone(),
            source: source.into(),
            destination: destination.into(),
            mode,
            counts: preview.counts(),
        });
        Some(token)
    }

    /// Admits the run of `sync` as the confirmation of the preview that owns `token`.
    /// Each preview confirms one run. A refused run uses its preview up too, whatever the reason:
    /// another sync, no consent, or folders that no longer pass the path rules and MirrorGuard.
    /// A may have been unplugged since the preview. A token that is not the last preview's
    /// changes nothing.
    pub fn confirm(
        &self,
        token: Option<&str>,
        sync: &SavedSync,
        consent: bool,
    ) -> Result<Admitted, Explanation> {
        let token = token
            .filter(|token| !token.is_empty())
            .ok_or_else(error_messages::run_without_preview)?;
        let remembered = self
            .memo()
            .last
            .take_if(|remembered| remembered.token == token)
            .ok_or_else(error_messages::run_with_stale_preview)?;
        if remembered.source != sync.source
            || remembered.destination != sync.destination
            || remembered.mode != sync.mode
        {
            return Err(error_messages::run_with_other_preview());
        }
        // The UI asks for the consent only when the preview shows deletions.
        if remembered.mode == SyncMode::Mirror && remembered.counts.deleted > 0 && !consent {
            return Err(error_messages::mirror_without_consent());
        }
        path_rules::check_destination(&sync.source, &sync.destination)?;
        if sync.mode == SyncMode::Mirror
            && let Some(reason) = mirror_guard::problem(Path::new(&sync.source), remembered.counts)
        {
            return Err(reason.into());
        }
        Ok(Admitted {
            sync: sync.clone(),
            counts: remembered.counts,
        })
    }

    fn memo(&self) -> MutexGuard<'_, Memo> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::domain::{FileGroup, counts, sample_sync};

    /// Real folders: `preview` asks the disk whether A can be read and has anything in it.
    struct Folders {
        _temp: tempfile::TempDir,
        a: String,
        b: String,
    }

    /// A with one file in it, B empty.
    fn folders() -> Folders {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().join("Foto");
        let b = temp.path().join("Backup");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        fs::write(a.join("foto.jpg"), "x").unwrap();
        Folders {
            a: a.to_str().unwrap().into(),
            b: b.to_str().unwrap().into(),
            _temp: temp,
        }
    }

    impl Folders {
        fn sync(&self, mode: SyncMode) -> SavedSync {
            SavedSync {
                source: self.a.clone(),
                destination: self.b.clone(),
                mode,
                ..sample_sync()
            }
        }
    }

    fn group(count: usize) -> FileGroup {
        FileGroup {
            count,
            files: Vec::new(),
        }
    }

    fn preview_of(new: usize, updated: usize, deleted: usize) -> Preview {
        Preview {
            new: group(new),
            updated: group(updated),
            deleted: group(deleted),
            ..Preview::default()
        }
    }

    /// A dry run that must not start.
    fn never() -> Result<Preview, Explanation> {
        panic!("the dry run started")
    }

    fn failing() -> Result<Preview, Explanation> {
        Err("la copia di prova è fallita".into())
    }

    /// Previews A to B with a dry run that finds `preview`.
    fn preview_in(
        memo: &PreviewMemo,
        folders: &Folders,
        mode: SyncMode,
        preview: Preview,
    ) -> Result<(Preview, Option<String>), Explanation> {
        memo.preview(memo.begin(), &folders.a, &folders.b, mode, || Ok(preview))
    }

    /// The token of a preview that `preview_in` made, which must be a good one.
    fn token_of(result: Result<(Preview, Option<String>), Explanation>) -> String {
        result.unwrap().1.unwrap()
    }

    /// A memo holding a preview of A to B in `mode`, and the token of that preview.
    fn memo_with(mode: SyncMode, preview: Preview) -> (Folders, PreviewMemo, String) {
        let folders = folders();
        let memo = PreviewMemo::default();
        let token = token_of(preview_in(&memo, &folders, mode, preview));
        (folders, memo, token)
    }

    /// Runs `attempt` after a valid preview in `mode` and checks that the token of that preview is
    /// stale afterwards.
    fn stale_after(mode: SyncMode, attempt: impl FnOnce(&PreviewMemo, &Folders)) {
        let (folders, memo, token) = memo_with(mode, preview_of(1, 0, 0));

        attempt(&memo, &folders);

        assert_eq!(
            memo.confirm(Some(&token), &folders.sync(mode), true),
            Err(error_messages::run_with_stale_preview())
        );
    }

    /// A memo that holds a preview of exactly these folders, whatever the disk says about them:
    /// the only way to reach what `confirm` checks again, because `preview` refused them first.
    fn memo_holding(
        source: &str,
        destination: &str,
        mode: SyncMode,
        counts: Counts,
    ) -> PreviewMemo {
        PreviewMemo(Mutex::new(Memo {
            started: 1,
            last: Some(Remembered {
                token: "1-held".into(),
                source: source.into(),
                destination: destination.into(),
                mode,
                counts,
            }),
        }))
    }

    #[test]
    fn a_run_takes_its_counts_from_the_preview_its_token_belongs_to_once() {
        let (folders, memo, token) = memo_with(SyncMode::Mirror, preview_of(6, 0, 5));
        let mirror = folders.sync(SyncMode::Mirror);

        assert_eq!(
            memo.confirm(Some(&token), &mirror, true),
            Ok(Admitted {
                sync: mirror.clone(),
                counts: counts(6, 0, 5)
            })
        );
        assert_eq!(
            memo.confirm(Some(&token), &mirror, true),
            Err(error_messages::run_with_stale_preview()),
            "one preview confirms one run"
        );

        let (folders, memo, token) = memo_with(SyncMode::Copy, preview_of(2, 1, 0));
        let copy = folders.sync(SyncMode::Copy);
        assert_eq!(
            memo.confirm(Some(&token), &copy, false),
            Ok(Admitted {
                sync: copy.clone(),
                counts: counts(2, 1, 0)
            }),
            "copy needs no consent"
        );
    }

    #[test]
    fn an_admitted_run_carries_the_sync_it_was_confirmed_for() {
        let (folders, memo, token) = memo_with(SyncMode::Mirror, preview_of(2, 0, 1));
        let asked = SavedSync {
            id: 42,
            name: "Archivio".into(),
            ..folders.sync(SyncMode::Mirror)
        };

        let admitted = memo.confirm(Some(&token), &asked, true).unwrap();

        assert_eq!(admitted.sync(), &asked);
        assert_eq!(admitted.counts(), counts(2, 0, 1));
    }

    #[test]
    fn a_run_without_a_token_is_refused_in_both_modes_and_keeps_the_preview() {
        for mode in [SyncMode::Copy, SyncMode::Mirror] {
            let (folders, memo, token) = memo_with(mode, preview_of(1, 0, 0));
            for missing in [None, Some("")] {
                assert_eq!(
                    memo.confirm(missing, &folders.sync(mode), true),
                    Err(error_messages::run_without_preview())
                );
            }
            assert!(
                memo.confirm(Some(&token), &folders.sync(mode), true)
                    .is_ok()
            );
        }
    }

    #[test]
    fn a_run_with_a_token_nobody_gave_is_refused_and_keeps_the_preview() {
        for mode in [SyncMode::Copy, SyncMode::Mirror] {
            let (folders, memo, token) = memo_with(mode, preview_of(1, 0, 0));
            assert_eq!(
                memo.confirm(Some("forged"), &folders.sync(mode), true),
                Err(error_messages::run_with_stale_preview())
            );
            assert!(
                memo.confirm(Some(&token), &folders.sync(mode), true)
                    .is_ok()
            );
        }
        let empty = PreviewMemo::default();
        assert_eq!(
            empty.confirm(Some("1-0"), &sample_sync(), true),
            Err(error_messages::run_with_stale_preview()),
            "before any preview"
        );
    }

    #[test]
    fn the_token_of_a_replaced_preview_is_stale_even_for_the_same_folders() {
        for mode in [SyncMode::Copy, SyncMode::Mirror] {
            let folders = folders();
            let memo = PreviewMemo::default();
            let old = token_of(preview_in(&memo, &folders, mode, preview_of(9, 9, 0)));
            let new = token_of(preview_in(&memo, &folders, mode, preview_of(1, 0, 0)));
            assert_ne!(old, new);

            assert_eq!(
                memo.confirm(Some(&old), &folders.sync(mode), true),
                Err(error_messages::run_with_stale_preview())
            );
            assert_eq!(
                memo.confirm(Some(&new), &folders.sync(mode), true),
                Ok(Admitted {
                    sync: folders.sync(mode),
                    counts: counts(1, 0, 0)
                }),
                "the newer preview is still good"
            );
        }
    }

    #[test]
    fn a_preview_that_fails_makes_the_earlier_token_stale_whatever_the_failure() {
        let refused = path_rules::refused_pairs()[0];
        for mode in [SyncMode::Copy, SyncMode::Mirror] {
            stale_after(mode, |memo, folders| {
                let result = memo.preview(memo.begin(), &folders.a, &folders.b, mode, failing);
                assert_eq!(result, Err("la copia di prova è fallita".into()));
            });
            stale_after(mode, |memo, _| {
                let result = memo.preview(memo.begin(), refused.0, refused.1, mode, never);
                assert!(result.is_err());
            });
            stale_after(mode, |memo, folders| {
                let missing = format!("{}-manca", folders.a);
                let result = memo.preview(memo.begin(), &missing, &folders.b, mode, never);
                assert!(result.is_err());
            });
        }
    }

    #[test]
    fn a_blocked_preview_has_no_token_and_makes_the_earlier_one_stale() {
        let (folders, memo, token) = memo_with(SyncMode::Mirror, preview_of(1, 0, 0));

        let (blocked, none) =
            preview_in(&memo, &folders, SyncMode::Mirror, preview_of(1, 0, 5)).unwrap();

        assert_eq!(blocked.blocked, Some(mirror_guard::TOO_MANY_DELETES.into()));
        assert_eq!(blocked.counts(), counts(1, 0, 5), "the counts still show");
        assert_eq!(none, None);
        assert_eq!(
            memo.confirm(Some(&token), &folders.sync(SyncMode::Mirror), true),
            Err(error_messages::run_with_stale_preview())
        );
    }

    #[test]
    fn a_copy_that_deletes_nothing_wrong_is_not_blocked_by_the_mirror_rule() {
        let folders = folders();
        let memo = PreviewMemo::default();

        let (preview, token) =
            preview_in(&memo, &folders, SyncMode::Copy, preview_of(0, 0, 5)).unwrap();

        assert_eq!(preview.blocked, None);
        assert!(token.is_some());
    }

    #[test]
    fn a_preview_that_a_newer_one_overtook_changes_nothing() {
        for mode in [SyncMode::Copy, SyncMode::Mirror] {
            let folders = folders();
            let memo = PreviewMemo::default();
            let mut newer_token = None;

            let (_, late) = memo
                .preview(memo.begin(), &folders.a, &folders.b, mode, || {
                    // The newer preview starts and ends while this one is still running.
                    newer_token = preview_in(&memo, &folders, mode, preview_of(1, 0, 0))
                        .unwrap()
                        .1;
                    Ok(preview_of(9, 9, 0))
                })
                .unwrap();

            assert_eq!(late, None);
            assert_eq!(
                memo.confirm(newer_token.as_deref(), &folders.sync(mode), true),
                Ok(Admitted {
                    sync: folders.sync(mode),
                    counts: counts(1, 0, 0)
                }),
                "the newer preview keeps its token"
            );
        }
    }

    #[test]
    fn previews_are_numbered_when_asked_not_when_they_start_to_run() {
        for mode in [SyncMode::Copy, SyncMode::Mirror] {
            let folders = folders();
            let memo = PreviewMemo::default();
            let first = memo.begin();
            let second = memo.begin();

            // The second request reaches the blocking thread first.
            let (_, newer) = memo
                .preview(second, &folders.a, &folders.b, mode, || {
                    Ok(preview_of(1, 0, 0))
                })
                .unwrap();
            let (_, older) = memo
                .preview(first, &folders.a, &folders.b, mode, || {
                    Ok(preview_of(9, 9, 0))
                })
                .unwrap();

            assert_eq!(older, None, "the first request is the older preview");
            assert_eq!(
                memo.confirm(newer.as_deref(), &folders.sync(mode), true),
                Ok(Admitted {
                    sync: folders.sync(mode),
                    counts: counts(1, 0, 0)
                }),
                "the second request keeps its token"
            );
        }
    }

    #[test]
    fn a_blocked_preview_that_a_newer_one_overtook_changes_nothing() {
        let folders = folders();
        let memo = PreviewMemo::default();
        let mut newer_token = None;

        let (late, _) = memo
            .preview(
                memo.begin(),
                &folders.a,
                &folders.b,
                SyncMode::Mirror,
                || {
                    newer_token =
                        preview_in(&memo, &folders, SyncMode::Mirror, preview_of(1, 0, 0))
                            .unwrap()
                            .1;
                    Ok(preview_of(0, 0, 9))
                },
            )
            .unwrap();

        assert!(late.blocked.is_some());
        assert!(newer_token.is_some());
        assert!(
            memo.confirm(
                newer_token.as_deref(),
                &folders.sync(SyncMode::Mirror),
                true
            )
            .is_ok()
        );
    }

    #[test]
    fn a_preview_enforces_the_path_rules_before_it_runs_anything() {
        for (a, b, message) in path_rules::refused_pairs() {
            for mode in [SyncMode::Copy, SyncMode::Mirror] {
                let memo = PreviewMemo::default();
                assert_eq!(
                    memo.preview(memo.begin(), a, b, mode, never),
                    Err(Explanation::from(message))
                );
            }
        }
    }

    #[test]
    fn a_preview_of_a_missing_source_says_where_to_look_in_both_modes() {
        let folders = folders();
        let missing = format!("{}-manca", folders.a);

        for mode in [SyncMode::Copy, SyncMode::Mirror] {
            let memo = PreviewMemo::default();
            let failure = memo
                .preview(memo.begin(), &missing, &folders.b, mode, never)
                .unwrap_err();
            assert_eq!(
                failure.title,
                format!("Non trovo la cartella A ({missing}).")
            );
            assert_eq!(failure.advice, "Il disco è collegato?");
        }
    }

    #[test]
    fn a_mirror_preview_of_an_empty_source_is_blocked_without_running_anything() {
        let folders = folders();
        fs::remove_file(format!("{}/foto.jpg", folders.a)).unwrap();
        let memo = PreviewMemo::default();

        let (preview, token) = memo
            .preview(
                memo.begin(),
                &folders.a,
                &folders.b,
                SyncMode::Mirror,
                never,
            )
            .unwrap();

        assert_eq!(preview.blocked, Some(mirror_guard::SOURCE_EMPTY.into()));
        assert_eq!(preview.counts(), Counts::default());
        assert_eq!(token, None);

        let (preview, token) =
            preview_in(&memo, &folders, SyncMode::Copy, preview_of(0, 0, 0)).unwrap();
        assert_eq!(preview.blocked, None, "an empty A is no problem for a copy");
        assert!(token.is_some());
    }

    #[test]
    fn a_run_of_other_folders_or_another_mode_than_its_preview_is_refused_and_uses_it_up() {
        for mode in [SyncMode::Copy, SyncMode::Mirror] {
            // What the UI asks for, instead of the previewed A, B or mode.
            let others: [fn(&Folders, SyncMode) -> SavedSync; 3] = [
                |folders, mode| SavedSync {
                    source: format!("{}-altro", folders.a),
                    ..folders.sync(mode)
                },
                |folders, mode| SavedSync {
                    destination: format!("{}-altro", folders.b),
                    ..folders.sync(mode)
                },
                |folders, mode| SavedSync {
                    mode: match mode {
                        SyncMode::Copy => SyncMode::Mirror,
                        SyncMode::Mirror => SyncMode::Copy,
                    },
                    ..folders.sync(mode)
                },
            ];
            for other in others {
                let (folders, memo, token) = memo_with(mode, preview_of(1, 0, 0));
                let asked = other(&folders, mode);
                assert_eq!(
                    memo.confirm(Some(&token), &asked, true),
                    Err(error_messages::run_with_other_preview()),
                    "{} {} {:?}",
                    asked.source,
                    asked.destination,
                    asked.mode
                );
                assert_eq!(
                    memo.confirm(Some(&token), &folders.sync(mode), true),
                    Err(error_messages::run_with_stale_preview()),
                    "refused is used up"
                );
            }
        }
    }

    #[test]
    fn a_mirror_run_that_deletes_needs_the_consent_and_one_that_deletes_nothing_does_not() {
        let (folders, memo, token) = memo_with(SyncMode::Mirror, preview_of(2, 0, 1));
        let mirror = folders.sync(SyncMode::Mirror);
        assert_eq!(
            memo.confirm(Some(&token), &mirror, false),
            Err(error_messages::mirror_without_consent())
        );
        assert_eq!(
            memo.confirm(Some(&token), &mirror, true),
            Err(error_messages::run_with_stale_preview()),
            "refused is used up: the consent goes with a new preview"
        );

        let (folders, memo, token) = memo_with(SyncMode::Mirror, preview_of(2, 0, 1));
        assert_eq!(
            memo.confirm(Some(&token), &folders.sync(SyncMode::Mirror), true),
            Ok(Admitted {
                sync: folders.sync(SyncMode::Mirror),
                counts: counts(2, 0, 1)
            })
        );

        let (folders, memo, token) = memo_with(SyncMode::Mirror, preview_of(2, 1, 0));
        assert_eq!(
            memo.confirm(Some(&token), &folders.sync(SyncMode::Mirror), false),
            Ok(Admitted {
                sync: folders.sync(SyncMode::Mirror),
                counts: counts(2, 1, 0)
            }),
            "nothing to delete: nothing to consent to"
        );
    }

    #[test]
    fn a_copy_run_without_a_matching_preview_is_refused() {
        let memo = PreviewMemo::default();
        assert_eq!(
            memo.confirm(None, &sample_sync(), true),
            Err(error_messages::run_without_preview())
        );
    }

    #[test]
    fn a_mirror_run_is_refused_when_a_was_emptied_after_its_preview_and_uses_it_up() {
        let (folders, memo, token) = memo_with(SyncMode::Mirror, preview_of(1, 0, 0));
        fs::remove_file(format!("{}/foto.jpg", folders.a)).unwrap();

        assert_eq!(
            memo.confirm(Some(&token), &folders.sync(SyncMode::Mirror), true),
            Err(mirror_guard::SOURCE_EMPTY.into())
        );
        assert_eq!(
            memo.confirm(Some(&token), &folders.sync(SyncMode::Mirror), true),
            Err(error_messages::run_with_stale_preview())
        );
    }

    #[test]
    fn a_copy_run_does_not_care_that_a_was_emptied_after_its_preview() {
        let (folders, memo, token) = memo_with(SyncMode::Copy, preview_of(1, 0, 0));
        fs::remove_file(format!("{}/foto.jpg", folders.a)).unwrap();

        assert_eq!(
            memo.confirm(Some(&token), &folders.sync(SyncMode::Copy), false),
            Ok(Admitted {
                sync: folders.sync(SyncMode::Copy),
                counts: counts(1, 0, 0)
            })
        );
    }

    #[test]
    fn a_run_checks_the_path_rules_again_in_both_modes() {
        for (a, b, message) in path_rules::refused_pairs() {
            for mode in [SyncMode::Copy, SyncMode::Mirror] {
                let memo = memo_holding(a, b, mode, counts(1, 0, 0));
                let sync = SavedSync {
                    source: a.into(),
                    destination: b.into(),
                    mode,
                    ..sample_sync()
                };

                assert_eq!(
                    memo.confirm(Some("1-held"), &sync, true),
                    Err(Explanation::from(message)),
                    "{a} -> {b}"
                );
                assert_eq!(
                    memo.confirm(Some("1-held"), &sync, true),
                    Err(error_messages::run_with_stale_preview()),
                    "refused is used up"
                );
            }
        }
    }

    #[test]
    fn a_mirror_run_checks_what_it_would_delete_again() {
        let folders = folders();
        let memo = memo_holding(&folders.a, &folders.b, SyncMode::Mirror, counts(1, 0, 5));

        assert_eq!(
            memo.confirm(Some("1-held"), &folders.sync(SyncMode::Mirror), true),
            Err(mirror_guard::TOO_MANY_DELETES.into())
        );
    }
}
