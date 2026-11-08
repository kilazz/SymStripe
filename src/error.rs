use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::win32::winfsp_error_description;

#[derive(Debug)]
#[allow(dead_code)]
pub enum SymStripeError {
    Io {
        context: String,
        source: io::Error,
    },
    Win32 {
        context: String,
        code: u32,
    },
    WinFsp {
        context: String,
        source: String,
    },
    Config {
        context: String,
        source: String,
    },
    Validation {
        context: String,
    },
    NotFound {
        path: PathBuf,
    },
    InsufficientSpace {
        drive: PathBuf,
        required: u64,
        available: u64,
    },
    SymlinkPrivilege {
        code: u32,
        dev_mode: bool,
    },
    Manifest {
        context: String,
    },
    Aborted,
    Busy {
        job: String,
    },
    Other {
        context: String,
    },
}

impl fmt::Display for SymStripeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SymStripeError::Io { context, source } => {
                write!(f, "I/O error ({context}): {source}")
            }
            SymStripeError::Win32 { context, code } => {
                write!(
                    f,
                    "{context}: {} (Win32 code {code})",
                    winfsp_error_description(*code)
                )
            }
            SymStripeError::WinFsp { context, source } => {
                write!(f, "WinFsp error ({context}): {source}")
            }
            SymStripeError::Config { context, source } => {
                write!(f, "Config error ({context}): {source}")
            }
            SymStripeError::Validation { context } => {
                write!(f, "Validation error: {context}")
            }
            SymStripeError::NotFound { path } => {
                write!(f, "Not found: {}", path.display())
            }
            SymStripeError::InsufficientSpace {
                drive,
                required,
                available,
            } => write!(
                f,
                "Insufficient space on {}: required {} bytes, available {} bytes",
                drive.display(),
                required,
                available
            ),
            SymStripeError::SymlinkPrivilege { code, dev_mode } => {
                let dev = if *dev_mode {
                    "Developer Mode: ENABLED"
                } else {
                    "Developer Mode: DISABLED"
                };
                write!(
                    f,
                    "Symlink privilege error (Win32 code {code}). {dev}.\n\
                     Enable Windows Developer Mode or run SymStripe as Administrator."
                )
            }
            SymStripeError::Manifest { context } => {
                write!(f, "Manifest error: {context}")
            }
            SymStripeError::Aborted => {
                write!(f, "Operation aborted by user")
            }
            SymStripeError::Busy { job } => {
                write!(f, "Task '{job}' is already running")
            }
            SymStripeError::Other { context } => {
                write!(f, "{context}")
            }
        }
    }
}

impl std::error::Error for SymStripeError {}

impl From<io::Error> for SymStripeError {
    fn from(e: io::Error) -> Self {
        SymStripeError::Io {
            context: "unspecified".into(),
            source: e,
        }
    }
}

pub type Result<T> = std::result::Result<T, SymStripeError>;
