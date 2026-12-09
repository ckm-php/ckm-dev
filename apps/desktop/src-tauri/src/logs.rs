//! The log commands behind the runtime dialog's, the site's and Settings'
//! log views: a read by id. The window sends an id such as `engine`,
//! `service:nginx` or `site:myapp:access`, never a path (`ck_core::logs`).

use ck_core::ErrorBody;
use ck_core::logs::{self, LogChunk};

use crate::{current_paths, run_blocking};

/// The end of one log: at most `max_bytes`, or the reader's cap.
#[tauri::command]
pub async fn logs_tail(id: String, max_bytes: Option<u64>) -> Result<LogChunk, ErrorBody> {
    let paths = current_paths()?;
    let max_bytes = max_bytes.unwrap_or(logs::MAX_READ_BYTES);
    run_blocking(move || logs::tail(&paths, &id, max_bytes)).await
}

/// The whole lines after `offset`: Follow's poll.
#[tauri::command]
pub async fn logs_read(id: String, offset: u64) -> Result<LogChunk, ErrorBody> {
    let paths = current_paths()?;
    run_blocking(move || logs::read_from(&paths, &id, offset)).await
}
