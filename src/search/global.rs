//! Bounded retrieval over the union of currently authorized, indexed cached sources.
use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

use super::{corpus, Mode, SearchService};
use crate::cache::{lock_file, RepoCache};
use crate::error::{AIexError, Result};

#[derive(Default, Clone, Serialize)]
pub struct Coverage {
    pub indexes: usize,
    pub sources_discovered: usize,
    pub sources_searched: usize,
    pub pending_sources: usize,
    pub unavailable_sources: usize,
    pub unavailable_levels: usize,
    pub uncached_repositories: usize,
    pub partial_sources: usize,
    pub documents_searched: usize,
    pub chunks_searched: usize,
    pub embedded_chunks: usize,
    pub limited: bool,
    pub cached_only: bool,
    pub partial: bool,
}

pub struct SourceFilter {
    pub id: String,
    pub index: String,
    pub path: Vec<String>,
}

pub struct Document {
    pub file: String,
    pub revision: String,
    pub repository: String,
}

pub struct Source {
    pub descriptor: corpus::Descriptor,
    pub generation: String,
    pub documents: Vec<Document>,
}

pub struct Prepared {
    service: SearchService,
    pub(crate) sources: Vec<Source>,
    coverage: Coverage,
    outdated: Vec<corpus::Descriptor>,
}

pub struct QueryOptions {
    pub limit: usize,
    pub max_chunks: usize,
    pub deadline: Instant,
}

#[derive(Default)]
pub struct QueryResult {
    pub hits: Vec<Value>,
    pub sources_searched: usize,
    pub changed_sources: usize,
    pub documents_searched: usize,
    pub chunks_searched: usize,
    pub embedded_chunks: usize,
    pub limited: bool,
    pub timed_out: bool,
    pub truncated: bool,
}

impl SearchService {
    pub fn prepare_global(
        &self,
        cache: &RepoCache,
        indexes: &[String],
        filters: &[SourceFilter],
        deadline: Instant,
    ) -> Result<Prepared> {
        let mut registry = (*self.inner.registry).clone();
        if !indexes.is_empty() {
            registry.indexes.retain(|name, _| indexes.contains(name));
        }
        let cache = cache.cached_only();
        let source_ids: Vec<_> = filters.iter().map(|filter| filter.id.clone()).collect();
        let inventory = if filters.is_empty() {
            corpus::inventory(&cache, &registry, deadline, None, &[])
        } else {
            // Explicit source filters do not scan unrelated sub-indexes, or count
            // their unavailable metadata as gaps in the requested scope.
            let mut inventory = corpus::Inventory::default();
            for filter in filters {
                if Instant::now() >= deadline {
                    inventory.limited = true;
                    break;
                }
                let level = match corpus::level(&cache, &registry, &filter.index, &filter.path) {
                    Ok(level) => level,
                    Err(_) => {
                        inventory.unavailable_levels += 1;
                        continue;
                    }
                };
                let descriptor = if filter.id.starts_with("curated:") {
                    Some(corpus::Descriptor::curated(
                        &filter.index,
                        &filter.path,
                        &level,
                    ))
                } else {
                    self.inner.store.descriptor(&filter.id)?
                };
                if let Some(descriptor) = descriptor {
                    if descriptor.id == filter.id
                        && descriptor.route.index == filter.index
                        && descriptor.route.path == filter.path
                    {
                        inventory.sources.push(descriptor);
                    }
                }
            }
            inventory
        };
        let mut coverage = Coverage {
            indexes: registry.indexes.len(),
            unavailable_levels: inventory.unavailable_levels,
            uncached_repositories: inventory.uncached_repositories,
            limited: inventory.limited,
            cached_only: true,
            ..Default::default()
        };
        let mut sources = Vec::new();
        let mut outdated = Vec::new();
        let mut selected = HashSet::new();
        for descriptor in inventory.sources {
            if !self.supports(&descriptor.route.index, &descriptor.route.path)
                || (!source_ids.is_empty() && !source_ids.contains(&descriptor.id))
            {
                continue;
            }
            selected.insert(descriptor.id.clone());
            coverage.sources_discovered += 1;
            if coverage.sources_discovered > self.inner.config.global_max_sources
                || Instant::now() >= deadline
            {
                coverage.limited = true;
                continue;
            }
            // Re-resolve the current documents and their leased revisions; never trust
            // stored membership as read authority. Do not publish/re-embed on this path.
            match corpus::prepare(
                &cache,
                &registry,
                descriptor.clone(),
                &self.inner.config,
                deadline,
            ) {
                Ok(corpus) => {
                    coverage.partial_sources +=
                        usize::from(corpus.coverage.limited || corpus.coverage.missing_files > 0);
                    if self
                        .inner
                        .store
                        .generation(&corpus.descriptor.id)?
                        .as_deref()
                        != Some(&corpus.generation)
                    {
                        coverage.pending_sources += 1;
                        outdated.push(corpus.descriptor);
                        continue;
                    }
                    sources.push(Source {
                        descriptor: corpus.descriptor,
                        generation: corpus.generation,
                        documents: corpus
                            .documents
                            .into_iter()
                            .map(|doc| Document {
                                file: doc.file,
                                revision: doc.revision,
                                repository: doc.repository,
                            })
                            .collect(),
                    });
                }
                Err(AIexError::RefreshPending) => {
                    coverage.pending_sources += 1;
                    outdated.push(descriptor);
                }
                Err(_) => coverage.unavailable_sources += 1,
            }
        }
        coverage.unavailable_sources += source_ids
            .iter()
            .filter(|id| !selected.contains(*id))
            .count();
        Ok(Prepared {
            service: self.clone(),
            sources,
            coverage,
            outdated,
        })
    }
}

impl Prepared {
    pub fn execute(&self, query: &str, mode: Mode, limit: usize) -> Result<Value> {
        self.execute_with_fallback(query, mode, limit, super::Fallback::None)
    }

    pub fn execute_with_fallback(
        &self,
        query: &str,
        requested: Mode,
        limit: usize,
        fallback: super::Fallback,
    ) -> Result<Value> {
        let inner = &self.service.inner;
        let mode = requested.resolve(inner.config.embedding.is_some());
        let deadline = Instant::now() + Duration::from_secs(inner.config.global_timeout_secs);
        let mut semantic = json!({"status":"not_configured"});
        let mut vector = None;
        let mut model = String::new();
        let mut needs_update: Vec<_> = self.outdated.iter().collect();
        if mode != Mode::Keyword {
            if let Some(provider) = &inner.config.embedding {
                model = provider.identity();
                semantic = json!({"status":"update_required"});
                for source in &self.sources {
                    if !inner
                        .store
                        .missing(&source.descriptor.id, &model, 1)?
                        .is_empty()
                    {
                        needs_update.push(&source.descriptor);
                    }
                }
                if let Some(dimensions) = inner.store.dimensions(&model)? {
                    if !self.sources.is_empty() {
                        let priority = lock_file(&inner.locks.join("query-priority.lock"))?;
                        priority.lock_shared()?;
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        let budget = if fallback == super::Fallback::Keyword {
                            remaining.saturating_sub((remaining / 4).min(Duration::from_secs(1)))
                        } else {
                            remaining
                        };
                        match provider.embed_with_timeout(&[query.into()], true, budget) {
                            Ok(mut values) if values[0].len() == dimensions => {
                                vector = values.pop()
                            }
                            Ok(_) => {
                                semantic = json!({"status":"unavailable","code":"model_mismatch","retryable":false,"message":"Embedding dimensions changed; configure a new model revision."})
                            }
                            Err(error) => {
                                semantic = super::provider::diagnostic(&error);
                                semantic["status"] =
                                    json!(if semantic["code"] == "provider_starting" {
                                        "preparing"
                                    } else {
                                        "unavailable"
                                    });
                            }
                        }
                    }
                }
                if vector.is_none() && semantic["status"] == "update_required" {
                    for source in &self.sources {
                        if let Some(error) = inner.store.failure(&source.descriptor.id, &model)? {
                            semantic = super::provider::cached_diagnostic(&error);
                            semantic["status"] =
                                json!(if semantic["code"] == "provider_starting" {
                                    "preparing"
                                } else {
                                    "unavailable"
                                });
                            break;
                        }
                    }
                }
            }
        }
        let mut result = inner.store.query_global(
            &self.sources,
            query,
            mode,
            vector.as_deref().map(|v| (model.as_str(), v)),
            QueryOptions {
                limit,
                max_chunks: inner.config.global_max_chunks,
                deadline,
            },
        )?;
        let mut used = Mode::Keyword;
        if result.changed_sources > 0 {
            for source in &self.sources {
                if inner.store.generation(&source.descriptor.id)?.as_deref()
                    != Some(&source.generation)
                    && !needs_update.iter().any(|s| s.id == source.descriptor.id)
                {
                    needs_update.push(&source.descriptor);
                }
            }
        }
        if mode != Mode::Keyword && vector.is_some() {
            semantic = json!({"status": if result.embedded_chunks == result.chunks_searched {"ready"} else {"update_required"}});
            used = mode;
        }
        if mode != Mode::Keyword && semantic["status"] == "update_required" {
            for source in &self.sources {
                if let Some(error) = inner.store.failure(&source.descriptor.id, &model)? {
                    semantic = super::provider::cached_diagnostic(&error);
                    semantic["status"] = json!(if semantic["code"] == "provider_starting" {
                        "preparing"
                    } else {
                        "unavailable"
                    });
                    break;
                }
            }
        }
        if mode != Mode::Keyword
            && semantic["status"] != "ready"
            && fallback == super::Fallback::Keyword
        {
            // An explicit fallback is a consistent keyword ranking of the scope,
            // not a silently uneven mix of vector-ready and keyword-only files.
            result = inner.store.query_global(
                &self.sources,
                query,
                Mode::Keyword,
                None,
                QueryOptions {
                    limit,
                    max_chunks: inner.config.global_max_chunks,
                    deadline,
                },
            )?;
            used = Mode::Keyword;
        }
        let mut coverage = self.coverage.clone();
        coverage.sources_searched = result.sources_searched;
        coverage.pending_sources += result.changed_sources;
        coverage.documents_searched = result.documents_searched;
        coverage.chunks_searched = result.chunks_searched;
        coverage.embedded_chunks = result.embedded_chunks;
        coverage.limited |= result.limited;
        coverage.partial = coverage.limited
            || coverage.pending_sources > 0
            || coverage.unavailable_sources > 0
            || coverage.unavailable_levels > 0
            || coverage.uncached_repositories > 0
            || coverage.partial_sources > 0
            || (mode != Mode::Keyword && result.embedded_chunks < result.chunks_searched);
        let mut value = json!({"status":"ready", "scope":"global", "mode_used":used,
            "semantic":semantic, "coverage":coverage, "hits":result.hits,"truncated":result.truncated});
        value = super::response::finish(value, requested, mode, fallback);
        if result.timed_out && value["status"] != "unavailable" {
            value["status"] = json!("limited");
            value["message"] = json!("Global search reached its work deadline; narrow indexes or source_ids, or increase global_timeout_secs.");
        } else if coverage.sources_searched == 0
            && coverage.partial
            && value["status"] != "unavailable"
        {
            value["status"] = json!(if coverage.limited {
                "limited"
            } else if coverage.pending_sources > 0 {
                "update_required"
            } else {
                "unavailable"
            });
            value["mode_used"] = Value::Null;
            value["message"] = json!("No current indexed sources were searched. Call update_source for a selected source, or run aiexandria update for the collection.");
        }
        if value["status"] == "preparing" {
            value["retry_after_ms"] = json!(2000);
        }
        super::updates::warn(&mut value, &needs_update);
        Ok(value)
    }
}
