//! YAML index schema.
//!
//! An index is a hierarchical, recursive description of documentation reachable
//! from a git repository. Entries are either:
//!  - `doc`: a leaf pointing at a text file in some repo
//!  - `index`: another index file (same repo or a different one) — resolved on demand
//!  - `command`: a custom retrieval command (e.g. RAG / search) executed under command policy
//!  - `merge`: pulls another index in and exposes its entries inline so multiple
//!    contributors can compose without each maintaining a full copy
//!
//! The schema is intentionally permissive: every entry has an optional `id` (used for
//! stable addressing by the LLM) and `description` (used to help the LLM choose).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};

pub const SUPPORTED_VERSION: u32 = 1;
pub const SUPPORTED_DRAFT_REVISION: &str = "2026-12-21";

/// A reference to a git repository at a particular ref. Index files use this both
/// when they live in another repo and when their entries point at content in another repo.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GitRef {
    /// HTTPS or SSH URL of the repository.
    pub url: String,

    /// Branch name. Mutually exclusive with `tag` and `commit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,

    /// SHA-1/SHA-256 commit ID or unambiguous prefix; checked against the repository format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,

    /// Optional override of the auth token. If unset, AIexandria falls back to
    /// the central auth config keyed by host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,

    /// Whether to initialize submodules recursively; defaults to false.
    /// Always serialize the value so persisted references retain their meaning
    /// across draft revisions with different defaults.
    #[serde(default)]
    pub submodules: bool,
}

impl GitRef {
    pub fn reference(&self) -> Option<&str> {
        self.commit
            .as_deref()
            .or(self.tag.as_deref())
            .or(self.branch.as_deref())
    }

    pub fn validate(&self) -> crate::error::Result<()> {
        require_nonempty(&self.url, "repository URL")?;
        if url::Url::parse(&self.url).is_ok_and(|url| url.password().is_some()) {
            return Err(crate::error::AIexError::Other(
                "repository URLs must not embed a password; use token_env or the auth.yaml host mapping".into(),
            ));
        }
        for (name, value) in [
            ("branch", &self.branch),
            ("tag", &self.tag),
            ("token_env", &self.token_env),
        ] {
            if let Some(value) = value {
                require_nonempty(value, name)?;
            }
        }
        let ref_count = [
            self.branch.is_some(),
            self.tag.is_some(),
            self.commit.is_some(),
        ]
        .into_iter()
        .filter(|set| *set)
        .count();
        if ref_count > 1 {
            return Err(crate::error::AIexError::Other(format!(
                "git reference for '{}' must set at most one of branch, tag, or commit",
                self.url
            )));
        }
        if let Some(commit) = &self.commit {
            if !(7..=64).contains(&commit.len())
                || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(crate::error::AIexError::Other(format!(
                    "git commit for '{}' must be a 7-64 character hexadecimal commit ID",
                    self.url
                )));
            }
        }
        Ok(())
    }
}

/// Restricts what shell commands `EntryKind::Command` may run. Inherited down
/// the index hierarchy: a parent's allow regex is intersected with each child's.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
pub struct CommandPolicy {
    /// A regex that the *full command line* (after argv flattening) must match.
    /// Defaults to denying everything when not set anywhere in the chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<String>,

    /// Per-command timeout in seconds. Defaults to 30s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryKind {
    /// Leaf: a file that should be returned to the LLM verbatim.
    Doc {
        /// Path inside the repo. If `repo` is unset, resolved against the current index's repo.
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<GitRef>,
    },

    /// Reference to another index. Resolved on demand when the LLM descends.
    Index {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<GitRef>,
    },

    /// Inline merge: the referenced index's entries appear as siblings of this entry,
    /// flattened into the parent. Lets multiple users share a partial index without
    /// each maintaining a complete one.
    Merge {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<GitRef>,
        /// Optional prefix prepended to each merged entry's id, to disambiguate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix: Option<String>,
    },

    /// Custom retrieval command. The LLM passes a `query` string; the command's stdout
    /// is returned. Useful for RAG, ripgrep, semantic search etc. Subject to `command_policy`.
    Command {
        /// argv-style command. The literal token `{query}` is replaced with the LLM's input.
        argv: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<GitRef>,
        /// Exit codes treated as success. Defaults to `[0]`. Set to `[0, 1]` for
        /// grep-family tools (ripgrep, grep, ag) where exit 1 means "no matches".
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        success_exit_codes: Vec<i32>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Entry {
    /// Stable identifier used by the LLM to address this entry. Auto-generated from
    /// `name`/path if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,

    /// Human-readable name shown in listings.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,

    /// Free-text description shown to the LLM so it can pick.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    #[serde(flatten)]
    pub kind: EntryKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Index {
    /// Schema version for forward compat.
    pub version: u32,

    pub name: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Command execution policy applied to every `command` descendant of this index.
    /// Children may further restrict but cannot widen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_policy: Option<CommandPolicy>,

    pub entries: Vec<Entry>,
}

impl Index {
    pub fn parse(yaml: &str, source: &str) -> crate::error::Result<Self> {
        let raw: Value =
            serde_yaml::from_str(yaml).map_err(|source_err| crate::error::AIexError::Yaml {
                path: source.to_string(),
                source: source_err,
            })?;
        reject_null_values(&raw)?;
        validate_index_shape(&raw, source)?;
        let index: Self =
            serde_yaml::from_value(raw).map_err(|source_err| crate::error::AIexError::Yaml {
                path: source.to_string(),
                source: source_err,
            })?;
        if index.version != SUPPORTED_VERSION {
            return Err(crate::error::AIexError::Other(format!(
                "unsupported pinakes version {} in {source}; supported version is {SUPPORTED_VERSION}",
                index.version
            )));
        }
        require_nonempty(&index.name, "index name")?;
        if let Some(policy) = &index.command_policy {
            if let Some(allow) = &policy.allow {
                require_nonempty(allow, "command allow pattern")?;
            }
            if policy.timeout_secs == Some(0) {
                return Err(crate::error::AIexError::Other(
                    "command timeout must be positive".into(),
                ));
            }
        }
        for entry in &index.entries {
            if !matches!(entry.kind, EntryKind::Merge { .. }) && entry.name.is_empty() {
                return Err(crate::error::AIexError::Other(format!(
                    "entry name must not be empty in {source}"
                )));
            }
            if let Some(repo) = entry_repo(&entry.kind) {
                repo.validate()?;
            }
            if let Some(id) = &entry.id {
                require_nonempty(id, "entry id")?;
            }
            if !matches!(entry.kind, EntryKind::Merge { .. })
                && entry.id.is_none()
                && !entry.name.chars().any(char::is_alphanumeric)
            {
                return Err(crate::error::AIexError::Other(
                    "entry name produces an empty id; provide an explicit id".into(),
                ));
            }
            match &entry.kind {
                EntryKind::Doc { path, .. }
                | EntryKind::Index { path, .. }
                | EntryKind::Merge { path, .. } => require_nonempty(path, "entry path")?,
                EntryKind::Command {
                    argv,
                    success_exit_codes,
                    ..
                } => {
                    let executable = argv.first().ok_or_else(|| {
                        crate::error::AIexError::Other("command argv must not be empty".into())
                    })?;
                    require_nonempty(executable, "command executable")?;
                    if success_exit_codes
                        .iter()
                        .any(|code| !(0..=255).contains(code))
                    {
                        return Err(crate::error::AIexError::Other(
                            "success exit codes must be between 0 and 255".into(),
                        ));
                    }
                }
            }
        }
        Ok(index)
    }
}

pub(crate) fn require_nonempty(value: &str, field: &str) -> crate::error::Result<()> {
    if value.is_empty() {
        return Err(crate::error::AIexError::Other(format!(
            "{field} must not be empty"
        )));
    }
    Ok(())
}

pub(crate) fn reject_null_values(value: &Value) -> crate::error::Result<()> {
    match value {
        Value::Null => Err(crate::error::AIexError::Other(
            "null is not a valid pinakes field value; omit optional fields instead".into(),
        )),
        Value::Mapping(map) => {
            for value in map.values() {
                reject_null_values(value)?;
            }
            Ok(())
        }
        Value::Sequence(items) => {
            for value in items {
                reject_null_values(value)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn entry_repo(kind: &EntryKind) -> Option<&GitRef> {
    match kind {
        EntryKind::Doc { repo, .. }
        | EntryKind::Index { repo, .. }
        | EntryKind::Merge { repo, .. }
        | EntryKind::Command { repo, .. } => repo.as_ref(),
    }
}

fn validate_index_shape(value: &Value, source: &str) -> crate::error::Result<()> {
    let map = value.as_mapping().ok_or_else(|| {
        crate::error::AIexError::Other(format!("index in {source} must be a mapping"))
    })?;
    reject_unknown_keys(
        map,
        &[
            "version",
            "name",
            "description",
            "command_policy",
            "entries",
        ],
        &format!("index in {source}"),
    )?;
    let entries = map
        .get(Value::String("entries".into()))
        .and_then(Value::as_sequence)
        .ok_or_else(|| {
            crate::error::AIexError::Other(format!(
                "index in {source} must contain an entries list"
            ))
        })?;
    for (position, entry) in entries.iter().enumerate() {
        validate_entry_shape(entry, source, position + 1)?;
    }
    Ok(())
}

fn validate_entry_shape(value: &Value, source: &str, position: usize) -> crate::error::Result<()> {
    let map = value.as_mapping().ok_or_else(|| {
        crate::error::AIexError::Other(format!("entry {position} in {source} must be a mapping"))
    })?;
    let kind = map
        .get(Value::String("kind".into()))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            crate::error::AIexError::Other(format!(
                "entry {position} in {source} must contain a string kind"
            ))
        })?;
    let allowed: &[&str] = match kind {
        "doc" | "index" => &["id", "name", "description", "kind", "path", "repo"],
        "merge" => &["kind", "path", "prefix", "repo"],
        "command" => &[
            "id",
            "name",
            "description",
            "kind",
            "argv",
            "repo",
            "success_exit_codes",
        ],
        _ => {
            return Err(crate::error::AIexError::Other(format!(
                "unknown entry kind '{kind}' at entry {position} in {source}"
            )))
        }
    };
    reject_unknown_keys(map, allowed, &format!("entry {position} in {source}"))
}

fn reject_unknown_keys(map: &Mapping, allowed: &[&str], context: &str) -> crate::error::Result<()> {
    for key in map.keys() {
        let key = key.as_str().ok_or_else(|| {
            crate::error::AIexError::Other(format!("{context} contains a non-string field"))
        })?;
        if !allowed.contains(&key) {
            return Err(crate::error::AIexError::Other(format!(
                "unknown field '{key}' in {context}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_index() {
        let y = r#"
version: 1
name: example
entries:
  - name: README
    kind: doc
    path: README.md
"#;
        let idx = Index::parse(y, "test").unwrap();
        assert_eq!(idx.name, "example");
        assert_eq!(idx.entries.len(), 1);
    }

    #[test]
    fn parses_all_entry_kinds() {
        let y = r#"
version: 1
name: full
command_policy:
  allow: "^rg .*"
entries:
  - name: api
    kind: doc
    path: docs/api.md
  - name: subindex
    kind: index
    path: subdir/index.yaml
  - kind: merge
    path: shared.yaml
    repo:
      url: https://github.com/team/shared-docs.git
      branch: main
    prefix: shared/
  - name: search
    kind: command
    argv: ["rg", "--", "{query}", "docs/"]
"#;
        let idx = Index::parse(y, "test").unwrap();
        assert_eq!(idx.entries.len(), 4);
    }

    #[test]
    fn rejects_unknown_versions_fields_and_missing_entries() {
        let unsupported = "version: 99\nname: example\nentries: []\n";
        assert!(Index::parse(unsupported, "test")
            .unwrap_err()
            .to_string()
            .contains("unsupported pinakes version 99"));

        let unknown_top = "version: 1\nname: example\nentry: []\nentries: []\n";
        assert!(Index::parse(unknown_top, "test")
            .unwrap_err()
            .to_string()
            .contains("unknown field 'entry'"));

        let unknown_entry = r#"
version: 1
name: example
entries:
  - name: README
    kind: doc
    path: README.md
    typo: true
"#;
        assert!(Index::parse(unknown_entry, "test")
            .unwrap_err()
            .to_string()
            .contains("unknown field 'typo'"));

        assert!(Index::parse("version: 1\nname: example\n", "test")
            .unwrap_err()
            .to_string()
            .contains("entries list"));
    }

    #[test]
    fn rejects_duplicate_mapping_keys() {
        let top = "version: 1\nname: a\nname: b\nentries: []\n";
        assert!(Index::parse(top, "test").is_err());
        let entry = "version: 1\nname: a\nentries:\n  - name: x\n    kind: doc\n    path: a.md\n    path: b.md\n";
        assert!(Index::parse(entry, "test").is_err());
    }

    #[test]
    fn rejects_embedded_passwords_but_not_usernames() {
        let repo = |url: &str| GitRef {
            url: url.into(),
            ..Default::default()
        };
        assert!(repo("https://user:secret@example.invalid/d.git")
            .validate()
            .unwrap_err()
            .to_string()
            .contains("must not embed a password"));
        for ok in [
            "https://example.invalid/d.git",
            "ssh://git@example.invalid/d.git",
            "git@example.invalid:d.git",
        ] {
            assert!(repo(ok).validate().is_ok(), "{ok}");
        }
    }

    #[test]
    fn validates_git_refs_and_accepts_nameless_merges() {
        let multiple_refs = r#"
version: 1
name: example
entries:
  - name: README
    kind: doc
    path: README.md
    repo:
      url: https://example.com/docs.git
      branch: main
      tag: v1
"#;
        assert!(Index::parse(multiple_refs, "test")
            .unwrap_err()
            .to_string()
            .contains("at most one"));

        let invalid_commit = r#"
version: 1
name: example
entries:
  - name: README
    kind: doc
    path: README.md
    repo:
      url: https://example.com/docs.git
      commit: not-a-sha
"#;
        assert!(Index::parse(invalid_commit, "test")
            .unwrap_err()
            .to_string()
            .contains("hexadecimal commit ID"));

        let merge = r#"
version: 1
name: example
entries:
  - kind: merge
    path: shared.yaml
"#;
        assert!(Index::parse(merge, "test").is_ok());
    }
}
