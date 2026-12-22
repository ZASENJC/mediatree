/// Why a plugin could not be loaded, or a call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginError {
    Manifest(String),
    Load(String),
    /// The call ran past its memory or time budget.
    ResourceExhausted(String),
    /// The guest returned a `scrape-error`.
    Scrape {
        code: &'static str,
        message: String,
    },
    Trapped(String),
}

impl PluginError {
    /// The stable `code` of the wire format.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Manifest(_) => "manifest",
            Self::Load(_) => "load",
            Self::ResourceExhausted(_) => "resource-exhausted",
            Self::Scrape { code, .. } => code,
            Self::Trapped(_) => "trapped",
        }
    }

    /// The text without the category, as the wire format carries it.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Manifest(message)
            | Self::Load(message)
            | Self::ResourceExhausted(message)
            | Self::Scrape { message, .. }
            | Self::Trapped(message) => message,
        }
    }
}

impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}（{}）", self.message(), self.code())
    }
}

impl std::error::Error for PluginError {}
