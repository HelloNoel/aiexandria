//! Resolves a hierarchical index: walking from a root index into sub-indexes,
//! merge entries, and on-demand into the docs/commands they reference.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cache::{RefreshPolicy, RepoCache};
use crate::command::{run_command, CommandPolicyChain};
use crate::error::{AIexError, Result};
use crate::index::{Entry, EntryKind, GitRef, Index};

/// A view of one index level after merges have been flattened. Used by `list_docs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryView {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub kind: String,
    /// For `index`/`merge` entries, the path that descendants can list with.
    pub child_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedEntry {
    pub view: EntryView,
    /// Underlying entry plus the index it lives in (for path/command resolution).
    pub entry: Entry,
    pub origin: GitRef,
    pub policy: CommandPolicyChain,
    pub refresh: RefreshPolicy,
    ancestry: HashSet<PathBuf>,
}

pub(crate) struct TraversalBudget {
    max_depth: usize,
    remaining: Cell<usize>,
    stale: Cell<bool>,
}

impl TraversalBudget {
    pub fn new(max_depth: usize, max_nodes: usize) -> Self {
        Self {
            max_depth,
            remaining: Cell::new(max_nodes),
            stale: Cell::new(false),
        }
    }
    pub(crate) fn visit(&self, depth: usize) -> Result<()> {
        if depth >= self.max_depth {
            return Err(AIexError::TraversalLimit("depth"));
        }
        let remaining = self.remaining.get();
        if remaining == 0 {
            return Err(AIexError::TraversalLimit("index loads"));
        }
        self.remaining.set(remaining - 1);
        Ok(())
    }

    pub(crate) fn is_stale(&self) -> bool {
        self.stale.get()
    }
}

/// Bounds for callers that supply no budget: a hostile index must not be able to
/// make a single load recurse or fan out without limit.
const DEFAULT_MAX_DEPTH: usize = 64;
const DEFAULT_MAX_LOADS: usize = 512;

pub struct Resolver<'a> {
    pub cache: &'a RepoCache,
    budget: Option<&'a TraversalBudget>,
    default_budget: TraversalBudget,
}

impl<'a> Resolver<'a> {
    pub(crate) fn with_budget(cache: &'a RepoCache, budget: &'a TraversalBudget) -> Self {
        Self {
            cache,
            budget: Some(budget),
            default_budget: TraversalBudget::new(DEFAULT_MAX_DEPTH, DEFAULT_MAX_LOADS),
        }
    }

    pub fn new(cache: &'a RepoCache) -> Self {
        Self {
            cache,
            budget: None,
            default_budget: TraversalBudget::new(DEFAULT_MAX_DEPTH, DEFAULT_MAX_LOADS),
        }
    }

    pub(crate) fn ensure(
        &self,
        origin: &GitRef,
        refresh: RefreshPolicy,
    ) -> Result<(PathBuf, bool)> {
        self.cache.ensure_with_status(origin, refresh)
    }

    /// Load an index file from a repo + path, with merge entries flattened in-place.
    /// `parent_policy` is the policy chain inherited from above (intersected with this index's).
    /// The cache's default refresh policy applies.
    pub fn load_index(
        &self,
        origin: &GitRef,
        rel_path: &str,
        parent_policy: &CommandPolicyChain,
    ) -> Result<LoadedIndex> {
        let mut visited = HashSet::new();
        self.load_index_inner(
            origin,
            rel_path,
            parent_policy,
            self.cache.default_refresh(),
            &mut visited,
            None,
        )
    }

    /// Like [`load_index`] but applies an explicit refresh policy to the root repo.
    /// The override follows the entire index tree and its referenced repositories.
    pub fn load_index_with_refresh(
        &self,
        origin: &GitRef,
        rel_path: &str,
        parent_policy: &CommandPolicyChain,
        refresh: RefreshPolicy,
    ) -> Result<LoadedIndex> {
        let mut visited = HashSet::new();
        self.load_index_inner(origin, rel_path, parent_policy, refresh, &mut visited, None)
    }

    fn load_index_inner(
        &self,
        origin: &GitRef,
        rel_path: &str,
        parent_policy: &CommandPolicyChain,
        refresh: RefreshPolicy,
        visited: &mut HashSet<PathBuf>,
        merge_prefix: Option<&str>,
    ) -> Result<LoadedIndex> {
        let budget = self.budget.unwrap_or(&self.default_budget);
        budget.visit(visited.len())?;
        let (repo_dir, stale) = self.cache.ensure_path(origin, refresh, rel_path)?;
        budget.stale.set(budget.stale.get() || stale);
        let canonical = repo_dir.join(rel_path).canonicalize()?;
        let key = self.cache.path_for(origin).join(
            canonical
                .strip_prefix(repo_dir.canonicalize()?)
                .map_err(|_| AIexError::Other("index path escapes repository".into()))?,
        );
        if !visited.insert(key.clone()) {
            return Err(AIexError::MergeCycle {
                repo: origin.url.clone(),
                path: rel_path.to_string(),
            });
        }

        let body = self.cache.read_file(&repo_dir, rel_path)?;
        let index = Index::parse(&body, &format!("{}:{rel_path}", origin.url))?;

        let policy = parent_policy.extend(index.command_policy.as_ref())?;

        let mut resolved: Vec<ResolvedEntry> = Vec::new();
        for entry in &index.entries {
            match &entry.kind {
                EntryKind::Merge { path, repo, prefix } => {
                    let merge_origin = repo.clone().unwrap_or_else(|| origin.clone());
                    let combined_prefix = match (merge_prefix, prefix.as_deref()) {
                        (Some(a), Some(b)) => Some(format!("{a}{b}")),
                        (Some(a), None) => Some(a.to_string()),
                        (None, Some(b)) => Some(b.to_string()),
                        (None, None) => None,
                    };
                    let mut sub = self.load_index_inner(
                        &merge_origin,
                        path,
                        &policy,
                        refresh,
                        visited,
                        combined_prefix.as_deref(),
                    )?;
                    resolved.append(&mut sub.entries);
                }
                _ => {
                    let view = build_view(entry, merge_prefix);
                    let entry_origin = entry_repo(&entry.kind).unwrap_or_else(|| origin.clone());
                    resolved.push(ResolvedEntry {
                        view,
                        entry: entry.clone(),
                        origin: entry_origin,
                        policy: policy.clone(),
                        refresh,
                        ancestry: visited.clone(),
                    });
                }
            }
        }

        let mut ids = HashSet::new();
        for entry in &resolved {
            if !ids.insert(entry.view.id.clone()) {
                return Err(AIexError::DuplicateId {
                    id: entry.view.id.clone(),
                    location: format!("{}:{rel_path}", origin.url),
                });
            }
        }
        visited.remove(&key);

        Ok(LoadedIndex {
            name: index.name,
            description: index.description,
            origin: origin.clone(),
            rel_path: rel_path.to_string(),
            repo_dir,
            entries: resolved,
            policy,
        })
    }

    /// Read a `doc` entry's content.
    pub fn read_doc(&self, entry: &ResolvedEntry) -> Result<String> {
        match &entry.entry.kind {
            EntryKind::Doc { path, .. } => {
                let (dir, _) = self.cache.ensure_path(&entry.origin, entry.refresh, path)?;
                self.cache.read_file(&dir, path)
            }
            _ => Err(AIexError::Other("not a doc entry".into())),
        }
    }

    /// Run a `command` entry against a query.
    pub fn run(&self, entry: &ResolvedEntry, query: &str) -> Result<String> {
        match &entry.entry.kind {
            EntryKind::Command {
                argv,
                success_exit_codes,
                ..
            } => {
                let (dir, _) = self.ensure(&entry.origin, entry.refresh)?;
                run_command(&entry.policy, argv, query, &dir, success_exit_codes)
            }
            _ => Err(AIexError::Other("not a command entry".into())),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoadedIndex {
    pub name: String,
    pub description: Option<String>,
    pub origin: GitRef,
    pub rel_path: String,
    pub repo_dir: PathBuf,
    pub entries: Vec<ResolvedEntry>,
    pub policy: CommandPolicyChain,
}

impl LoadedIndex {
    pub fn views(&self) -> Vec<EntryView> {
        self.entries.iter().map(|e| e.view.clone()).collect()
    }

    pub fn find(&self, id: &str) -> Option<&ResolvedEntry> {
        self.entries.iter().find(|e| e.view.id == id)
    }
}

fn entry_repo(kind: &EntryKind) -> Option<GitRef> {
    match kind {
        EntryKind::Doc { repo, .. } => repo.clone(),
        EntryKind::Index { repo, .. } => repo.clone(),
        EntryKind::Merge { repo, .. } => repo.clone(),
        EntryKind::Command { repo, .. } => repo.clone(),
    }
}

fn build_view(entry: &Entry, merge_prefix: Option<&str>) -> EntryView {
    let raw_id = entry.id.clone().unwrap_or_else(|| slugify(&entry.name));
    let id = match merge_prefix {
        Some(p) => format!("{p}{raw_id}"),
        None => raw_id,
    };
    let (kind_str, child_path) = match &entry.kind {
        EntryKind::Doc { .. } => ("doc", None),
        EntryKind::Index { path, .. } => ("index", Some(path.clone())),
        EntryKind::Merge { path, .. } => ("merge", Some(path.clone())),
        EntryKind::Command { .. } => ("command", None),
    };
    EntryView {
        id,
        name: entry.name.clone(),
        description: entry.description.clone(),
        kind: kind_str.to_string(),
        child_path,
    }
}

fn slugify(s: &str) -> String {
    let mut slug = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() {
            slug.extend(c.to_lowercase());
        } else {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_string()
}

/// Helper used by the MCP tool: walk into a child index by `child_path` from a
/// previously-loaded LoadedIndex.
pub fn descend<'a>(
    resolver: &'a Resolver<'a>,
    parent: &LoadedIndex,
    id: &str,
) -> Result<LoadedIndex> {
    let entry = parent
        .find(id)
        .ok_or_else(|| AIexError::EntryNotFound { id: id.to_string() })?;
    let path = match &entry.entry.kind {
        EntryKind::Index { path, .. } => path.clone(),
        _ => return Err(AIexError::Other(format!("entry '{id}' is not an index"))),
    };
    resolver.load_index_inner(
        &entry.origin,
        &path,
        &entry.policy,
        entry.refresh,
        &mut entry.ancestry.clone(),
        None,
    )
}

// keep import even if unused depending on call sites
#[allow(dead_code)]
fn _path_marker(_: &Path) {}

#[cfg(test)]
mod tests {
    use super::slugify;

    #[test]
    fn slugify_lowercases_unicode_alphanumerics() {
        assert_eq!(slugify("ÉTÉ Über ΑΒ"), "été-über-αβ");
        // Per code point and context-free: a final sigma stays σ, and a
        // lowercase expansion keeps every code point it produces.
        assert_eq!(slugify("ΑΣ"), "ασ");
        assert_eq!(slugify("İ"), "i\u{307}");
    }
}

#[cfg(test)]
mod slug_fixture {
    const FIXTURE: &str = include_str!("testdata/pinakes-slugify.json");

    /// Expected results shared with the Pinakes specification, vendored so a
    /// standalone checkout still verifies them.
    #[test]
    fn slugify_matches_the_pinakes_fixture() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(FIXTURE).unwrap();
        assert!(cases.len() >= 10);
        for case in cases {
            assert_eq!(
                super::slugify(case["input"].as_str().unwrap()),
                case["id"].as_str().unwrap(),
                "{}",
                case["name"]
            );
        }
    }

    /// With the sibling specification checkout present, the copy must not drift.
    #[test]
    fn the_vendored_fixture_matches_the_pinakes_checkout() {
        let sibling =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../pinakes/tests/slugify.json");
        if let Ok(current) = std::fs::read_to_string(sibling) {
            assert_eq!(current, FIXTURE, "update src/testdata/pinakes-slugify.json");
        }
    }
}
