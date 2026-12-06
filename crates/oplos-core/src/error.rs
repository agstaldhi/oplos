use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorSeverity {
    Recoverable,  // Toast
    ActionNeeded, // Banner
    Fatal,        // Dialog + log
}

#[derive(Debug, Clone)]
pub struct AppError {
    pub severity: ErrorSeverity,
    pub context: String,
    pub message: String,
}

impl AppError {
    pub fn recoverable(context: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: ErrorSeverity::Recoverable,
            context: context.into(),
            message: message.into(),
        }
    }

    pub fn action_needed(context: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: ErrorSeverity::ActionNeeded,
            context: context.into(),
            message: message.into(),
        }
    }

    pub fn fatal(context: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: ErrorSeverity::Fatal,
            context: context.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.context, self.message)
    }
}

impl std::error::Error for AppError {}
