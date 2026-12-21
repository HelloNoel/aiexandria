//! Auth resolution: env-var-in-index OR central config keyed by host.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{AIexError, Result};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthConfig {
    /// host -> token mapping. host is the URL host (e.g. "github.com",
    /// "gitlab.example.com"). For SSH URLs, host is parsed out of `git@host:org/repo`.
    #[serde(default)]
    pub hosts: HashMap<String, HostAuth>,

    /// Exact repository URLs that may receive credentials over unencrypted
    /// `http://`. Credentials are otherwise refused for non-loopback `http://`
    /// URLs. Consumer-side only: an index cannot set this.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_http_credentials: Vec<String>,

    /// Exact `file://` repository URLs an index may reference besides the local
    /// roots registered in the registry. Consumer-side only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_local_repos: Vec<String>,

    /// Local repositories authorized by registry roots; set with `grant_registry`.
    #[serde(skip)]
    granted_local: BTreeSet<String>,

    /// Enforce local-repository authorization. Enabled by `grant_registry`, so
    /// callers that build a cache without a registry keep unrestricted access.
    #[serde(skip)]
    local_enforced: bool,

    /// (host, env var) pairs the user authorized through registry entries.
    /// A `token_env` written in an index is only a request: it is honored only
    /// for a pair listed here or mapped in `hosts`. Not part of auth.yaml.
    #[serde(skip)]
    granted: BTreeSet<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostAuth {
    /// Either an inline token (discouraged) or an env var name to read it from.
    #[serde(flatten)]
    pub source: TokenSource,

    /// Username to send with HTTPS basic auth. GitHub and GitLab accept any
    /// non-empty username when the password is a PAT; defaults to "git".
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TokenSource {
    Env { token_env: String },
    Inline { token: String },
}

/// Comparison form of a `file://` URL: Windows paths may be written with either
/// slash, and a trailing slash does not change the repository. Candidate URLs
/// derived from submodules never contain a backslash (see `local_submodule_url`).
fn local_key(url: &str) -> String {
    url.replace('\\', "/").trim_end_matches('/').to_string()
}

impl AuthConfig {
    pub fn default_path() -> Option<PathBuf> {
        crate::config_dir().map(|d| d.join("auth.yaml"))
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let body = std::fs::read_to_string(path)?;
        serde_yaml::from_str(&body).map_err(|e| AIexError::Yaml {
            path: path.display().to_string(),
            source: e,
        })
    }

    /// Look up a token for a repo URL. Order:
    ///   1. explicit `token_env` on the GitRef (if provided)
    ///   2. central config entry matching the URL's host
    pub fn resolve(&self, url: &str, override_env: Option<&str>) -> Result<Option<ResolvedToken>> {
        if let Some(env) = override_env.filter(|_| !url.starts_with("file://")) {
            let host = host_of(url)?;
            let mapped = self.hosts.get(&host).is_some_and(
                |entry| matches!(&entry.source, TokenSource::Env { token_env } if token_env == env),
            );
            if !mapped && !self.granted.contains(&(host.clone(), env.to_string())) {
                return Err(AIexError::TokenEnvNotAuthorized {
                    host,
                    env: env.to_string(),
                });
            }
        }
        self.resolve_authorized(url, override_env, self.refuses_cleartext(url))
    }

    /// Authorize every (host, variable) pair named by a registry entry. Call
    /// this once with the user's registry before building a cache.
    pub fn grant_registry(&mut self, registry: &crate::registry::RegistryConfig) {
        self.local_enforced = true;
        for entry in registry.indexes.values() {
            if entry.repo.url.starts_with("file://") {
                self.granted_local.insert(local_key(&entry.repo.url));
            }
            if let (Some(env), Ok(host)) = (&entry.repo.token_env, host_of(&entry.repo.url)) {
                self.granted.insert((host, env.clone()));
            }
        }
    }

    /// Refuse a local repository the user has not authorized. A remote index
    /// must not be able to point the server at repositories on this machine.
    /// Registered `file://` roots and `allow_local_repos` are authorized.
    pub fn authorize_repository(&self, url: &str) -> Result<()> {
        if !self.local_enforced || !url.starts_with("file://") {
            return Ok(());
        }
        let key = local_key(url);
        if self.granted_local.contains(&key)
            || self
                .allow_local_repos
                .iter()
                .any(|allowed| local_key(allowed) == key)
        {
            return Ok(());
        }
        Err(AIexError::LocalRepoNotAuthorized {
            url: url.to_string(),
        })
    }

    /// Resolve without checking `override_env` authorization. Only for callers
    /// whose origin was already authorized by `resolve` (the Git credential helper).
    /// `cleartext_refused` comes from `refuses_cleartext` or `cleartext_refused`;
    /// a token is never returned when it is set.
    pub(crate) fn resolve_authorized(
        &self,
        url: &str,
        override_env: Option<&str>,
        cleartext_refused: bool,
    ) -> Result<Option<ResolvedToken>> {
        let token = self.resolve_token(url, override_env)?;
        if token.is_some() && cleartext_refused {
            return Err(AIexError::InsecureCredentials {
                url: url.to_string(),
            });
        }
        Ok(token)
    }

    /// `refuses_cleartext` for a repository URL as written in a registry or index.
    fn refuses_cleartext(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url) else {
            return false;
        };
        let host = match (parsed.host_str(), parsed.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_string(),
            _ => return false,
        };
        // Decode once, exactly as Git does for the paths it reports.
        let path = percent_encoding::percent_decode_str(parsed.path()).decode_utf8_lossy();
        self.cleartext_refused(parsed.scheme(), &host, &path)
    }

    /// Credentials never cross the network unencrypted unless the user listed
    /// this repository under `allow_http_credentials`. Loopback traffic stays on
    /// the machine. Takes the parts Git reports in a credential request (host
    /// with any port, percent-decoded path) so allowed URLs compare structurally.
    pub(crate) fn cleartext_refused(&self, protocol: &str, host: &str, path: &str) -> bool {
        if protocol != "http" {
            return false;
        }
        let loopback = match Url::parse(&format!("http://{host}/"))
            .ok()
            .and_then(|u| u.host().map(|h| h.to_owned()))
        {
            Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        !loopback
            && !self
                .allow_http_credentials
                .iter()
                .any(|allowed| crate::git_cli::same_repository(allowed, protocol, host, path))
    }

    fn resolve_token(
        &self,
        url: &str,
        override_env: Option<&str>,
    ) -> Result<Option<ResolvedToken>> {
        // Local repositories never need credentials, even with an inherited override.
        if url.starts_with("file://") {
            return Ok(None);
        }
        if let Some(env) = override_env {
            let token = std::env::var(env).map_err(|_| AIexError::MissingToken {
                host: host_of(url).unwrap_or_else(|_| url.to_string()),
                reason: format!("env var {env} not set or not valid Unicode"),
            })?;
            if token.is_empty() {
                return Err(AIexError::MissingToken {
                    host: host_of(url).unwrap_or_else(|_| url.to_string()),
                    reason: format!("env var {env} is empty"),
                });
            }
            return Ok(Some(ResolvedToken {
                username: "git".into(),
                token,
            }));
        }
        let host = host_of(url)?;
        let Some(entry) = self.hosts.get(&host) else {
            return Ok(None);
        };
        let token = match &entry.source {
            TokenSource::Env { token_env } => match std::env::var(token_env) {
                Ok(t) => t,
                Err(_) => {
                    return Err(AIexError::MissingToken {
                        host,
                        reason: format!("env var {token_env} not set"),
                    })
                }
            },
            TokenSource::Inline { token } => token.clone(),
        };
        if token.is_empty() {
            return Err(AIexError::MissingToken {
                host,
                reason: "configured token is empty".into(),
            });
        }
        Ok(Some(ResolvedToken {
            username: entry.username.clone().unwrap_or_else(|| "git".into()),
            token,
        }))
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedToken {
    pub username: String,
    pub token: String,
}

fn host_of(url: &str) -> Result<String> {
    if let Some(rest) = url.strip_prefix("git@") {
        if let Some((host, _)) = rest.split_once(':') {
            return Ok(host.to_string());
        }
    }
    let parsed = Url::parse(url).map_err(|e| AIexError::InvalidUrl {
        url: url.to_string(),
        message: e.to_string(),
    })?;
    parsed
        .host_str()
        .map(|s| s.to_string())
        .ok_or_else(|| AIexError::InvalidUrl {
            url: url.to_string(),
            message: "no host".into(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_urls_skip_missing_explicit_credentials() {
        assert!(AuthConfig::default()
            .resolve("file:///tmp/docs", Some("AIEX_MISSING_LOCAL_TOKEN_728593"))
            .unwrap()
            .is_none());
    }

    #[test]
    fn index_token_env_needs_a_user_authorized_host_pair() {
        use crate::registry::{RegistryConfig, RegistryEntry};
        const VAR: &str = "AIEX_GRANT_TEST_TOKEN_551";
        std::env::set_var(VAR, "fixture-secret");
        let url = "https://git.example.invalid/team/docs.git";
        let denied = |auth: &AuthConfig, url: &str, env: &str| {
            matches!(
                auth.resolve(url, Some(env)),
                Err(AIexError::TokenEnvNotAuthorized { .. })
            )
        };

        let mut auth = AuthConfig::default();
        assert!(denied(&auth, url, VAR));
        // Local repositories never use credentials, so they are never refused.
        assert!(auth
            .resolve("file:///tmp/docs", Some(VAR))
            .unwrap()
            .is_none());

        let registry = RegistryConfig {
            indexes: [(
                "docs".to_string(),
                RegistryEntry {
                    repo: crate::index::GitRef {
                        url: url.into(),
                        token_env: Some(VAR.into()),
                        ..Default::default()
                    },
                    path: "pinakes.yaml".into(),
                    description: None,
                    refresh: None,
                },
            )]
            .into(),
        };
        auth.grant_registry(&registry);
        assert_eq!(
            auth.resolve(url, Some(VAR)).unwrap().unwrap().token,
            "fixture-secret"
        );
        // The grant binds both halves of the pair.
        assert!(denied(&auth, "https://attacker.invalid/x.git", VAR));
        assert!(denied(&auth, url, "AWS_SECRET_ACCESS_KEY"));
    }

    #[test]
    fn auth_file_host_mapping_authorizes_its_own_variable() {
        const VAR: &str = "AIEX_MAPPED_TEST_TOKEN_551";
        std::env::set_var(VAR, "mapped-secret");
        let auth: AuthConfig = serde_yaml::from_str(&format!(
            "hosts:\n  git.example.invalid:\n    token_env: {VAR}\n"
        ))
        .unwrap();
        let url = "https://git.example.invalid/team/docs.git";
        assert_eq!(
            auth.resolve(url, Some(VAR)).unwrap().unwrap().token,
            "mapped-secret"
        );
        assert!(auth.resolve(url, Some("OTHER_VAR_551")).is_err());
    }

    #[test]
    fn local_repository_urls_compare_across_slash_styles() {
        let mut auth: AuthConfig =
            serde_yaml::from_str(r"allow_local_repos: ['file://C:\repos\child']").unwrap();
        auth.local_enforced = true;
        assert!(auth.authorize_repository("file://C:/repos/child").is_ok());
        assert!(auth.authorize_repository("file://C:/repos/child/").is_ok());
        assert!(auth.authorize_repository("file://C:/repos/other").is_err());
    }

    #[test]
    fn allowed_http_repositories_match_the_paths_git_reports() {
        let auth: AuthConfig = serde_yaml::from_str(
            "allow_http_credentials: ['http://git.example.invalid/team/my%20docs.git']\n",
        )
        .unwrap();
        let host = "git.example.invalid";
        // Git reports the path percent-decoded once.
        assert!(!auth.cleartext_refused("http", host, "team/my docs.git"));
        assert!(!auth.cleartext_refused("http", "GIT.example.invalid:80", "team/my docs.git"));
        assert!(auth.cleartext_refused("http", host, "team/my%20docs.git"));
        assert!(auth.cleartext_refused("http", host, "team/other.git"));
        assert!(auth.cleartext_refused("http", "git.example.invalid:8080", "team/my docs.git"));
        assert!(!auth.refuses_cleartext("http://git.example.invalid/team/my%20docs.git"));
        assert!(auth.refuses_cleartext("http://git.example.invalid/team/my%2520docs.git"));
        assert!(!auth.cleartext_refused("https", host, "anything"));
        assert!(!auth.cleartext_refused("http", "[::1]:8080", "any"));
    }

    #[test]
    fn cleartext_http_refuses_credentials_unless_the_exact_repository_is_listed() {
        const VAR: &str = "AIEX_HTTP_TEST_TOKEN_551";
        std::env::set_var(VAR, "http-secret");
        let yaml = |extra: &str| -> AuthConfig {
            serde_yaml::from_str(&format!(
                "hosts:\n  git.example.invalid:\n    token_env: {VAR}\n{extra}"
            ))
            .unwrap()
        };
        let url = "http://git.example.invalid/team/docs.git";
        let refused = |auth: &AuthConfig, url: &str| {
            matches!(
                auth.resolve(url, None),
                Err(AIexError::InsecureCredentials { .. })
            )
        };

        let auth = yaml("");
        assert!(refused(&auth, url));
        assert!(auth
            .resolve("https://git.example.invalid/x.git", None)
            .unwrap()
            .is_some());
        // A host without credentials can still be read anonymously over http.
        assert!(auth
            .resolve("http://other.invalid/x.git", None)
            .unwrap()
            .is_none());
        // Loopback never leaves the machine.
        let local: AuthConfig =
            serde_yaml::from_str(&format!("hosts:\n  127.0.0.1:\n    token_env: {VAR}\n")).unwrap();
        assert!(local
            .resolve("http://127.0.0.1:9/x.git", None)
            .unwrap()
            .is_some());

        let listed = yaml(&format!("allow_http_credentials: ['{url}']\n"));
        assert_eq!(
            listed.resolve(url, None).unwrap().unwrap().token,
            "http-secret"
        );
        // The allowance is per repository, not per host.
        assert!(refused(
            &listed,
            "http://git.example.invalid/team/other.git"
        ));
    }

    #[test]
    fn local_repositories_need_a_registered_root_or_an_allowlist_entry() {
        use crate::registry::{RegistryConfig, RegistryEntry};
        let entry = |url: &str| RegistryEntry {
            repo: crate::index::GitRef {
                url: url.into(),
                ..Default::default()
            },
            path: "pinakes.yaml".into(),
            description: None,
            refresh: None,
        };
        let mut auth: AuthConfig =
            serde_yaml::from_str("allow_local_repos: ['file:///srv/listed.git']\n").unwrap();
        // Without a registry the caller is trusted, as before.
        assert!(auth.authorize_repository("file:///anywhere").is_ok());

        auth.grant_registry(&RegistryConfig {
            indexes: [
                ("local".to_string(), entry("file:///srv/registered.git/")),
                ("remote".to_string(), entry("https://example.invalid/d.git")),
            ]
            .into(),
        });
        assert!(auth
            .authorize_repository("file:///srv/registered.git")
            .is_ok());
        assert!(auth.authorize_repository("file:///srv/listed.git/").is_ok());
        assert!(auth
            .authorize_repository("https://example.invalid/other.git")
            .is_ok());
        assert!(matches!(
            auth.authorize_repository("file:///Users/me/private.git"),
            Err(AIexError::LocalRepoNotAuthorized { .. })
        ));
    }

    #[test]
    fn parses_ssh_host() {
        assert_eq!(host_of("git@github.com:foo/bar.git").unwrap(), "github.com");
    }

    #[test]
    fn parses_https_host() {
        assert_eq!(
            host_of("https://gitlab.example.com/foo.git").unwrap(),
            "gitlab.example.com"
        );
    }
}
