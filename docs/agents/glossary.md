# Glossary (ubiquitous language)

Use these names in Rust and TypeScript. UI shows the Italian column.

| Code | UI (it) | Meaning |
|---|---|---|
| `Sync` / `SavedSync` | sincronizzazione | Saved A→B pair: `name`, `source` (A), `destination` (B), `mode`. `SyncStore` is `syncs.json`. |
| `source` / A | Da dove / A | Folder copied from. Local path, mapped drive or UNC on Windows; `/`-rooted path on macOS/Linux. |
| `destination` / B | Dove / B | Folder copied to. Never inside or equal to A, and A is never inside B. |
| `Engine` | – | The program that copies: **robocopy** on Windows, **rsync** on macOS (openrsync) and Linux (GNU rsync). Picked by `cfg` in `engine/mod.rs`; nothing outside `engine/` (`mod.rs`, `robocopy.rs`, `rsync.rs`) knows which one runs. |
| `SyncMode::Copy` | Copia | Default. Never deletes in B (robocopy `/E`, rsync `-rt` without `--delete`). |
| `SyncMode::Mirror` | Specchio | Makes B identical to A – deletes extras in B (robocopy `/MIR`, rsync `--delete`). Needs explicit consent per run. |
| `Preview` | Anteprima | Dry run (robocopy `/L`, rsync `--dry-run`): lists/counts of `new`, `updated`, `deleted`. Mandatory before every `Run`. |
| `PreviewMemo` | – | The only gate between a Preview and a Run, in Rust. It has three operations. `begin` numbers a Preview when its request arrives and returns a `Ticket`. Only `begin` makes a `Ticket`, and `preview` takes it by value. `preview` takes the dry run from the wizard as a closure, because `shared/` never imports `engine/`. It applies the path rules and `MirrorGuard` around the dry run. It keeps the last Preview (A, B, mode, counts) with its opaque `previewToken`, which `preview_sync` sends to the UI. A blocked Preview has no token. `confirm` is the check of `run_sync(sync, previewToken, consent)`. It takes the counts from the memo, never from the UI. It refuses the Run unless the token is the last Preview's, for the same A, B and mode. A Mirror that deletes also needs the `consent`. Then `confirm` applies the path rules and `MirrorGuard` again, because A can be unplugged after the Preview. On success `confirm` returns an `Admitted`, which holds the confirmed sync (A, B, mode, name, id) and the counts. Only `confirm` makes an `Admitted`, and `runner::run` requires one. The runner takes its folders from it and checks nothing else. `runner::confirm_and_run` calls `confirm` and the run in one blocking closure. It refuses a Run in flight before `confirm`, so that refusal usually keeps the Preview. Each Preview confirms one Run. "Last" is the order of the requests, not the order of the ends: `begin` makes every earlier token stale at once. |
| `Run` | copia / esecuzione | One execution of a `Sync`. Outcome `Ok` / `Error` / `Cancelled` (OK / Errore / Annullato). |
| `ActiveRun` | – | Managed state holding the engine process of the Run in flight, so the stop button and the window close can kill it. At most one Run at a time. |
| `partial` | N file copiati (parziale) | `Run.partial`: files copied before an `Error` or `Cancelled` Run stopped, a single total with no new/updated split. The file in flight is not counted. `Ok` Runs keep the Preview counts instead. |
| `History` | Storico | Append-only `history.jsonl`, one `Run` per line, newest shown first. Malformed lines are skipped. |
| `Cause` | – | `{code, folder}` – what went wrong (a mapped code: 2, 3, 5, 53, 67, 127 = engine missing; `folder` is A or B). It is what `history.jsonl` stores, mapped from the engine's exit code or error code, never from its text. |
| `Explanation` | – | `{title, advice}` – the plain-Italian sentence for the user (what happened, what to do), made in Rust from a `Cause` and the `Moment` (preview or run) when it is shown. The UI never composes messages. It is the only error a command returns (`Result<T, Explanation>`, built in `shared/error_messages.rs`); Svelte renders `title` and `advice`. |
| `MirrorGuard` | – | Blocks a mirror run when A is missing or empty, or when deleted > new + updated. Only `PreviewMemo` calls it: in `preview` and again in `confirm`, at the start of a Run. It uses the counts Rust remembered, not what the UI sends. |
| `SchemaView` | schema | The A → B diagram with counters, in the side panel of home, wizard, run and result (Storico shows its summary panel instead, `HistoryPanel`: Riepilogo, Per sincronizzazione, legend). |
