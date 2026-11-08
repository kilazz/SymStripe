use crate::error::{Result, SymStripeError};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
enum FileOp {
    Rename { src: PathBuf, dst: PathBuf },
    Symlink { link_path: PathBuf },
}

pub struct StripingTransaction {
    ops: VecDeque<FileOp>,
    committed: bool,
}

impl StripingTransaction {
    pub fn new() -> Self {
        Self {
            ops: VecDeque::new(),
            committed: false,
        }
    }

    pub fn record_rename(&mut self, src: &Path, dst: &Path) {
        self.ops.push_back(FileOp::Rename {
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
        });
    }

    pub fn record_symlink(&mut self, link_path: &Path) {
        self.ops.push_back(FileOp::Symlink {
            link_path: link_path.to_path_buf(),
        });
    }

    pub fn commit(&mut self) {
        self.committed = true;
        self.ops.clear();
    }

    pub fn rollback(&mut self) -> Result<()> {
        let mut first_error: Option<SymStripeError> = None;

        while let Some(op) = self.ops.pop_back() {
            let result = match op {
                FileOp::Rename { src, dst } => {
                    if dst.exists() {
                        let _ = fs::remove_file(&src);
                        match fs::rename(&dst, &src) {
                            Ok(()) => continue,
                            Err(e) => Err(SymStripeError::Io {
                                context: format!(
                                    "Rollback rename failed: {} -> {}",
                                    dst.display(),
                                    src.display()
                                ),
                                source: e,
                            }),
                        }
                    } else {
                        Ok(())
                    }
                }
                FileOp::Symlink { link_path } => {
                    let _ = fs::remove_file(&link_path);
                    Ok(())
                }
            };

            if let Err(e) = result
                && first_error.is_none()
            {
                first_error = Some(e);
            }
        }

        self.committed = true;
        self.ops.clear();

        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl Drop for StripingTransaction {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.rollback();
        }
    }
}

pub fn with_transaction<F, T>(mut f: F) -> Result<T>
where
    F: FnMut(&mut StripingTransaction) -> Result<T>,
{
    let mut txn = StripingTransaction::new();
    let result = f(&mut txn);

    match result {
        Ok(val) => {
            txn.commit();
            Ok(val)
        }
        Err(e) => {
            let rollback_err = txn.rollback();
            match rollback_err {
                Ok(()) => Err(e),
                Err(rollback_e) => Err(SymStripeError::Other {
                    context: format!(
                        "Operation failed: {}. Rollback also failed: {}",
                        e, rollback_e
                    ),
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_transaction_commit() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("source.txt");
        let dst = dir.path().join("dest.txt");
        let _ = fs::File::create(&src).unwrap();

        let result: Result<()> = with_transaction(|txn| {
            fs::rename(&src, &dst).unwrap();
            txn.record_rename(&src, &dst);
            Ok(())
        });

        assert!(result.is_ok());
        assert!(dst.exists());
        assert!(!src.exists());
    }

    #[test]
    fn test_transaction_rollback() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("source.txt");
        let dst = dir.path().join("dest.txt");
        let _ = fs::File::create(&src).unwrap();

        let result: Result<()> = with_transaction(|txn| {
            fs::rename(&src, &dst).unwrap();
            txn.record_rename(&src, &dst);
            Err(SymStripeError::Validation {
                context: "simulated failure".into(),
            })
        });

        assert!(result.is_err());
        assert!(src.exists());
        assert!(!dst.exists());
    }
}
