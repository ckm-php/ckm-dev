//! The Logs page's commands: the list of logs, a read by id and Open log
//! folder. The window sends an id from the list, never a path
//! (`ck_core::logs`).

use ck_core::layout;
use ck_core::logs::{self, LogChunk, LogSource};
use ck_core::{ErrorBody, Paths};

use crate::{body, current_paths, open_folder, run_blocking};

/// The logs that exist now.
#[tauri::command]
pub async fn logs_sources() -> Result<Vec<LogSource>, ErrorBody> {
    let paths = current_paths()?;
    run_blocking(move || logs::sources(&paths)).await
}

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

/// Opens `<data>/logs` in the file manager.
#[tauri::command]
pub fn logs_open_folder(app: tauri::AppHandle) -> Result<(), ErrorBody> {
    let paths: Paths = current_paths()?;
    layout::ensure(&paths).map_err(|error| body(&error))?;
    open_folder(&app, &paths.logs_dir())
}
