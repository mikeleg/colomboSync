//! The dry run of a Preview: asks the engine what a Run would do and touches nothing. The rules
//! that decide whether it may start, and the memory of its result, are `PreviewMemo`'s. No Tauri
//! types.

use crate::engine;
use crate::shared::domain::{Preview, SyncMode};
use crate::shared::error_messages::{self, Explanation, Moment};

/// Lists what a Run would do. Blocks until the engine exits.
pub fn dry_run(source: &str, destination: &str, mode: SyncMode) -> Result<Preview, Explanation> {
    let finished = engine::dry_run(mode, source, destination).map_err(|error| {
        // Never the raw OS error: either the engine is not installed or it is a generic failure.
        error_messages::describe(
            engine::missing_engine(&error),
            source,
            destination,
            Moment::Preview,
        )
    })?;

    if !engine::is_success(finished.code) {
        let cause = engine::find_cause(finished.code, &finished.log, source, destination);
        return Err(error_messages::describe(
            cause,
            source,
            destination,
            Moment::Preview,
        ));
    }
    Ok(engine::parse_preview(&finished.log, source, destination))
}
