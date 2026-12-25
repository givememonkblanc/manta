//! Typed verification failures so callers can map them to stable process exit codes.
//!
//! Exit-code contract for `--verify` one-shot runs:
//! * `0`  the acceptance command passed after the agent finished
//! * `10` the acceptance command ran and still failed (including exhausted repair attempts)
//! * `11` the run ended without a verified result (unresolved operations, cancellation)
//! * `12` the acceptance command could not be run at all
//!
//! Any other failure (provider error, bad configuration, ...) keeps exit code `1`.
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyFailureKind {
    CheckFailed,
    Incomplete,
    CouldNotRun,
}

impl VerifyFailureKind {
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::CheckFailed => 10,
            Self::Incomplete => 11,
            Self::CouldNotRun => 12,
        }
    }
}

#[derive(Debug)]
pub struct VerifyFailure {
    pub kind: VerifyFailureKind,
    message: String,
}

impl VerifyFailure {
    pub fn error(kind: VerifyFailureKind, message: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self {
            kind,
            message: message.into(),
        })
    }
}

impl fmt::Display for VerifyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for VerifyFailure {}
