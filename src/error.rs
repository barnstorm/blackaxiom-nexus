use std::fmt;

/// Stable machine-readable error codes shared by all packages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    InvalidSchema,
    UnknownReference,
    NotAuthorised,
    PreconditionFailed,
    InsufficientResource,
    RevisionConflict,
    DuplicateConflict,
    InvalidTransition,
    IncompatibleVersion,
    WorkLimitReached,
    StaleCursor,
    Unsupported,
    Internal,
}

const ALL_CODES: [ErrorCode; 13] = [
    ErrorCode::InvalidSchema,
    ErrorCode::UnknownReference,
    ErrorCode::NotAuthorised,
    ErrorCode::PreconditionFailed,
    ErrorCode::InsufficientResource,
    ErrorCode::RevisionConflict,
    ErrorCode::DuplicateConflict,
    ErrorCode::InvalidTransition,
    ErrorCode::IncompatibleVersion,
    ErrorCode::WorkLimitReached,
    ErrorCode::StaleCursor,
    ErrorCode::Unsupported,
    ErrorCode::Internal,
];

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidSchema => "INVALID_SCHEMA",
            ErrorCode::UnknownReference => "UNKNOWN_REFERENCE",
            ErrorCode::NotAuthorised => "NOT_AUTHORISED",
            ErrorCode::PreconditionFailed => "PRECONDITION_FAILED",
            ErrorCode::InsufficientResource => "INSUFFICIENT_RESOURCE",
            ErrorCode::RevisionConflict => "REVISION_CONFLICT",
            ErrorCode::DuplicateConflict => "DUPLICATE_CONFLICT",
            ErrorCode::InvalidTransition => "INVALID_TRANSITION",
            ErrorCode::IncompatibleVersion => "INCOMPATIBLE_VERSION",
            ErrorCode::WorkLimitReached => "WORK_LIMIT_REACHED",
            ErrorCode::StaleCursor => "STALE_CURSOR",
            ErrorCode::Unsupported => "UNSUPPORTED",
            ErrorCode::Internal => "INTERNAL",
        }
    }

    pub fn parse(s: &str) -> Option<ErrorCode> {
        ALL_CODES.into_iter().find(|c| c.as_str() == s)
    }

    /// Fixed-width status for the native ABI. Zero is success.
    pub fn abi_status(self) -> i32 {
        match self {
            ErrorCode::Internal => 99,
            c => ALL_CODES.iter().position(|x| *x == c).unwrap() as i32 + 1,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NexusError {
    pub code: ErrorCode,
    pub message: String,
}

impl NexusError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        NexusError { code, message: message.into() }
    }
}

impl fmt::Display for NexusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for NexusError {}

pub type Result<T> = std::result::Result<T, NexusError>;
