use crate::ErrorLocation;
use crate::RuleError;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

/// A failure to evaluate a policy file or validate its rules.
#[derive(Debug, Error)]
pub enum Error {
    #[error("{}:{}:{}:\nerror: {message}", .location.path, .location.range.start.line, .location.range.start.column)]
    Parse {
        location: ErrorLocation,
        message: String,
    },
    #[error(transparent)]
    Rule(#[from] RuleError),
}

impl Error {
    /// Return the one-based source range when the failure has a span.
    pub fn location(&self) -> Option<ErrorLocation> {
        match self {
            Error::Parse { location, .. } => Some(location.clone()),
            Error::Rule(error) => error.location(),
        }
    }
}
