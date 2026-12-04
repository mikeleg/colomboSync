use super::error_messages::{self, Explanation};
use tauri::async_runtime::spawn_blocking;

/// Runs `work` on a blocking thread, so a slow disk never freezes the UI. A task that dies
/// comes out as `unexpected_failure`, converted to the error type of `work`.
pub async fn blocking<T, E>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Result<T, E>
where
    T: Send + 'static,
    E: From<Explanation> + Send + 'static,
{
    spawn_blocking(work)
        .await
        .map_err(|_| E::from(error_messages::unexpected_failure()))?
}
