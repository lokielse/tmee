use tmee_l10n::tr;

/// Why there is no answer. Each message is a sentence for the user that says what to fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiError {
    Cancelled,
    /// Something is missing in Settings or on this Mac.
    NotConfigured(String),
    Auth(String),
    /// No quota or credit left, or too many requests.
    Quota(String),
    UnknownModel(String),
    Network(String),
    /// The transcript does not fit the model.
    TooLong(String),
    /// The answer stopped at the output limit.
    Cut(String),
    Refused(String),
    Failed(String),
}

impl std::fmt::Display for AiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AiError::Cancelled => f.write_str(tr("Stopped.")),
            AiError::NotConfigured(m)
            | AiError::Auth(m)
            | AiError::Quota(m)
            | AiError::UnknownModel(m)
            | AiError::Network(m)
            | AiError::TooLong(m)
            | AiError::Cut(m)
            | AiError::Refused(m)
            | AiError::Failed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for AiError {}
