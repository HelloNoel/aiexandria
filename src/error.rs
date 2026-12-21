use thiserror::Error;

#[derive(Debug, Error)]
pub enum AIexError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("yaml parse error in {path}: {source}")]
    Yaml {
        path: String,
        #[source]
        source: serde_yaml::Error,
    },

    #[error("git error: {0}")]
    Git(String),

    #[error("invalid url {url}: {message}")]
    InvalidUrl { url: String, message: String },

    #[error("index entry '{id}' not found")]
    EntryNotFound { id: String },

    #[error("index '{name}' not registered")]
    IndexNotFound { name: String },

    #[error("auth token unavailable for {host}: {reason}")]
    MissingToken { host: String, reason: String },

    #[error(
        "token_env {env} for {host} is not authorized: only registry entries and the auth file \
         may pair an environment variable with a host. Add a registry entry for {host} with \
         repo.token_env: {env}, or map {host} to {env} in auth.yaml"
    )]
    TokenEnvNotAuthorized { host: String, env: String },

    #[error(
        "refusing to send credentials to {url} over unencrypted http; use https, or list this \
         exact URL under allow_http_credentials in auth.yaml"
    )]
    InsecureCredentials { url: String },

    #[error(
        "local repository {url} is not authorized: only file:// roots in your registry and \
         allow_local_repos in auth.yaml may be read. Register it as an index or add this \
         exact URL to allow_local_repos"
    )]
    LocalRepoNotAuthorized { url: String },

    #[error("command '{cmd}' not allowed by regex {pattern}")]
    CommandDenied { cmd: String, pattern: String },

    #[error("invalid regex {pattern}: {source}")]
    BadRegex {
        pattern: String,
        #[source]
        source: regex::Error,
    },

    #[error("merge cycle detected at {repo}#{path}")]
    MergeCycle { repo: String, path: String },

    #[error("duplicate entry id '{id}' in index {location}")]
    DuplicateId { id: String, location: String },

    #[error("repository is still being fetched (cold start); retry in a few seconds: {url}")]
    Warming { url: String },

    #[error(
        "search refresh wait limit reached; repository work may still be pending; retry shortly"
    )]
    RefreshPending,

    #[error("repository refresh failed: {0}")]
    RefreshFailed(String),

    #[error("index traversal limit reached: {0}")]
    TraversalLimit(&'static str),

    #[error("{message}")]
    Embedding {
        code: String,
        message: String,
        retryable: bool,
    },

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, AIexError>;

impl From<anyhow::Error> for AIexError {
    fn from(e: anyhow::Error) -> Self {
        AIexError::Other(e.to_string())
    }
}
