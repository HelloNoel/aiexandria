//! Explicit preparation hints: searching never starts document indexing.
use serde_json::{json, Value};

use super::{corpus::Descriptor, Mode};

pub(crate) fn hint(source: &Descriptor) -> Value {
    let arguments = if source.repo.is_some() {
        json!({"source_id": source.id})
    } else {
        json!({"index": source.route.index, "path": source.route.path})
    };
    json!({"tool":"update_source", "arguments":arguments})
}

pub(crate) fn warn(value: &mut Value, sources: &[&Descriptor]) {
    if sources.is_empty() {
        return;
    }
    let updates: Vec<_> = sources
        .iter()
        .take(8)
        .map(|source| json!({"update":hint(source)}))
        .collect();
    let warning = json!({
        "code":"search_index_outdated",
        "message":"Index coverage is stale or incomplete. Search did not start indexing. Call update_source for needed sources, then repeat; use aiexandria update for all sources.",
        "affected_sources":sources.len(), "sources":updates,
        "more_sources":sources.len().saturating_sub(updates.len())
    });
    let warnings = value
        .as_object_mut()
        .unwrap()
        .entry("warnings")
        .or_insert_with(|| json!([]));
    warnings.as_array_mut().unwrap().push(warning);
    value["index_freshness"] = json!({"status":"outdated", "indexing_started":false});
}

pub(crate) fn required_arguments(arguments: Value, requested: Mode, resolved: Mode) -> Value {
    json!({
        "status":"update_required", "mode_requested":requested, "mode_resolved":resolved,
        "mode_used":null, "hits":[], "truncated":false,
        "warnings":[{"code":"search_index_unavailable",
            "message":"This source could not be prepared from the existing cache. Search did not start an update. Call update_source if current coverage is needed, then repeat the search.",
            "update":{"tool":"update_source", "arguments":arguments}}]
    })
}

pub(crate) fn required(source: &Descriptor, requested: Mode, resolved: Mode) -> Value {
    let mut value = json!({
        "status":"update_required", "mode_requested":requested, "mode_resolved":resolved,
        "mode_used":null, "hits":[], "truncated":false,
        "message":"This source has no search index matching its current cached documents. Call update_source using the warning's arguments, then repeat the search."
    });
    warn(&mut value, &[source]);
    value
}
