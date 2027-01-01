use std::fmt;
use std::path::Path;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum Error {
    /// An expected failure: a message and, when there is one, what to do about it.
    User { message: String, hint: Option<String> },
    /// The user pressed Ctrl-C at a prompt.
    Cancelled,
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self::User { message: message.into(), hint: None }
    }

    pub fn hint(message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self::User { message: message.into(), hint: Some(hint.into()) }
    }

    /// An I/O failure, naming the file it happened on.
    pub fn io(action: &str, path: &Path, error: &std::io::Error) -> Self {
        Self::new(format!("Couldn't {action} {}: {error}", path.display()))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::User { message, .. } => f.write_str(message),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}
