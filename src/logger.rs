// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The diagnostics subscriber: installed by `-v`, writing to standard error.

use std::io;

use tracing::Level;

/// The process already has a subscriber and one is installed again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("logger already installed")]
pub struct LoggerError;

/// Installs a subscriber writing to standard error at the level `verbosity`, the count of
/// `-v`, gives: none for 0, `INFO` for 1, `DEBUG` for 2, `TRACE` for more.
///
/// # Errors
///
/// Returns `LoggerError` when the process already has a subscriber.
pub fn install(verbosity: u8) -> Result<(), LoggerError> {
    let Some(level) = diagnostic_level(verbosity) else {
        return Ok(());
    };
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(io::stderr)
        .finish();
    // The error says no more than that a subscriber is there, which is what `LoggerError` says.
    tracing::subscriber::set_global_default(subscriber).map_err(|_| LoggerError)
}

/// The level `-v` counted as `verbosity` asks for: none for 0, `INFO` for 1, `DEBUG` for 2,
/// `TRACE` for more.
fn diagnostic_level(verbosity: u8) -> Option<Level> {
    match verbosity {
        0 => None,
        1 => Some(Level::INFO),
        2 => Some(Level::DEBUG),
        _ => Some(Level::TRACE),
    }
}

#[cfg(test)]
mod tests {
    use tracing::Level;

    use crate::error::ErrorChain;

    use super::{LoggerError, diagnostic_level, install};

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || {
        assert_send_sync_static::<LoggerError>();
    };

    #[test]
    fn verbosity_maps_to_the_diagnostic_level() {
        assert_eq!(diagnostic_level(0), None);
        assert_eq!(diagnostic_level(1), Some(Level::INFO));
        assert_eq!(diagnostic_level(2), Some(Level::DEBUG));
        assert_eq!(diagnostic_level(3), Some(Level::TRACE));
        install(0).unwrap();
    }

    /// `set_global_default` is process-global, so this is the only test that calls `install`.
    #[test]
    fn second_install_returns_logger_error() {
        install(1).unwrap();
        let error = install(1).unwrap_err();
        assert_eq!(
            ErrorChain::new(&error).to_string(),
            "error: logger already installed",
        );
    }
}
