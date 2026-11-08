use crate::error::{Result, SymStripeError};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Represents a long-running operation that can be interrupted and recovered.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationRecord {
    pub id: String,
    pub op_type: OperationType,
    pub source_path: String,
    pub target_paths: Vec<String>,
    pub started_at: u64,
    pub status: OperationStatus,
    pub files_total: u64,
    pub files_completed: u64,
}

/// Type of operation being tracked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OperationType {
    Striping,
    Revert,
}

/// Current status of an operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OperationStatus {
    InProgress,
    Completed,
    Failed,
    Interrupted,
}

/// Persistent journal of in-progress operations for crash recovery.
pub struct OperationJournal {
    journal_dir: PathBuf,
}

impl OperationJournal {
    pub fn new() -> Result<Self> {
        let journal_dir = crate::config::get_config_dir().join("operations");
        fs::create_dir_all(&journal_dir).map_err(|e| SymStripeError::Io {
            context: "Failed to create operations journal directory".into(),
            source: e,
        })?;
        Ok(Self { journal_dir })
    }

    fn journal_path(&self, op_id: &str) -> PathBuf {
        self.journal_dir.join(format!("{}.json", op_id))
    }

    pub fn record_start(&self, record: &OperationRecord) -> Result<()> {
        let path = self.journal_path(&record.id);
        let json = serde_json::to_string_pretty(record).map_err(|e| SymStripeError::Config {
            context: "Failed to serialize operation record".into(),
            source: e.to_string(),
        })?;
        fs::write(&path, json).map_err(|e| SymStripeError::Io {
            context: format!("Failed to write operation journal: {}", path.display()),
            source: e,
        })?;
        Ok(())
    }

    pub fn update_status(&self, op_id: &str, status: OperationStatus) -> Result<()> {
        let path = self.journal_path(op_id);
        if !path.exists() {
            return Err(SymStripeError::NotFound {
                path: path.to_path_buf(),
            });
        }

        let content = fs::read_to_string(&path).map_err(|e| SymStripeError::Io {
            context: format!("Failed to read operation journal: {}", path.display()),
            source: e,
        })?;

        let mut record: OperationRecord =
            serde_json::from_str(&content).map_err(|e| SymStripeError::Config {
                context: "Failed to deserialize operation record".into(),
                source: e.to_string(),
            })?;

        record.status = status;

        let json = serde_json::to_string_pretty(&record).map_err(|e| SymStripeError::Config {
            context: "Failed to serialize operation record".into(),
            source: e.to_string(),
        })?;
        fs::write(&path, json).map_err(|e| SymStripeError::Io {
            context: format!("Failed to write operation journal: {}", path.display()),
            source: e,
        })?;
        Ok(())
    }

    pub fn record_complete(&self, op_id: &str) -> Result<()> {
        let path = self.journal_path(op_id);
        let _ = fs::remove_file(&path);
        Ok(())
    }

    pub fn list_interrupted(&self) -> Result<Vec<OperationRecord>> {
        let mut records = Vec::new();

        if !self.journal_dir.exists() {
            return Ok(records);
        }

        for entry in fs::read_dir(&self.journal_dir).map_err(|e| SymStripeError::Io {
            context: format!(
                "Failed to read operations journal directory: {}",
                self.journal_dir.display()
            ),
            source: e,
        })? {
            let entry = entry.map_err(|e| SymStripeError::Io {
                context: "Failed to read journal entry".into(),
                source: e,
            })?;
            let path = entry.path();

            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }

            let content = fs::read_to_string(&path).map_err(|e| SymStripeError::Io {
                context: format!("Failed to read operation journal: {}", path.display()),
                source: e,
            })?;

            let record: OperationRecord =
                serde_json::from_str(&content).map_err(|e| SymStripeError::Config {
                    context: "Failed to deserialize operation record".into(),
                    source: e.to_string(),
                })?;

            if matches!(
                record.status,
                OperationStatus::InProgress | OperationStatus::Interrupted
            ) {
                records.push(record);
            }
        }

        Ok(records)
    }

    pub fn update_progress(&self, op_id: &str, files_completed: u64) -> Result<()> {
        let path = self.journal_path(op_id);
        if !path.exists() {
            return Ok(());
        }

        let content = fs::read_to_string(&path).map_err(|e| SymStripeError::Io {
            context: format!("Failed to read operation journal: {}", path.display()),
            source: e,
        })?;

        let mut record: OperationRecord =
            serde_json::from_str(&content).map_err(|e| SymStripeError::Config {
                context: "Failed to deserialize operation record".into(),
                source: e.to_string(),
            })?;

        record.files_completed = files_completed;

        let json = serde_json::to_string_pretty(&record).map_err(|e| SymStripeError::Config {
            context: "Failed to serialize operation record".into(),
            source: e.to_string(),
        })?;
        fs::write(&path, json).map_err(|e| SymStripeError::Io {
            context: format!("Failed to write operation journal: {}", path.display()),
            source: e,
        })?;
        Ok(())
    }
}

impl Default for OperationJournal {
    fn default() -> Self {
        Self::new().expect("Failed to initialize operation journal")
    }
}

pub fn generate_op_id(source_path: &Path) -> String {
    let timestamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let safe_name = source_path
        .to_string_lossy()
        .replace(|c: char| !c.is_alphanumeric(), "_");
    format!("op_{}_{}", timestamp, safe_name)
}
