//! Desktop logging: stdout plus a daily rotating log file in the profile dir.
//!
//! Files are `<prefix>.<YYYY-MM-DD>.log` (`brumm` for the core's process, `brumm-window` for the
//! desktop window); only the newest `KEPT_LOG_FILES` of each stay. The file is
//! written from a background thread (`tracing_appender::non_blocking`), so the UI thread never
//! waits on disk. Without a writable profile dir the app still starts, logging to stdout only.

use std::path::Path;

use tracing_appender::{
    non_blocking::WorkerGuard,
    rolling::{RollingFileAppender, Rotation},
};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

const DEFAULT_LOG_FILTER: &str = "brumm=info,brumm_core=info,warn";
/// The process that runs the core: `brumm --background`, or the iOS app.
pub const CORE_LOG: &str = "brumm";
/// The desktop window (a client of `brumm --background`).
#[cfg(desktop)]
pub const WINDOW_LOG: &str = "brumm-window";
const LOG_FILE_SUFFIX: &str = "log";
/// One week of daily files.
const KEPT_LOG_FILES: usize = 7;

/// Installs the global subscriber. `RUST_LOG` overrides the default filter for both outputs.
/// The returned guard flushes the log file when dropped: keep it alive until `main` returns.
#[must_use]
pub fn init(data_dir: &Path, file_prefix: &str) -> Option<WorkerGuard> {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG_FILTER));
    let (file_layer, guard, file_error) = match file_appender(data_dir, file_prefix) {
        Ok(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let layer = tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(writer);
            (Some(layer), Some(guard), None)
        }
        Err(err) => (None, None, Some(err)),
    };
    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(file_layer)
        .init();
    if let Some(err) = file_error {
        tracing::warn!(%err, "no log file, logging to stdout only");
    }
    guard
}

fn file_appender(
    data_dir: &Path,
    file_prefix: &str,
) -> Result<RollingFileAppender, tracing_appender::rolling::InitError> {
    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(file_prefix)
        .filename_suffix(LOG_FILE_SUFFIX)
        .max_log_files(KEPT_LOG_FILES)
        .build(data_dir)
}
