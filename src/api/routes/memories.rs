use crate::api::error::ApiError;
use crate::api::server::AppState;
use crate::engine::retrieval::{validate_batch_ids, BatchGetResult, RetrievalResults};
use crate::engine::{NewMemory, SearchMode, Visibility};
use axum::extract::{Path, Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Deserialize)]
pub struct StoreRequest {
    pub content: String,
    pub tags: Option<Vec<String>>,
    pub realm_hint: Option<String>,
    pub source: Option<String>,
    /// "private" (default) | "public". Unknown values fall back to
    /// "private" so a malformed caller can never accidentally mark a
    /// memory shareable.
    pub visibility: Option<String>,
    pub evidence: Option<crate::storage::evidence::CaptureRequest>,
    pub idempotency_key: Option<String>,
    /// Weibull decay type: profile|preference|entity|relationship|setup
    /// |pattern|fact|project|observation|learning|general (default).
    /// Personal-knowledge memories should pass a long-lived type to
    /// avoid the 7-day general-type auto-archive.
    pub memory_type: Option<String>,
    /// Only opt in when the user explicitly confirms this memory.
    #[serde(default)]
    pub certified: bool,
}

#[derive(Deserialize)]
pub struct SearchRequest {
    pub query: String,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub realm: Option<String>,
    pub tags: Option<Vec<String>>,
    pub min_score: Option<f32>,
    #[serde(default)]
    pub compact: bool,
    /// Optional visibility filter ("private" | "public").
    pub visibility: Option<String>,
}

#[derive(Deserialize)]
pub struct IngestRequest {
    pub path: String,
    pub chunk_by: Option<String>,
    pub realm_hint: Option<String>,
}

#[derive(Serialize)]
pub struct StoreResponse {
    pub id: String,
    pub status: String,
}

pub async fn store(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StoreRequest>,
) -> Result<Json<StoreResponse>, crate::api::error::ApiError> {
    let tags = req.tags.unwrap_or_default();
    if let Some(capture) = req.evidence {
        // Evidence capture keeps the ledger's strict contract: the visibility
        // must be exactly "private" or "public", not fail-closed to private.
        let visibility = match req.visibility.as_deref() {
            None => Visibility::Private,
            Some(raw) => Visibility::parse_strict(raw).ok_or_else(|| {
                ApiError::BadRequest(
                    "invalid evidence metadata or conflicting idempotency key".into(),
                )
            })?,
        };
        let id = state
            .engine
            .store_with_evidence(
                NewMemory {
                    tags,
                    realm_hint: req.realm_hint.as_deref(),
                    source: req.source.as_deref(),
                    visibility,
                    memory_type: req.memory_type.as_deref(),
                    certified: req.certified,
                    ..NewMemory::new(&req.content)
                },
                req.idempotency_key.as_deref(),
                &capture,
            )
            .await?;
        return Ok(Json(StoreResponse {
            id,
            status: "stored".into(),
        }));
    }
    if req.idempotency_key.is_some() {
        return Err(ApiError::BadRequest(
            "idempotency_key requires evidence capture".into(),
        ));
    }
    let stored = state
        .engine
        .write_memory(NewMemory {
            tags,
            realm_hint: req.realm_hint.as_deref(),
            source: req.source.as_deref(),
            visibility: Visibility::from_option(req.visibility.as_deref()),
            memory_type: req.memory_type.as_deref(),
            certified: req.certified,
            ..NewMemory::new(&req.content)
        })
        .await?;
    Ok(Json(StoreResponse {
        id: stored.id,
        status: "stored".into(),
    }))
}

pub async fn evidence(
    State(state): State<Arc<AppState>>,
    Path((memory_id, source_id)): Path<(String, String)>,
) -> Result<Json<crate::storage::evidence::SourceRecord>, ApiError> {
    Ok(Json(
        state.engine.read_evidence(&memory_id, &source_id).await?,
    ))
}

pub async fn restore_duplicate(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<crate::engine::dedup_removal::DuplicateRestoreResult>, ApiError> {
    Ok(Json(state.engine.restore_duplicate(&id).await?))
}

pub async fn unconsolidate(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<crate::storage::qdrant::UnconsolidateResult>, ApiError> {
    Ok(Json(state.engine.unconsolidate(&id).await?))
}

#[derive(Default, Deserialize)]
pub struct CertifyRequest {
    pub by: Option<String>,
    pub note: Option<String>,
}

pub async fn certify(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<CertifyRequest>>,
) -> Result<Json<crate::storage::qdrant::MemoryPoint>, ApiError> {
    let Json(req) = body.unwrap_or_default();
    let memory = state
        .engine
        .set_certification(&id, false, req.by.as_deref(), req.note.as_deref())
        .await?
        .ok_or_else(|| ApiError::NotFound(id))?;
    Ok(Json(memory))
}

pub async fn revoke_certification(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<crate::storage::qdrant::MemoryPoint>, ApiError> {
    let memory = state
        .engine
        .set_certification(&id, true, None, None)
        .await?
        .ok_or_else(|| ApiError::NotFound(id))?;
    Ok(Json(memory))
}

pub async fn search(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SearchRequest>,
) -> Result<Json<SearchResponse>, crate::api::error::ApiError> {
    retrieve(&state, req, SearchMode::Recall).await
}

pub async fn peek(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SearchRequest>,
) -> Result<Json<SearchResponse>, crate::api::error::ApiError> {
    // Bound background requests separately from interactive search.
    if !(1..=100).contains(&req.limit.unwrap_or(10))
        || req.offset.unwrap_or(0) > 10_000
        || req.query.trim().is_empty()
        || req.query.len() > 4096
    {
        return Err(ApiError::BadRequest("invalid peek bounds".into()));
    }
    retrieve(&state, req, SearchMode::Peek).await
}

async fn retrieve(
    state: &AppState,
    req: SearchRequest,
    mode: SearchMode,
) -> Result<Json<SearchResponse>, ApiError> {
    if req.min_score.is_some_and(|score| !score.is_finite()) {
        return Err(ApiError::BadRequest("min_score must be finite".into()));
    }
    let limit = req.limit.unwrap_or(10);
    let offset = req.offset.unwrap_or(0);
    let tags_ref = req.tags.clone();
    let outcome = state
        .engine
        .ranked_search(
            &req.query,
            req.realm.as_deref(),
            tags_ref.as_deref().map(|t| t.as_ref()),
            limit,
            offset,
            req.min_score.unwrap_or(0.3),
            req.visibility.as_deref(),
            mode,
        )
        .await?;
    let total = outcome.results.len();
    Ok(Json(SearchResponse {
        coverage: outcome.coverage,
        results: RetrievalResults::new(outcome.results, req.compact),
        total,
        limit,
        offset,
    }))
}

#[derive(Serialize)]
pub struct SearchResponse {
    pub coverage: crate::engine::coverage::SearchCoverage,
    pub results: RetrievalResults,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
}

/// GET query form complements the existing POST JSON search.
pub async fn search_get(
    state: State<Arc<AppState>>,
    Query(req): Query<SearchRequest>,
) -> Result<Json<SearchResponse>, ApiError> {
    search(state, Json(req)).await
}

#[derive(Deserialize)]
pub struct BatchGetRequest {
    pub ids: Vec<String>,
}

pub async fn batch_get(
    State(state): State<Arc<AppState>>,
    Json(req): Json<BatchGetRequest>,
) -> Result<Json<BatchGetResult>, ApiError> {
    validate_batch_ids(&req.ids).map_err(|message| ApiError::BadRequest(message.into()))?;
    Ok(Json(state.engine.batch_get(&req.ids).await?))
}

pub async fn get(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<crate::storage::qdrant::MemoryPoint>, crate::api::error::ApiError> {
    let memory = state.engine.get_memory(&id).await.map_err(|e| {
        if e.to_string().starts_with("Memory not found:") {
            ApiError::NotFound(id)
        } else {
            ApiError::Internal(e)
        }
    })?;
    Ok(Json(memory))
}

pub async fn delete(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, crate::api::error::ApiError> {
    state.engine.delete_memory(&id).await?;
    Ok(Json(serde_json::json!({"deleted": id})))
}

pub async fn recall(
    State(state): State<Arc<AppState>>,
    Query(params): Query<RecallParams>,
) -> Result<Json<RecallResponse>, crate::api::error::ApiError> {
    let limit = params.limit.unwrap_or(10);
    let offset = params.offset.unwrap_or(0);
    let all_results = state
        .engine
        .recall(limit + offset, params.realm.as_deref())
        .await?;
    let total = all_results.len();
    let results: Vec<_> = all_results.into_iter().skip(offset).take(limit).collect();
    Ok(Json(RecallResponse {
        results: RetrievalResults::new(results, params.compact),
        total,
        limit,
        offset,
    }))
}

#[derive(Serialize)]
pub struct RecallResponse {
    pub results: RetrievalResults,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
}

/// Get tag suggestions (most commonly used tags).
pub async fn tags(
    State(state): State<Arc<AppState>>,
    Query(params): Query<TagParams>,
) -> Result<Json<Vec<TagSuggestion>>, crate::api::error::ApiError> {
    let limit = params.limit.unwrap_or(20);
    let tags = state.engine.get_tag_suggestions(limit).await?;
    Ok(Json(
        tags.into_iter()
            .map(|(tag, count)| TagSuggestion { tag, count })
            .collect(),
    ))
}

#[derive(Deserialize)]
pub struct TagParams {
    pub limit: Option<usize>,
}

#[derive(Serialize)]
pub struct TagSuggestion {
    pub tag: String,
    pub count: u32,
}

#[derive(Deserialize)]
pub struct RecallParams {
    #[serde(default)]
    pub compact: bool,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub realm: Option<String>,
}

#[derive(Deserialize)]
pub struct ListParams {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub realm: Option<String>,
    /// Sort field: "ingested_at", "importance", "last_accessed", "access_count". Default: "ingested_at"
    #[serde(default = "default_sort")]
    pub sort: String,
    /// Sort direction: "asc" or "desc". Default: "desc" (newest first)
    #[serde(default = "default_dir")]
    pub direction: String,
    /// Visibility filter: "private" | "public". Omit for all.
    pub visibility: Option<String>,
}

fn default_sort() -> String {
    "ingested_at".into()
}
fn default_dir() -> String {
    "desc".into()
}

/// GET /api/v1/memories — List all memories with optional sort/filter, no recency bias.
pub async fn list(
    State(state): State<Arc<AppState>>,
    Query(params): Query<ListParams>,
) -> Result<Json<ListResponse>, crate::api::error::ApiError> {
    let limit = params.limit.unwrap_or(50);
    let offset = params.offset.unwrap_or(0);
    let _sort_field = params.sort.as_str();
    let _descending = params.direction.as_str() != "asc";

    let memories = state
        .engine
        .list_memories(
            params.realm.as_deref(),
            &params.sort,
            params.direction.as_str() != "asc",
            params.visibility.as_deref(),
        )
        .await?;
    let total = memories.len();
    let page: Vec<_> = memories.into_iter().skip(offset).take(limit).collect();

    Ok(Json(ListResponse {
        memories: page,
        total,
        limit,
        offset,
    }))
}

#[derive(Serialize)]
pub struct ListResponse {
    pub memories: Vec<crate::storage::qdrant::MemoryPoint>,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
}

/// GET /api/v1/memories/verification-summary — counts by verification status.
/// Registered before `/memories/{id}` so the static segment wins.
pub async fn verification_summary(
    State(state): State<Arc<AppState>>,
) -> Result<Json<crate::storage::qdrant::VerificationStatusCounts>, crate::api::error::ApiError> {
    let counts = state.engine.verification_summary().await?;
    Ok(Json(counts))
}

/// GET /api/v1/memories/public — discovery endpoint for A2A peers.
///
/// Returns a list of public memories with their IDs, headings, and
/// short content previews. Used by the Hermes-A2A bridge to populate
/// the slice envelope's "what's available" payload before a peer
/// requests a specific memory by ID. Only visibility="public" is
/// ever returned. Operators who want zero discoverability can gate
/// this behind an auth check (a future commit) or rely on the
/// approved_peers list to refuse the subsequent fetch.
pub async fn public_memories(
    State(state): State<Arc<AppState>>,
    Query(params): Query<PublicMemoriesParams>,
) -> Result<Json<PublicMemoriesResponse>, crate::api::error::ApiError> {
    let limit = params.limit.unwrap_or(50);
    let offset = params.offset.unwrap_or(0);
    let memories = state
        .engine
        .list_memories(None, "ingested_at", true, Some("public"))
        .await?;
    let total = memories.len();
    // Truncate content for the discovery payload so a curious peer
    // can't pull a 50k-token memory through this endpoint.
    let page: Vec<_> = memories
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|m| {
            let preview: String = m.content.chars().take(280).collect();
            PublicMemoryPreview {
                id: m.id,
                heading: m.heading,
                realm_name: m.realm_name,
                content_preview: preview,
                tags: m.tags,
            }
        })
        .collect();
    Ok(Json(PublicMemoriesResponse {
        memories: page,
        total,
        limit,
        offset,
    }))
}

#[derive(Deserialize)]
pub struct PublicMemoriesParams {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Serialize)]
pub struct PublicMemoryPreview {
    pub id: String,
    pub heading: Option<String>,
    pub realm_name: String,
    pub content_preview: String,
    pub tags: Vec<String>,
}

#[derive(Serialize)]
pub struct PublicMemoriesResponse {
    pub memories: Vec<PublicMemoryPreview>,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
}

/// `POST /api/v1/memories/ingest` — ingest a file or directory.
///
/// Response preserves the original `status` + `path` fields but `status` is now
/// truthful: `"ingested"` (everything requested was stored), `"partial"` (some
/// stored, some failed), `"failed"` (nothing stored, something failed) or
/// `"empty"` (nothing ingestible found). Counts are per file; `issues` carries a
/// bounded, sanitized per-path detail list — never raw OS or service error text.
pub async fn ingest(
    State(state): State<Arc<AppState>>,
    Json(req): Json<IngestRequest>,
) -> Result<Json<serde_json::Value>, crate::api::error::ApiError> {
    let report = state
        .engine
        .ingest_path(
            &req.path,
            req.chunk_by.as_deref().unwrap_or("section"),
            req.realm_hint.as_deref(),
        )
        .await?;
    Ok(Json(ingest_response(&req.path, &report)))
}

/// Build the public ingest response body. Kept separate from the handler so the
/// shape (including the "no private error text" rule) is unit-testable.
pub(crate) fn ingest_response(
    path: &str,
    report: &crate::engine::ingester::IngestReport,
) -> serde_json::Value {
    let issues: Vec<serde_json::Value> = report
        .issues
        .iter()
        .map(|issue| {
            serde_json::json!({
                "path": issue.path,
                "outcome": issue.outcome.as_str(),
                "reason": issue.reason.as_str(),
            })
        })
        .collect();

    serde_json::json!({
        "status": report.status(),
        "path": path,
        "attempted": report.attempted,
        "stored": report.stored,
        "partial_files": report.partial_files,
        "skipped": report.skipped,
        "failed": report.failed,
        "ignored": report.ignored,
        "chunks": report.chunks,
        "chunks_stored": report.chunks_stored,
        "issues": issues,
        "issues_truncated": report.issues_truncated,
    })
}

pub async fn upvote(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state.engine.upvote(&id).await?;
    Ok(Json(serde_json::json!({ "status": "upvoted" })))
}

pub async fn downvote(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state.engine.downvote(&id).await?;
    Ok(Json(serde_json::json!({ "status": "downvoted" })))
}

/// PATCH /api/v1/memories/{id} — partial update of payload fields.
/// Accepts any subset of {memory_type, importance, visibility}; applies via Qdrant set_payload.
pub async fn update_memory(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .engine
        .refuse_evidence_mutation(&id)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    // Accept any subset of payload fields; apply via set_payload.
    let mut payload_obj = serde_json::Map::new();
    if let Some(t) = req.get("memory_type").and_then(|v| v.as_str()) {
        payload_obj.insert(
            "memory_type".to_string(),
            serde_json::Value::String(t.to_string()),
        );
    }
    if let Some(i) = req.get("importance").and_then(|v| v.as_f64()) {
        payload_obj.insert("importance".to_string(), serde_json::json!(i as f32));
    }
    if let Some(v) = req.get("visibility").and_then(|v| v.as_str()) {
        // Normalize here so PATCH can't sneak through an invalid value.
        let normalized = crate::storage::qdrant::normalize_visibility(v);
        payload_obj.insert(
            "visibility".to_string(),
            serde_json::Value::String(normalized.to_string()),
        );
    }
    if payload_obj.is_empty() {
        return Ok(Json(serde_json::json!({"id": id, "status": "no-op"})));
    }
    let payload: qdrant_client::Payload = serde_json::Value::Object(payload_obj)
        .try_into()
        .unwrap_or_default();
    state.engine.update_memory_payload(&id, payload).await?;
    Ok(Json(serde_json::json!({"id": id, "status": "updated"})))
}

pub async fn archive(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state.engine.archive_memory(&id).await?;
    Ok(Json(serde_json::json!({"archived": id})))
}

/// POST /api/v1/memories/upvote-by-content — fuzzy upvote by semantic query.
///
/// Runs a search for the top match and upvotes it. Refuses (404) if the top
/// similarity score falls below `min_score` so accidental upvotes of unrelated
/// memories are impossible. Returns the matched ID, score, content head,
/// and the new upvote count so callers can confirm what got hit.
///
/// This handler both reads (`content_head`) and writes (the upvote), and its
/// upvote takes no exclusive maintenance guard. It is therefore registered as a
/// gated retrieval POST in [`crate::api::server::is_gated_retrieval_post`], so
/// the read scope spans the search, this tombstone re-check, the write and the
/// serialized response; its nested engine reads take re-entrant permits.
pub async fn upvote_by_content(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpvoteByContentRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if req.query.trim().is_empty() {
        return Err(ApiError::BadRequest("query must not be empty".into()));
    }
    let min_score = req.min_score.unwrap_or(0.7);

    let results = state
        .engine
        .search(&req.query, None, None, 1, 0, min_score - 0.01)
        .await?;
    let top = results.into_iter().next().ok_or_else(|| {
        ApiError::NotFound(format!("no memory matched query (min_score={})", min_score))
    })?;
    if top.score < min_score {
        return Err(ApiError::NotFound(format!(
            "top match score {:.3} below threshold {}",
            top.score, min_score
        )));
    }

    let id = top.id.clone();
    // Re-check the durable tombstone before echoing content or writing. Search
    // already filters erased IDs, but the barrier must not depend on one query
    // path or on the transport wrapper being installed.
    state.engine.refuse_erased(&id).await.map_err(|e| {
        if e.to_string().starts_with("Memory not found:") {
            ApiError::NotFound(id.clone())
        } else {
            ApiError::Internal(e)
        }
    })?;
    let before = top.upvotes;
    state.engine.upvote(&id).await?;
    Ok(Json(serde_json::json!({
        "upvoted": id,
        "score": top.score,
        "content_head": top.content.chars().take(120).collect::<String>(),
        "upvotes_before": before,
        "upvotes_after": before + 1,
    })))
}

#[derive(Deserialize)]
pub struct UpvoteByContentRequest {
    pub query: String,
    /// Minimum cosine similarity (0-1, default 0.7) required for the top match.
    /// 404 returned if nothing clears this bar.
    pub min_score: Option<f32>,
}

pub async fn timeline(
    State(state): State<Arc<AppState>>,
    Query(request): Query<crate::engine::timeline::TimelineRequest>,
) -> Result<Json<crate::engine::timeline::TimelineResponse>, ApiError> {
    Ok(Json(state.engine.timeline_request(request).await?))
}

#[cfg(test)]
mod ingest_response_tests {
    use super::*;
    use crate::engine::ingester::{IngestIssue, IngestReport, IssueOutcome, IssueReason};

    #[test]
    fn successful_ingest_keeps_compatible_fields() {
        let report = IngestReport {
            attempted: 2,
            stored: 2,
            chunks: 5,
            chunks_stored: 5,
            ..Default::default()
        };
        let body = ingest_response("/watch/docs", &report);

        assert_eq!(body["status"], "ingested");
        assert_eq!(body["path"], "/watch/docs");
        assert_eq!(body["attempted"], 2);
        assert_eq!(body["stored"], 2);
        assert_eq!(body["failed"], 0);
        assert_eq!(body["partial_files"], 0);
        assert_eq!(body["chunks"], 5);
        assert_eq!(body["chunks_stored"], 5);
        assert_eq!(body["issues"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn same_file_partial_ingest_is_not_reported_as_success() {
        // Reviewer reproduction at the receipt layer: one file, one chunk
        // stored, one failed. Must not render as status=ingested stored=1
        // failed=0.
        let mut report = IngestReport {
            attempted: 1,
            chunks: 2,
            root: "/watch/docs".into(),
            ..Default::default()
        };
        report.note_chunk_stored("/watch/docs/a.md");
        report.note_chunk_failed("/watch/docs/a.md");
        report.finalize_store();

        let body = ingest_response("/watch/docs/a.md", &report);
        assert_eq!(body["status"], "partial");
        assert_eq!(body["stored"], 0);
        assert_eq!(body["failed"], 1);
        assert_eq!(body["partial_files"], 1);
        assert_eq!(body["chunks"], 2);
        assert_eq!(body["chunks_stored"], 1);
        assert_eq!(body["issues"][0]["path"], "a.md");
        assert_eq!(body["issues"][0]["reason"], "store_failed");
    }

    #[test]
    fn partial_ingest_reports_sanitized_issues_only() {
        let mut report = IngestReport {
            attempted: 3,
            stored: 2,
            failed: 1,
            base_failures: 1,
            chunks_stored: 4,
            root: "/watch/docs".into(),
            ..Default::default()
        };
        report.push_issue(IngestIssue {
            path: "sub/bad.md".into(),
            outcome: IssueOutcome::Failed,
            reason: IssueReason::InvalidUtf8,
        });
        let body = ingest_response("/watch/docs", &report);

        assert_eq!(body["status"], "partial");
        let issues = body["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0]["path"], "sub/bad.md");
        assert_eq!(issues[0]["outcome"], "failed");
        assert_eq!(issues[0]["reason"], "invalid_utf8");

        // The body must not carry raw error text, absolute paths or server detail.
        let rendered = body.to_string();
        assert!(!rendered.contains("No such file"), "{rendered}");
        assert!(!rendered.contains("Permission denied"), "{rendered}");
        assert!(!rendered.contains("os error"), "{rendered}");
        let issues_json = serde_json::to_string(issues).unwrap();
        assert!(
            !issues_json.contains("/watch"),
            "issue paths must be relative: {issues_json}"
        );
    }

    #[test]
    fn nothing_stored_with_failure_reports_failed() {
        let report = IngestReport {
            attempted: 1,
            failed: 1,
            base_failures: 1,
            ..Default::default()
        };
        assert_eq!(ingest_response("/tmp/x", &report)["status"], "failed");
    }

    #[test]
    fn nothing_to_ingest_reports_empty() {
        let report = IngestReport::default();
        assert_eq!(ingest_response("/tmp/x", &report)["status"], "empty");
    }
}
