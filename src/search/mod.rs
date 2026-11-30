//! Optional retrieval over cached documentation, with revision-bound membership.
mod chunk;
pub mod config;
pub(crate) mod corpus;
pub(crate) mod global;
pub mod lifecycle;
pub(crate) mod provider;
pub(crate) mod response;
mod store;
#[cfg(test)]
mod tests;
pub(crate) mod updates;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cache::{lock_file, try_lock, Freshness, RepoCache};
use crate::error::{AIexError, Result};
use crate::registry::RegistryConfig;
use config::SearchConfig;
use corpus::{Corpus, Descriptor};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Auto,
    Keyword,
    Hybrid,
    Semantic,
}

impl Mode {
    pub fn resolve(self, embeddings: bool) -> Self {
        if self == Self::Auto {
            if embeddings {
                Self::Hybrid
            } else {
                Self::Keyword
            }
        } else {
            self
        }
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Fallback {
    #[default]
    None,
    Keyword,
}

struct Inner {
    config: SearchConfig,
    registry: Arc<RegistryConfig>,
    cache: Arc<RepoCache>,
    store: store::Store,
    locks: PathBuf,
}

#[derive(Clone)]
pub struct SearchService {
    inner: Arc<Inner>,
}

pub struct Prepared {
    service: SearchService,
    corpus: Corpus,
}

#[derive(Debug, Default, Serialize)]
pub struct UpdateReport {
    pub unavailable_levels: usize,
    pub inventory_limited: bool,
    pub partial_sources: usize,
    pub indexed_sources: usize,
    pub changed_sources: usize,
    pub embedded_chunks: usize,
    pub pending_sources: usize,
    pub errors: Vec<String>,
}

impl SearchService {
    pub fn new(
        config: SearchConfig,
        registry: Arc<RegistryConfig>,
        cache: Arc<RepoCache>,
    ) -> Result<Self> {
        config.validate()?;
        // Registries may expose different roots under the same names in one cache.
        // Retrieval budgets do not change document membership or embedding identity.
        let mut corpus_config = serde_json::to_value(&config).unwrap();
        for field in [
            "global_max_sources",
            "global_max_chunks",
            "global_timeout_secs",
            "discovery",
        ] {
            corpus_config.as_object_mut().unwrap().remove(field);
        }
        if let Some(embedding) = corpus_config
            .get_mut("embedding")
            .and_then(Value::as_object_mut)
        {
            embedding.remove("startup");
        }
        let identity = chunk::digest(serde_json::to_vec(&(&*registry, corpus_config)).unwrap());
        let locks = cache.root().join("search");
        let store = store::Store::open(&locks.join(identity).join("search.sqlite"))?;
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                registry,
                cache,
                store,
                locks,
            }),
        })
    }

    pub fn descriptor(&self, id: &str) -> Result<Descriptor> {
        // Validate authority against current registered metadata even when the
        // source has no stored corpus yet or its old anchor was removed.
        if let Some(source) = self.sources().into_iter().find(|source| source.id == id) {
            return Ok(source);
        }
        // Keep the current indexed route available if the bounded metadata
        // inventory ran out of time; preparation revalidates its anchor again.
        if let Some(source) = self.inner.store.descriptor(id)? {
            if self.supports(&source.route.index, &source.route.path) {
                return Ok(source);
            }
        }
        Err(AIexError::Other(
            "repository source is unavailable; repeat discovery".into(),
        ))
    }

    pub fn sources(&self) -> Vec<Descriptor> {
        let deadline = Instant::now() + Duration::from_millis(300);
        let cache = self
            .inner
            .cache
            .session(Freshness::CachedOk, deadline)
            .cached_only();
        corpus::registered(&cache, &self.inner.registry, deadline)
            .sources
            .into_iter()
            .filter(|source| {
                source.repo.is_some() && self.supports(&source.route.index, &source.route.path)
            })
            .collect()
    }

    pub(crate) fn ranked_alternative(
        &self,
        route: &crate::catalog::SourceRoute,
    ) -> Option<Descriptor> {
        let command = route.command_id.as_ref()?;
        if !self.supports(&route.index, &route.path) {
            return None;
        }
        let deadline = Instant::now() + Duration::from_millis(100);
        let cache = self
            .inner
            .cache
            .session(Freshness::CachedOk, deadline)
            .cached_only();
        let level = corpus::level(&cache, &self.inner.registry, &route.index, &route.path).ok()?;
        let entry = level.find(command)?;
        Some(Descriptor::repository(
            &route.index,
            &route.path,
            command,
            &entry.origin,
            &level,
        ))
    }

    pub fn has_embeddings(&self) -> bool {
        self.inner.config.embedding.is_some()
    }

    pub fn supports(&self, index: &str, path: &[String]) -> bool {
        self.inner.config.for_source(index, path).enabled
    }

    pub fn coverage(&self, id: &str) -> Option<corpus::Coverage> {
        self.inner.store.coverage(id).ok().flatten()
    }

    /// Informational readiness; search always revalidates current membership.
    pub fn status(&self, id: &str) -> Value {
        let coverage = self.coverage(id);
        let semantic = match &self.inner.config.embedding {
            None => "not_configured",
            Some(_) if coverage.is_none() => "preparing",
            Some(_) if coverage.as_ref().is_some_and(|c| c.indexed_files == 0) => "empty",
            Some(provider) => {
                let model = provider.identity();
                if self
                    .inner
                    .store
                    .failure(id, &model)
                    .ok()
                    .flatten()
                    .is_some()
                {
                    "unavailable"
                } else if self
                    .inner
                    .store
                    .missing(id, &model, 1)
                    .is_ok_and(|v| v.is_empty())
                {
                    "ready"
                } else {
                    "preparing"
                }
            }
        };
        json!({"keyword":if coverage.is_some() {"ready"} else {"preparing"}, "semantic":semantic, "coverage":coverage})
    }

    pub fn prepare(
        &self,
        descriptor: Descriptor,
        cache: &RepoCache,
        deadline: Instant,
    ) -> Result<Prepared> {
        let mut corpus = corpus::prepare(
            cache,
            &self.inner.registry,
            descriptor,
            &self.inner.config,
            deadline,
        )?;
        if Instant::now() >= deadline {
            return Err(AIexError::RefreshPending);
        }
        corpus.documents.clear();
        Ok(Prepared {
            service: self.clone(),
            corpus,
        })
    }

    pub fn update(
        &self,
        index: Option<&str>,
        path: &[String],
        command: Option<&str>,
        deadline: Instant,
    ) -> Result<UpdateReport> {
        self.update_inner(index, path, command, deadline)
    }

    fn update_inner(
        &self,
        index: Option<&str>,
        path: &[String],
        command: Option<&str>,
        deadline: Instant,
    ) -> Result<UpdateReport> {
        let cache = self
            .inner
            .cache
            .session(Freshness::CachedOk, deadline)
            .cached_only();
        let inventory = corpus::inventory(&cache, &self.inner.registry, deadline, index, path);
        let mut report = UpdateReport {
            unavailable_levels: inventory.unavailable_levels,
            inventory_limited: inventory.limited,
            ..Default::default()
        };
        if index.is_none()
            && path.is_empty()
            && inventory.unavailable_levels == 0
            && !inventory.limited
        {
            let active: Vec<_> = inventory
                .sources
                .iter()
                .filter(|s| self.supports(&s.route.index, &s.route.path))
                .map(|s| s.id.clone())
                .collect();
            self.inner.store.prune(&active)?;
        }
        let mut prepared = Vec::new();
        for descriptor in inventory.sources {
            if !self.supports(&descriptor.route.index, &descriptor.route.path) {
                continue;
            }
            if index.is_some_and(|i| descriptor.route.index != i)
                || !descriptor.route.path.starts_with(path)
                || command.is_some_and(|id| {
                    descriptor.repo.is_none()
                        || descriptor.route.path != path
                        || !corpus::level(
                            &cache,
                            &self.inner.registry,
                            &descriptor.route.index,
                            path,
                        )
                        .is_ok_and(|level| {
                            level.find(id).is_some_and(|entry| {
                                matches!(entry.entry.kind, crate::index::EntryKind::Command { .. })
                                    && descriptor.repo.as_ref() == Some(&entry.origin)
                            })
                        })
                })
            {
                continue;
            }
            if Instant::now() >= deadline {
                report.pending_sources += 1;
                continue;
            }
            match corpus::prepare(
                &cache,
                &self.inner.registry,
                descriptor,
                &self.inner.config,
                deadline,
            ) {
                Ok(corpus) => {
                    report.changed_sources += usize::from(
                        self.inner
                            .store
                            .publish(&corpus, self.inner.config.chunk_bytes)?,
                    );
                    report.indexed_sources += 1;
                    report.partial_sources +=
                        usize::from(corpus.coverage.limited || corpus.coverage.missing_files > 0);
                    prepared.push(corpus.descriptor.id);
                }
                Err(AIexError::RefreshPending) => report.pending_sources += 1,
                Err(error) => report.errors.push(error.to_string()),
            }
        }
        self.embed_sources(&prepared, deadline, &mut report)?;
        if let Some(_owner) = try_lock(&self.inner.locks.join("embeddings.lock"))? {
            self.inner.store.collect_vectors(
                self.inner
                    .config
                    .embedding
                    .as_ref()
                    .map(|p| p.identity())
                    .as_deref(),
            )?;
        }
        Ok(report)
    }

    /// Explicit preparation of one source; never inventories or indexes siblings.
    pub fn update_source(
        &self,
        descriptor: Descriptor,
        cache: &RepoCache,
        deadline: Instant,
    ) -> Result<UpdateReport> {
        let corpus = corpus::prepare(
            cache,
            &self.inner.registry,
            descriptor,
            &self.inner.config,
            deadline,
        )?;
        let mut report = UpdateReport {
            indexed_sources: 1,
            changed_sources: usize::from(
                self.inner
                    .store
                    .publish(&corpus, self.inner.config.chunk_bytes)?,
            ),
            partial_sources: usize::from(
                corpus.coverage.limited || corpus.coverage.missing_files > 0,
            ),
            ..Default::default()
        };
        self.embed_sources(&[corpus.descriptor.id], deadline, &mut report)?;
        Ok(report)
    }

    fn embed_sources(
        &self,
        prepared: &[String],
        deadline: Instant,
        report: &mut UpdateReport,
    ) -> Result<()> {
        let Some(provider) = &self.inner.config.embedding else {
            return Ok(());
        };
        let model = provider.identity();
        let Some(_owner) = try_lock(&self.inner.locks.join("embeddings.lock"))? else {
            report.pending_sources += prepared
                .iter()
                .filter(|id| {
                    self.inner
                        .store
                        .missing(id, &model, 1)
                        .is_ok_and(|v| !v.is_empty())
                })
                .count();
            return Ok(());
        };
        for id in prepared {
            if let Some(error) = self.inner.store.failure(id, &model)? {
                // A provider may have just been started outside this process.
                // Successful readiness overrides the old 30-second failure.
                match lifecycle::ensure_started(
                    provider,
                    deadline.min(Instant::now() + Duration::from_secs(provider.timeout_secs)),
                    false,
                ) {
                    Ok(()) => self.inner.store.set_failure(id, &model, None)?,
                    Err(_) => {
                        let diagnostic = provider::cached_diagnostic(&error);
                        if diagnostic["code"] == "provider_starting" {
                            report.pending_sources += 1;
                        } else {
                            report
                                .errors
                                .push(diagnostic["message"].as_str().unwrap_or(&error).into());
                        }
                        continue;
                    }
                }
            }
            loop {
                let missing = self.inner.store.missing(id, &model, 8)?;
                if missing.is_empty() {
                    self.inner.store.set_failure(id, &model, None)?;
                    break;
                }
                if Instant::now() >= deadline {
                    report.pending_sources += 1;
                    break;
                }
                // Queries take a shared priority marker. Yield between small batches.
                let Some(priority) = try_lock(&self.inner.locks.join("query-priority.lock"))?
                else {
                    report.pending_sources += 1;
                    break;
                };
                drop(priority);
                let keys: Vec<_> = missing.iter().map(|(key, _)| key.clone()).collect();
                let inputs: Vec<_> = missing.into_iter().map(|(_, input)| input).collect();
                match provider
                    .embed_with_timeout(
                        &inputs,
                        false,
                        deadline.saturating_duration_since(Instant::now()),
                    )
                    .and_then(|vectors| self.inner.store.insert_vectors(&model, &keys, &vectors))
                {
                    Ok(()) => report.embedded_chunks += keys.len(),
                    Err(error) => {
                        self.inner.store.set_failure(
                            id,
                            &model,
                            Some(&provider::diagnostic(&error).to_string()),
                        )?;
                        if provider::diagnostic(&error)["code"] == "provider_starting" {
                            report.pending_sources += 1;
                        } else {
                            report.errors.push(error.to_string());
                        }
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

impl Prepared {
    pub fn execute(&self, query: &str, mode: Mode, limit: usize) -> Result<Value> {
        self.execute_with_fallback(query, mode, limit, Fallback::None)
    }

    pub fn execute_with_fallback(
        &self,
        query: &str,
        requested: Mode,
        limit: usize,
        fallback: Fallback,
    ) -> Result<Value> {
        let inner = &self.service.inner;
        let mode = requested.resolve(inner.config.embedding.is_some());
        let id = &self.corpus.descriptor.id;
        if inner.store.generation(id)?.as_deref() != Some(&self.corpus.generation) {
            return Ok(updates::required(&self.corpus.descriptor, requested, mode));
        }
        let mut semantic = json!({"status":"not_configured"});
        let mut used = Mode::Keyword;
        let mut embedding = None;
        let mut model = String::new();
        let mut needs_update = false;
        if mode != Mode::Keyword {
            if let Some(provider) = &inner.config.embedding {
                model = provider.identity();
                if !inner.store.missing(id, &model, 1)?.is_empty() {
                    needs_update = true;
                    semantic = json!({"status":"update_required"});
                    if let Some(error) = inner.store.failure(id, &model)? {
                        semantic = provider::cached_diagnostic(&error);
                        semantic["status"] = json!("unavailable");
                    }
                } else if self.corpus.coverage.indexed_files > 0 {
                    let priority = lock_file(&inner.locks.join("query-priority.lock"))?;
                    priority.lock_shared()?;
                    match provider.embed(&[query.into()], true) {
                        Ok(mut values)
                            if inner.store.dimensions(&model)? == Some(values[0].len()) =>
                        {
                            embedding = values.pop();
                            used = mode;
                            semantic = json!({"status":"ready"});
                        }
                        Ok(_) => {
                            semantic = json!({"status":"unavailable", "code":"model_mismatch", "retryable":false, "message":"Embedding dimensions changed; configure a new model revision."})
                        }
                        Err(error) => {
                            semantic = provider::diagnostic(&error);
                            semantic["status"] =
                                json!(if semantic["code"] == "provider_starting" {
                                    "preparing"
                                } else {
                                    "unavailable"
                                });
                        }
                    }
                } else {
                    semantic = json!({"status":"empty"});
                    used = mode;
                }
            }
        }
        let mut response = json!({"status":"ready", "mode_used":used, "semantic":semantic,
            "coverage":self.corpus.coverage, "hits":[], "truncated":false});
        if self.corpus.descriptor.repo.is_some() {
            response["source_id"] = json!(id);
        } else {
            response["index"] = json!(self.corpus.descriptor.route.index);
            response["path"] = json!(self.corpus.descriptor.route.path);
        }
        response = response::finish(response, requested, mode, fallback);
        if needs_update {
            updates::warn(&mut response, &[&self.corpus.descriptor]);
        }
        if matches!(response["status"].as_str(), Some("ready" | "degraded")) {
            let mut hits = inner.store.query(
                &self.corpus,
                query,
                used,
                embedding.as_deref().map(|v| (model.as_str(), v)),
                limit + 1,
            )?;
            response["truncated"] = json!(hits.len() > limit);
            hits.truncate(limit);
            response["hits"] = json!(hits);
        }
        Ok(response)
    }
}

/// Byte budget includes the result metadata and read routes, not just excerpts.
pub fn bounded(mut value: Value, max_bytes: usize) -> Result<String> {
    loop {
        let body = serde_json::to_string(&value).map_err(|e| AIexError::Other(e.to_string()))?;
        if body.len() <= max_bytes {
            return Ok(body);
        }
        value["truncated"] = json!(true);
        // Large scopes can need many updates. Keep an actionable hint within
        // the same output budget as hits, and report how many hints were omitted.
        if let Some(warnings) = value.get_mut("warnings").and_then(Value::as_array_mut) {
            if let Some(warning) = warnings
                .iter_mut()
                .find(|w| w["sources"].as_array().is_some_and(|s| s.len() > 1))
            {
                warning["sources"].as_array_mut().unwrap().pop();
                warning["more_sources"] = json!(warning["more_sources"].as_u64().unwrap_or(0) + 1);
                continue;
            }
        }
        // Keep status, coverage and callable arguments; trim repeated prose in
        // update advisories before rejecting a small response budget.
        if value["warnings"].as_array().is_some_and(|warnings| {
            warnings
                .iter()
                .any(|w| w["code"] == "search_index_outdated")
        }) {
            if value.as_object_mut().unwrap().remove("message").is_some() {
                continue;
            }
            if value["error"]["code"] == "embeddings_missing"
                && value["error"]
                    .as_object_mut()
                    .unwrap()
                    .remove("action")
                    .is_some()
            {
                continue;
            }
            if let Some(warning) = value["warnings"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|w| {
                    w["code"] == "search_index_outdated"
                        && w["message"].as_str().is_some_and(|s| s.len() > 50)
                })
            {
                warning["message"] = json!("Call update_source for current coverage.");
                continue;
            }
        }
        let Some(hits) = value.get_mut("hits").and_then(Value::as_array_mut) else {
            return Err(AIexError::Other(
                "search response metadata exceeds output budget".into(),
            ));
        };
        if hits.pop().is_none() {
            return Err(AIexError::Other(
                "search response metadata exceeds output budget".into(),
            ));
        }
    }
}
