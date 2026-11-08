use crate::error::{Result, SymStripeError};
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;
use std::sync::mpsc::channel;
use std::time::Duration;

/// Watches a directory for file changes and invokes a callback on each event.
/// Used for live auto-detection of game asset updates (.ucas, .pak, etc.).
pub struct DirectoryWatcher {
    watcher: RecommendedWatcher,
}

impl DirectoryWatcher {
    /// Creates a new watcher for the given directory path.
    /// The callback is invoked for every filesystem event in the directory tree.
    pub fn new<F>(path: &Path, mut callback: F) -> Result<Self>
    where
        F: FnMut(Event) + Send + 'static,
    {
        let (tx, rx) = channel();

        let mut watcher = RecommendedWatcher::new(
            move |res: notify::Result<Event>| {
                let _ = tx.send(res);
            },
            Config::default().with_poll_interval(Duration::from_secs(2)),
        )
        .map_err(|e| SymStripeError::Io {
            context: "Failed to create filesystem watcher".into(),
            source: std::io::Error::other(e.to_string()),
        })?;

        watcher
            .watch(path, RecursiveMode::Recursive)
            .map_err(|e| SymStripeError::Io {
                context: format!("Failed to watch directory: {}", path.display()),
                source: std::io::Error::other(e.to_string()),
            })?;

        // Background thread to drain and dispatch file events
        std::thread::spawn(move || {
            for res in rx {
                match res {
                    Ok(event) => callback(event),
                    Err(e) => eprintln!("Watch error: {}", e),
                }
            }
        });

        Ok(Self { watcher })
    }

    /// Returns the underlying recommended watcher reference.
    pub fn inner(&self) -> &RecommendedWatcher {
        &self.watcher
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_watcher_creation() {
        let dir = TempDir::new().unwrap();
        let result = DirectoryWatcher::new(dir.path(), |_| {});
        assert!(result.is_ok());
    }
}
