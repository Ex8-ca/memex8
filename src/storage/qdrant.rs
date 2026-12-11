use qdrant_client::qdrant::{
    point_id::PointIdOptions, points_selector::PointsSelectorOneOf, vectors_output::VectorsOptions,
    Condition, CountPointsBuilder, CreateCollectionBuilder, CreateFieldIndexCollectionBuilder,
    DeletePayloadPointsBuilder, DeletePointsBuilder, Distance, FieldType, Filter, GetPointsBuilder,
    PointStruct, PointsIdsList, ScrollPointsBuilder, SearchPointsBuilder, SetPayloadPointsBuilder,
    UpsertPointsBuilder, VectorParamsBuilder,
};
use qdrant_client::Payload;
use qdrant_client::Qdrant;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[path = "consolidation.rs"]
mod consolidation;
#[path = "timeline.rs"]
mod timeline;
pub use consolidation::{content_hash, ConsolidationOperation, RecoveryError, UnconsolidateResult};

// ─── Data types ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryPoint {
    pub id: String,
    pub content: String,
    pub summary: Option<String>,
    pub source_file: Option<String>,
    pub realm_id: Option<String>,
    pub realm_name: String,
    pub importance: f32,
    pub upvotes: u32,
    pub tags: Vec<String>,
    pub ingested_at: String,
    pub last_accessed: String,
    pub access_count: u32,
    pub chunk_type: String,
    pub heading: Option<String>,
    pub source_hash: String,
    /// Direct sources of a consolidated summary. Empty for legacy points.
    #[serde(default)]
    pub consolidated_from: Vec<String>,
    #[serde(default)]
    pub derived_by: String,
    #[serde(default)]
    pub consolidated_at: Option<String>,
    #[serde(default)]
    pub no_consolidate_until: Option<String>,
    /// Content fingerprints of underlying evidence, retained after sources disappear.
    #[serde(default)]
    pub consolidated_evidence: Vec<String>,
    /// Dedup recovery protects a restored point from immediate removal.
    #[serde(default)]
    pub no_dedup_until: Option<String>,
    /// Journal IDs applied atomically with metadata; prevents retrying the merge.
    #[serde(default)]
    pub dedup_applied_operations: Vec<String>,
    /// Per-original-ID access contributions avoid counting shared ancestry twice.
    #[serde(default)]
    pub dedup_access_contributions: std::collections::BTreeMap<String, u32>,
    /// IDs of semantically associated memories.
    #[serde(default)]
    pub related_memory_ids: Vec<String>,
    /// Cosine similarity strengths for each related memory (same order as related_memory_ids).
    #[serde(default)]
    pub association_strengths: Vec<f32>,
    /// Reaction score inferred from engagement patterns (-1.0 to 1.0).
    /// Positive = engaged/positive, Negative = disengaged/negative.
    #[serde(default)]
    pub reaction_score: f32,
    /// Emotional valence: how positive/negative the memory feels (-1.0 very negative to 1.0 very positive).
    /// Independent of engagement (reaction_score): a memory can be positive-valence but low-engagement.
    #[serde(default)]
    pub emotional_valence: f32,
    /// Emotional intensity: how strongly the memory is felt (0.0 neutral/passive to 1.0 vivid).
    #[serde(default)]
    pub emotional_intensity: f32,
    /// Categorical affect labels (e.g., "warmth", "curiosity", "tension", "joy", "grief").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affect_tags: Vec<String>,
    /// How much this memory matters to the relationship/bond (0.0 incidental to 1.0 core).
    #[serde(default)]
    pub relational_weight: f32,
    /// The agent's own reported interior state at capture time (uncertainty, pull, redirect).
    #[serde(default)]
    pub interior_state: Option<String>,
    /// Topic cluster IDs this memory belongs to (from Phase 10 clustering).
    #[serde(default)]
    pub topic_clusters: Vec<String>,
    /// Bit width the memory was quantized at (0.0 = unquantized / full precision).
    #[serde(default)]
    pub quantized_bit_width: f32,
    /// ISO-8601 timestamp of last verification sweep. None = never verified.
    #[serde(default)]
    pub last_verified: Option<String>,
    /// Verifier's confidence the claim is still true, 0.0–1.0. None = unverified.
    #[serde(default)]
    pub verification_confidence: Option<f32>,
    /// "unverified" | "verified" | "stale" | "contradicted" | "certified"
    #[serde(default)]
    pub verification_status: String,
    #[serde(default)]
    pub certified_at: Option<String>,
    /// Caller-supplied attribution, not an authenticated user identity.
    #[serde(default)]
    pub certified_by: Option<String>,
    #[serde(default)]
    pub certification_note: Option<String>,
    /// Semantic memory type for per-type Weibull decay (preference, fact, event, etc.).
    /// Empty string = legacy memory, treated as "general" in decay.
    #[serde(default)]
    pub memory_type: String,
    /// Visibility for cross-agent sharing via Hermes-A2A.
    /// "private" (default) = never leaves memex8.
    /// "public" = eligible for A2A sharing, gated by the central allowlist.
    /// Empty string = legacy memory, treated as "private".
    #[serde(default)]
    pub visibility: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_refs: Vec<crate::storage::evidence::EvidenceRef>,
}

impl MemoryPoint {
    pub fn is_certified(&self) -> bool {
        self.verification_status == "certified"
    }
}

#[derive(Debug)]
pub struct CertifiedMemoryError;

impl std::fmt::Display for CertifiedMemoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Memory is certified; revoke certification before replacing its content"
        )
    }
}
impl std::error::Error for CertifiedMemoryError {}

/// Memory with its embedding vector (internal use only, not serialized).
#[derive(Debug, Clone)]
pub struct MemoryPointWithVector {
    pub memory: MemoryPoint,
    pub vector: Option<Vec<f32>>,
}

/// Memory with vector — the public API for slumber compression.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MemoryWithVector {
    #[serde(flatten)]
    pub memory: MemoryPoint,
    pub vector: Vec<f32>,
}

/// Typed provenance options prevent accidental overwrites of core payload fields.
pub struct ConsolidationMetadata {
    pub source_ids: Vec<String>,
    pub source_fingerprint: String,
    pub visibility: String,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RealmPoint {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub centroid: Vec<f32>,
    pub memory_count: u32,
    pub is_user_pinned: bool,
}

#[derive(Debug, Clone)]
pub struct SearchResult {
    pub id: String,
    pub score: f32,
    pub payload: MemoryPoint,
}

/// Counts of memories by verification status (Phase A — memory verification).
/// Returned by `GET /api/v1/memories/verification-summary` and embedded in the
/// slumber report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VerificationStatusCounts {
    #[serde(default)]
    pub certified: u64,
    pub verified: u64,
    pub stale: u64,
    pub contradicted: u64,
    pub unverified: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionStats {
    pub vector_count: u64,
    pub size_bytes: u64,
}

/// A detected knowledge gap stored in Qdrant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GapPoint {
    pub id: String,
    pub vector: Vec<f32>,
    pub gap_type: String, // "MissingPrerequisite", "TemporalNext", "UndiscoveredTopic"
    pub status: String,   // "open", "resolved", "dismissed"
    pub cluster_id: String, // which topic cluster this gap belongs to
    pub suggested_topic: String, // human-readable suggested topic to explore
    pub description: String, // detailed explanation of the gap
    pub related_memory_ids: Vec<String>,
    pub suggested_search_queries: Vec<String>,
    pub importance: f32,
    pub created_at: String,
}

/// A graph edge stored in Qdrant — represents a relationship between two memories.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from_memory_id: String,
    pub to_memory_id: String,
    pub relation_type: String, // "co_occurs", "similar", "references"
    pub weight: f32,
}

// ─── Store ────────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct QdrantStore {
    client: Qdrant,
    /// Serialize certification with content replacement and local maintenance.
    /// Readers take the shared side; short maintenance writers take the
    /// exclusive side (after `maintenance_writer`) so a response is never built
    /// from a memory an erasure is removing.
    certification_gate: Arc<super::gate::MaintenanceGate>,
    /// Serializes maintenance writers with each other. Readers never take it.
    /// Slumber holds only this lock for its whole run, so it excludes
    /// certification, edits, deletes, undo and backups without stalling every
    /// API read for the duration of the run (slumber refuses to run when
    /// evidence is present, so it never needs the reader-facing exclusion).
    /// Lock order: `maintenance_writer` before `certification_gate`.
    maintenance_writer: Arc<tokio::sync::Mutex<()>>,
}

/// Exclusive access for a short maintenance write: the writer lock (other
/// maintenance writers, including slumber) plus the reader-facing gate.
/// Fields drop in declaration order, releasing readers first.
pub struct MaintenanceGuard<'a> {
    _gate: tokio::sync::RwLockWriteGuard<'a, ()>,
    _writer: tokio::sync::MutexGuard<'a, ()>,
}

const MEMORIES: &str = "memories";
const REALMS: &str = "realms";
// QUANTIZED collection removed — TurboVec handles vector compression
const GAPS: &str = "gaps";
const GRAPHS: &str = "graph_edges";

/// Helper: convert PointId to String.
fn point_id_to_string(id: Option<&qdrant_client::qdrant::PointId>) -> String {
    match id {
        Some(pid) => match &pid.point_id_options {
            Some(PointIdOptions::Num(n)) => n.to_string(),
            Some(PointIdOptions::Uuid(s)) => s.clone(),
            None => String::new(),
        },
        None => String::new(),
    }
}

/// Extract dense vector from a RetrievedPoint.
#[allow(deprecated)]
fn extract_vector(point: &qdrant_client::qdrant::RetrievedPoint) -> Option<Vec<f32>> {
    point.vectors.as_ref().and_then(|v| {
        v.vectors_options.as_ref().and_then(|opts| match opts {
            VectorsOptions::Vector(vec_out) => {
                // Try the newer vector field first, fall back to deprecated data
                vec_out
                    .vector
                    .as_ref()
                    .and_then(|v| match v {
                        qdrant_client::qdrant::vector_output::Vector::Dense(d) => {
                            Some(d.data.iter().map(|x| *x as f32).collect())
                        }
                        qdrant_client::qdrant::vector_output::Vector::Sparse(_s) => None,
                        qdrant_client::qdrant::vector_output::Vector::MultiDense(_m) => None,
                    })
                    .or_else(|| {
                        // Fallback to deprecated data field
                        if !vec_out.data.is_empty() {
                            Some(vec_out.data.iter().map(|x| *x as f32).collect())
                        } else {
                            None
                        }
                    })
            }
            VectorsOptions::Vectors(named) => {
                // Get first named vector
                named.vectors.values().next().and_then(|v| {
                    v.vector.as_ref().and_then(|v| match v {
                        qdrant_client::qdrant::vector_output::Vector::Dense(d) => {
                            Some(d.data.iter().map(|x| *x as f32).collect())
                        }
                        qdrant_client::qdrant::vector_output::Vector::Sparse(_s) => None,
                        qdrant_client::qdrant::vector_output::Vector::MultiDense(_m) => None,
                    })
                })
            }
        })
    })
}

/// Helper: convert a raw HashMap<String, Value> to serde_json map.
fn map_to_json(
    raw: &std::collections::HashMap<String, qdrant_client::qdrant::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    let payload = Payload::from(raw.clone());
    let json_val: serde_json::Value = payload.into();
    match json_val {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    }
}

fn map_str(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<String> {
    map.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}

fn map_f32(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> f32 {
    map.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32
}

fn map_u32(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> u32 {
    map.get(key).and_then(|v| v.as_u64()).unwrap_or(0) as u32
}

fn map_bool(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> bool {
    map.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn map_tags(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> Vec<String> {
    map.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn map_str_vec(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> Vec<String> {
    map.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn map_f32_vec(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> Vec<f32> {
    map.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_f64())
                .map(|f| f as f32)
                .collect()
        })
        .unwrap_or_default()
}

fn graph_edge_from_payload(map: &serde_json::Map<String, serde_json::Value>) -> Option<GraphEdge> {
    let from = map_str(map, "from_memory_id")?;
    let to = map_str(map, "to_memory_id")?;
    let relation = map_str(map, "relation_type").unwrap_or_default();
    let weight = map_f32(map, "weight");
    Some(GraphEdge {
        from_memory_id: from,
        to_memory_id: to,
        relation_type: relation,
        weight,
    })
}

// ─── MemoryPoint helpers ──────────────────────────────────────────────────────

fn memory_to_payload(mem: &MemoryPoint) -> Payload {
    let json = serde_json::json!({
        "content": mem.content,
        "summary": mem.summary,
        "source_file": mem.source_file,
        "realm_id": mem.realm_id,
        "realm_name": mem.realm_name,
        "importance": mem.importance,
        "upvotes": mem.upvotes,
        "tags": mem.tags,
        "ingested_at": mem.ingested_at,
        "last_accessed": mem.last_accessed,
        "access_count": mem.access_count,
        "chunk_type": mem.chunk_type,
        "heading": mem.heading,
        "source_hash": mem.source_hash,
        "consolidated_from": mem.consolidated_from,
        "derived_by": mem.derived_by,
        "consolidated_at": mem.consolidated_at,
        "no_consolidate_until": mem.no_consolidate_until,
        "consolidated_evidence": mem.consolidated_evidence,
        "no_dedup_until": mem.no_dedup_until,
        "dedup_applied_operations": mem.dedup_applied_operations,
        "dedup_access_contributions": mem.dedup_access_contributions,
        "related_memory_ids": mem.related_memory_ids,
        "association_strengths": mem.association_strengths,
        "reaction_score": mem.reaction_score,
        "emotional_valence": mem.emotional_valence,
        "emotional_intensity": mem.emotional_intensity,
        "affect_tags": mem.affect_tags,
        "relational_weight": mem.relational_weight,
        "interior_state": mem.interior_state,
        "topic_clusters": mem.topic_clusters,
        "quantized_bit_width": mem.quantized_bit_width,
        "last_verified": mem.last_verified,
        "verification_confidence": mem.verification_confidence,
        "verification_status": mem.verification_status,
        "certified_at": mem.certified_at,
        "certified_by": mem.certified_by,
        "certification_note": mem.certification_note,
        "memory_type": mem.memory_type,
        "visibility": mem.visibility,
        "evidence_refs": mem.evidence_refs,
    });
    Payload::try_from(json).unwrap_or_default()
}

/// Normalize a caller-supplied visibility value.
///
/// Accepts: "private", "public". Case-insensitive. Unknown / empty
/// values fall back to "private" so a malformed caller can never
/// accidentally mark a memory shareable.
/// Payload key used by the storage write check; never part of a memory.
pub const WRITE_PROBE_KEY: &str = "memex8_write_probe";

/// Error for a write Qdrant accepted but did not apply.
#[derive(Debug)]
pub struct IgnoredWriteError(pub String);

impl std::fmt::Display for IgnoredWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Qdrant accepted the write to memory {} but it still reads back unchanged; \
             the point is ignoring updates (run `memex8 doctor`)",
            self.0
        )
    }
}

impl std::error::Error for IgnoredWriteError {}

/// Confirm a replaced memory reads back with the content and verification
/// status that were written.
pub fn ensure_replacement_applied(
    written: &MemoryPoint,
    stored: Option<&MemoryPoint>,
) -> anyhow::Result<()> {
    match stored {
        Some(s)
            if s.content == written.content
                && s.verification_status == written.verification_status =>
        {
            Ok(())
        }
        _ => Err(IgnoredWriteError(written.id.clone()).into()),
    }
}

pub fn normalize_visibility(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "public" => "public",
        _ => "private",
    }
}

fn memory_from_payload(id: &str, map: &serde_json::Map<String, serde_json::Value>) -> MemoryPoint {
    MemoryPoint {
        id: id.to_string(),
        content: map_str(map, "content").unwrap_or_default(),
        summary: map_str(map, "summary"),
        source_file: map_str(map, "source_file"),
        realm_id: map_str(map, "realm_id"),
        realm_name: map_str(map, "realm_name").unwrap_or_default(),
        importance: map_f32(map, "importance"),
        upvotes: map_u32(map, "upvotes"),
        tags: map_tags(map, "tags"),
        ingested_at: map_str(map, "ingested_at").unwrap_or_default(),
        last_accessed: map_str(map, "last_accessed").unwrap_or_default(),
        access_count: map_u32(map, "access_count"),
        chunk_type: map_str(map, "chunk_type").unwrap_or_default(),
        heading: map_str(map, "heading"),
        source_hash: map_str(map, "source_hash").unwrap_or_default(),
        consolidated_from: map_str_vec(map, "consolidated_from"),
        derived_by: map_str(map, "derived_by").unwrap_or_default(),
        consolidated_at: map_str(map, "consolidated_at"),
        no_consolidate_until: map_str(map, "no_consolidate_until"),
        consolidated_evidence: map_str_vec(map, "consolidated_evidence"),
        no_dedup_until: map_str(map, "no_dedup_until"),
        dedup_applied_operations: map_str_vec(map, "dedup_applied_operations"),
        dedup_access_contributions: map
            .get("dedup_access_contributions")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        related_memory_ids: map_str_vec(map, "related_memory_ids"),
        association_strengths: map_f32_vec(map, "association_strengths"),
        reaction_score: map_f32(map, "reaction_score"),
        emotional_valence: map_f32(map, "emotional_valence"),
        emotional_intensity: map_f32(map, "emotional_intensity"),
        affect_tags: map_str_vec(map, "affect_tags"),
        relational_weight: map_f32(map, "relational_weight"),
        interior_state: map_str(map, "interior_state"),
        topic_clusters: map_str_vec(map, "topic_clusters"),
        quantized_bit_width: map_f32(map, "quantized_bit_width"),
        last_verified: map_str(map, "last_verified"),
        verification_confidence: map
            .get("verification_confidence")
            .and_then(|v| v.as_f64())
            .map(|v| v as f32),
        verification_status: map_str(map, "verification_status")
            .unwrap_or_else(|| "unverified".to_string()),
        certified_at: map_str(map, "certified_at"),
        certified_by: map_str(map, "certified_by"),
        certification_note: map_str(map, "certification_note"),
        memory_type: map_str(map, "memory_type").unwrap_or_default(),
        evidence_refs: map
            .get("evidence_refs")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        // Empty/missing visibility defaults to "private" so legacy
        // memories never accidentally become shareable on upgrade.
        visibility: map_str(map, "visibility")
            .map(|v| {
                if v.is_empty() {
                    "private".to_string()
                } else {
                    v
                }
            })
            .unwrap_or_else(|| "private".to_string()),
    }
}

// ─── RealmPoint helpers ───────────────────────────────────────────────────────

fn realm_to_payload(realm: &RealmPoint) -> Payload {
    let centroid_arr: Vec<serde_json::Value> = realm
        .centroid
        .iter()
        .map(|v| serde_json::json!(v))
        .collect();
    let json = serde_json::json!({
        "name": realm.name,
        "description": realm.description,
        "memory_count": realm.memory_count,
        "is_user_pinned": realm.is_user_pinned,
        "centroid": centroid_arr,
    });
    Payload::try_from(json).unwrap_or_default()
}

fn realm_from_payload(
    id: &str,
    map: &serde_json::Map<String, serde_json::Value>,
) -> Option<RealmPoint> {
    let name = map_str(map, "name")?;
    let centroid = map
        .get("centroid")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_f64())
                .map(|v| v as f32)
                .collect()
        })
        .unwrap_or_default();
    Some(RealmPoint {
        id: id.to_string(),
        name,
        description: map_str(map, "description"),
        memory_count: map_u32(map, "memory_count"),
        is_user_pinned: map_bool(map, "is_user_pinned"),
        centroid,
    })
}

// ─── QdrantStore implementation ───────────────────────────────────────────────

impl QdrantStore {
    pub async fn new(url: &str) -> anyhow::Result<Self> {
        tracing::info!("Connecting to Qdrant at {}", url);
        // Skip the client/server major-version compatibility check at
        // boot. qdrant-client 1.17 emits a loud
        // "Client version X is not compatible with server version Y"
        // warning whenever the server minor version differs by 1+ from
        // the client's — the binary continues and operates normally,
        // so the warning just reads as a startup error to first-time
        // users. Pairs with `qdrant/qdrant:latest` in docker-compose,
        // which moves independently of the Rust client crate.
        // See issue #14.
        let client = Qdrant::from_url(url).skip_compatibility_check().build()?;
        Ok(Self {
            client,
            certification_gate: Arc::new(super::gate::MaintenanceGate::new()),
            maintenance_writer: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    pub async fn ensure_collections(&self, dimensions: u32) -> anyhow::Result<()> {
        tracing::info!(
            "Ensuring Qdrant collections exist ({} dimensions)...",
            dimensions
        );
        let dims = dimensions as u64;

        // ── memories ──
        if !self.client.collection_exists(MEMORIES).await? {
            tracing::info!("Creating {} collection", MEMORIES);
            self.client
                .create_collection(
                    CreateCollectionBuilder::new(MEMORIES)
                        .vectors_config(VectorParamsBuilder::new(dims, Distance::Cosine))
                        .on_disk_payload(true),
                )
                .await?;

            for (field, schema) in &[
                ("realm_name", FieldType::Keyword),
                ("tags", FieldType::Keyword),
                ("chunk_type", FieldType::Keyword),
                ("importance", FieldType::Float),
                ("visibility", FieldType::Keyword),
            ] {
                self.client
                    .create_field_index(CreateFieldIndexCollectionBuilder::new(
                        MEMORIES, *field, *schema,
                    ))
                    .await?;
            }
            tracing::info!("  + indexes created for {}", MEMORIES);
        }

        // Idempotent visibility backfill — stamps "private" on every
        // legacy memory that doesn't have the field. Safe to call on
        // every startup; no-op once the migration has run.
        self.backfill_visibility().await?;

        // Also install the index for existing collections; creation is idempotent.
        // `source_hash` backs idempotent webhook ingestion (exact-content lookup).
        for field in [
            "verification_status",
            "related_memory_ids",
            "source_hash",
            "memory_type",
        ] {
            self.client
                .create_field_index(
                    CreateFieldIndexCollectionBuilder::new(MEMORIES, field, FieldType::Keyword)
                        .wait(true),
                )
                .await?;
        }

        self.client
            .create_field_index(
                CreateFieldIndexCollectionBuilder::new(
                    MEMORIES,
                    "ingested_at",
                    FieldType::Datetime,
                )
                .wait(true),
            )
            .await?;

        self.ensure_consolidation_archive().await?;

        // ── realms ──
        if !self.client.collection_exists(REALMS).await? {
            tracing::info!("Creating {} collection", REALMS);
            self.client
                .create_collection(
                    CreateCollectionBuilder::new(REALMS)
                        .vectors_config(VectorParamsBuilder::new(
                            dimensions as u64,
                            Distance::Cosine,
                        ))
                        .on_disk_payload(true),
                )
                .await?;
            self.client
                .create_field_index(CreateFieldIndexCollectionBuilder::new(
                    REALMS,
                    "name",
                    FieldType::Keyword,
                ))
                .await?;
        }

        // ── gaps ──
        if !self.client.collection_exists(GAPS).await? {
            tracing::info!("Creating {} collection", GAPS);
            self.client
                .create_collection(
                    CreateCollectionBuilder::new(GAPS)
                        .vectors_config(VectorParamsBuilder::new(dims, Distance::Cosine))
                        .on_disk_payload(true),
                )
                .await?;
            // Index gap fields for filtering
            for (field, schema) in &[
                ("gap_type", FieldType::Keyword),
                ("status", FieldType::Keyword),
                ("cluster_id", FieldType::Keyword),
            ] {
                self.client
                    .create_field_index(CreateFieldIndexCollectionBuilder::new(
                        GAPS, *field, *schema,
                    ))
                    .await?;
            }
            tracing::info!("  + indexes created for {}", GAPS);
        }

        // ── graph_edges ──
        if !self.client.collection_exists(GRAPHS).await? {
            tracing::info!("Creating {} collection", GRAPHS);
            self.client
                .create_collection(
                    CreateCollectionBuilder::new(GRAPHS)
                        .vectors_config(VectorParamsBuilder::new(dims, Distance::Cosine))
                        .on_disk_payload(true),
                )
                .await?;
            // Index edge fields for filtering
            for (field, schema) in &[
                ("from_memory_id", FieldType::Keyword),
                ("to_memory_id", FieldType::Keyword),
                ("relation_type", FieldType::Keyword),
            ] {
                self.client
                    .create_field_index(CreateFieldIndexCollectionBuilder::new(
                        GRAPHS, *field, *schema,
                    ))
                    .await?;
            }
            tracing::info!("  + indexes created for {}", GRAPHS);
        }

        Ok(())
    }

    // ── memories CRUD ─────────────────────────────────────────────────────────

    pub async fn store_memory(
        &self,
        id: &str,
        vector: &[f32],
        content: &str,
        heading: Option<&str>,
        source_file: Option<&str>,
        realm_id: &str,
        realm_name: &str,
        source_hash: &str,
        chunk_type: &str,
        memory_type: &str,
        reaction_score: f32,
        visibility: &str,
    ) -> anyhow::Result<()> {
        self.store_memory_with_tags(
            id,
            vector,
            content,
            heading,
            source_file,
            realm_id,
            realm_name,
            source_hash,
            chunk_type,
            memory_type,
            reaction_score,
            0.0,
            0.0,
            &[],
            0.0,
            None,
            visibility,
            &[],
            false,
        )
        .await
    }

    pub async fn store_memory_with_tags(
        &self,
        id: &str,
        vector: &[f32],
        content: &str,
        heading: Option<&str>,
        source_file: Option<&str>,
        realm_id: &str,
        realm_name: &str,
        source_hash: &str,
        chunk_type: &str,
        memory_type: &str,
        reaction_score: f32,
        emotional_valence: f32,
        emotional_intensity: f32,
        affect_tags: &[String],
        relational_weight: f32,
        interior_state: Option<&str>,
        visibility: &str,
        tags: &[String],
        certified: bool,
    ) -> anyhow::Result<()> {
        let now = chrono::Utc::now().to_rfc3339();
        let mem = MemoryPoint {
            id: id.to_string(),
            content: content.to_string(),
            summary: None,
            source_file: source_file.map(|s| s.to_string()),
            realm_id: Some(realm_id.to_string()),
            realm_name: realm_name.to_string(),
            importance: 1.0,
            upvotes: 0,
            tags: tags.to_vec(),
            ingested_at: now.clone(),
            last_accessed: now.clone(),
            access_count: 0,
            chunk_type: chunk_type.to_string(),
            heading: heading.map(|s| s.to_string()),
            source_hash: source_hash.to_string(),
            consolidated_from: Vec::new(),
            derived_by: String::new(),
            consolidated_at: None,
            no_consolidate_until: None,
            consolidated_evidence: Vec::new(),
            no_dedup_until: None,
            dedup_applied_operations: Vec::new(),
            dedup_access_contributions: Default::default(),
            related_memory_ids: vec![],
            association_strengths: vec![],
            reaction_score,
            emotional_valence,
            emotional_intensity,
            affect_tags: affect_tags.to_vec(),
            relational_weight,
            interior_state: interior_state.map(|s| s.to_string()),
            topic_clusters: vec![],
            quantized_bit_width: 0.0,
            last_verified: None,
            verification_confidence: None,
            verification_status: if certified { "certified" } else { "unverified" }.to_string(),
            certified_at: certified.then_some(now),
            certified_by: None,
            certification_note: None,
            memory_type: memory_type.to_string(),
            visibility: normalize_visibility(visibility).to_string(),
            evidence_refs: vec![],
        };
        crate::engine::redaction::ensure_memory(&mem)?;
        let payload = memory_to_payload(&mem);
        let point = PointStruct::new(id.to_string(), vector.to_vec(), payload);

        self.client
            .upsert_points(UpsertPointsBuilder::new(MEMORIES, vec![point]).wait(true))
            .await?;
        Ok(())
    }

    /// Restore the serialized payload verbatim rather than resetting metadata.
    pub async fn restore_memory(&self, memory: &MemoryWithVector) -> anyhow::Result<()> {
        self.refuse_evidence_mutation(&memory.memory.id).await?;
        crate::engine::redaction::ensure_memory(&memory.memory)?;
        let point = PointStruct::new(
            memory.memory.id.clone(),
            memory.vector.clone(),
            memory_to_payload(&memory.memory),
        );
        self.client
            .upsert_points(UpsertPointsBuilder::new(MEMORIES, vec![point]).wait(true))
            .await?;
        Ok(())
    }

    pub async fn get_memory(&self, id: &str) -> anyhow::Result<Option<MemoryPoint>> {
        let resp = self
            .client
            .get_points(
                GetPointsBuilder::new(MEMORIES, vec![id.into()])
                    .with_payload(true)
                    .with_vectors(false),
            )
            .await?;

        if let Some(point) = resp.result.into_iter().next() {
            let pid = point_id_to_string(point.id.as_ref());
            let map = map_to_json(&point.payload);
            return Ok(Some(memory_from_payload(&pid, &map)));
        }
        Ok(None)
    }

    /// Fetch one Qdrant batch, then restore caller order (including repeated IDs).
    /// Malformed UUIDs are unavailable rather than turning a whole batch into an error.
    pub async fn get_memories(
        &self,
        ids: &[String],
    ) -> anyhow::Result<crate::engine::retrieval::BatchGetResult> {
        use crate::engine::retrieval::{validate_batch_ids, BatchGetResult};
        validate_batch_ids(ids).map_err(anyhow::Error::msg)?;
        let normalized: Vec<_> = ids
            .iter()
            .map(|id| uuid::Uuid::parse_str(id).ok().map(|id| id.to_string()))
            .collect();
        let unique: std::collections::BTreeSet<_> = normalized.iter().flatten().cloned().collect();
        let mut found = std::collections::HashMap::new();
        if !unique.is_empty() {
            let response = self
                .client
                .get_points(
                    GetPointsBuilder::new(
                        MEMORIES,
                        unique
                            .into_iter()
                            .map(Into::into)
                            .collect::<Vec<qdrant_client::qdrant::PointId>>(),
                    )
                    .with_payload(true)
                    .with_vectors(false),
                )
                .await?;
            for point in response.result {
                let id = point_id_to_string(point.id.as_ref());
                found.insert(
                    id.clone(),
                    memory_from_payload(&id, &map_to_json(&point.payload)),
                );
            }
        }
        let mut result = BatchGetResult {
            memories: Vec::new(),
            not_found: Vec::new(),
        };
        for (requested, normalized) in ids.iter().zip(normalized) {
            match normalized.and_then(|id| found.get(&id)) {
                Some(memory) => result.memories.push(memory.clone()),
                None => result.not_found.push(requested.clone()),
            }
        }
        Ok(result)
    }

    /// Evidence snapshots are immutable until coordinated erasure/revision exists.
    pub(crate) async fn refuse_evidence_mutation(&self, id: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.get_memory(id)
                .await?
                .is_none_or(|m| m.evidence_refs.is_empty()),
            "evidence-linked mutation unsupported"
        );
        Ok(())
    }

    /// Exclusive guard for local maintenance/content replacement: waits for
    /// any running slumber (or other maintenance writer), then for readers.
    pub async fn maintenance_guard(&self) -> MaintenanceGuard<'_> {
        let writer = self.maintenance_writer.lock().await;
        let gate = self.certification_gate.write().await;
        MaintenanceGuard {
            _gate: gate,
            _writer: writer,
        }
    }

    /// Slumber's guard: excludes every other maintenance writer for the whole
    /// run, but not readers, so searches and stats keep answering while it runs.
    pub async fn slumber_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.maintenance_writer.lock().await
    }
    pub async fn maintenance_read_guard(&self) -> super::gate::ReadPermit<'_> {
        self.certification_gate.read().await
    }

    /// Shared gate handle, for transport boundaries that must hold the read
    /// side through response construction.
    pub fn gate(&self) -> &super::gate::MaintenanceGate {
        &self.certification_gate
    }

    /// Run `future` under the maintenance read gate (re-entrant for nested reads).
    pub async fn read_gated<F: std::future::Future>(&self, future: F) -> F::Output {
        self.certification_gate.read_gated(future).await
    }

    pub async fn set_certification(
        &self,
        id: &str,
        revoke: bool,
        by: Option<&str>,
        note: Option<&str>,
    ) -> anyhow::Result<Option<MemoryPoint>> {
        self.refuse_evidence_mutation(id).await?;
        // Certification must stay serialized with slumber's archive/decay
        // writes, so it takes the writer lock as well as the gate.
        let _guard = self.maintenance_guard().await;
        let Some(mut memory) = self.get_memory(id).await? else {
            return Ok(None);
        };
        if revoke {
            // Repeated revocation must not reset an ordinary verification rating.
            if !memory.is_certified() {
                return Ok(Some(memory));
            }
            memory.verification_status = "unverified".into();
            memory.certified_at = None;
            memory.certified_by = None;
            memory.certification_note = None;
            memory.last_verified = None;
            memory.verification_confidence = None;
        } else {
            if !memory.is_certified() || memory.certified_at.is_none() {
                memory.certified_at = Some(chrono::Utc::now().to_rfc3339());
            }
            memory.verification_status = "certified".into();
            if let Some(by) = by {
                memory.certified_by = Some(crate::engine::redaction::text(by));
            }
            if let Some(note) = note {
                memory.certification_note = Some(crate::engine::redaction::text(note));
            }
        }
        let payload = serde_json::json!({
            "verification_status": memory.verification_status,
            "certified_at": memory.certified_at,
            "certified_by": memory.certified_by,
            "certification_note": memory.certification_note,
            "last_verified": memory.last_verified,
            "verification_confidence": memory.verification_confidence,
        })
        .try_into()?;
        self.update_memory_payload(id, payload).await?;
        Ok(Some(memory))
    }

    /// Automatic mutations recheck certification atomically at Qdrant, even if
    /// another client certified the memory after this maintenance pass read it.
    pub async fn update_unprotected_payload(
        &self,
        id: &str,
        payload: Payload,
    ) -> anyhow::Result<()> {
        self.refuse_evidence_mutation(id).await?;
        let value: serde_json::Value = payload.clone().into();
        crate::engine::redaction::ensure_clean(&value)?;
        if let Some(content) = value.get("content").and_then(|v| v.as_str()) {
            crate::engine::redaction::required(content)?;
        }

        let filter = Filter {
            must: vec![Condition::has_id([id.to_string()])],
            must_not: vec![Condition::matches(
                "verification_status",
                "certified".to_string(),
            )],
            ..Default::default()
        };
        self.client
            .set_payload(
                SetPayloadPointsBuilder::new(MEMORIES, payload)
                    .points_selector(PointsSelectorOneOf::Filter(filter))
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    pub async fn delete_unprotected_memory(&self, id: &str) -> anyhow::Result<()> {
        self.refuse_evidence_mutation(id).await?;
        let filter = Filter {
            must: vec![Condition::has_id([id.to_string()])],
            must_not: vec![Condition::matches(
                "verification_status",
                "certified".to_string(),
            )],
            ..Default::default()
        };
        self.client
            .delete_points(
                DeletePointsBuilder::new(MEMORIES)
                    .points(PointsSelectorOneOf::Filter(filter))
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    /// Import/edit a complete snapshot without discarding certification or provenance.
    /// Existing certified content requires explicit revocation before replacement.
    pub async fn replace_memory(&self, memory: &MemoryPoint, vector: &[f32]) -> anyhow::Result<()> {
        self.refuse_evidence_mutation(&memory.id).await?;
        crate::engine::redaction::ensure_memory(memory)?;
        if self
            .get_memory(&memory.id)
            .await?
            .is_some_and(|m| m.is_certified())
        {
            return Err(CertifiedMemoryError.into());
        }
        let mut memory = memory.clone();
        memory.visibility = normalize_visibility(&memory.visibility).to_string();
        let point = PointStruct::new(
            memory.id.clone(),
            vector.to_vec(),
            memory_to_payload(&memory),
        );
        self.client
            .upsert_points(UpsertPointsBuilder::new(MEMORIES, vec![point]).wait(true))
            .await?;
        // Qdrant can accept a write and still not apply it (see `write_check`),
        // so confirm the memory now reads back as written.
        ensure_replacement_applied(&memory, self.get_memory(&memory.id).await?.as_ref())
    }

    pub async fn set_memory_importance(&self, id: &str, importance: f32) -> anyhow::Result<()> {
        let payload: qdrant_client::Payload = serde_json::json!({
            "importance": importance,
        })
        .try_into()
        .unwrap_or_default();

        self.client
            .set_payload(
                SetPayloadPointsBuilder::new(MEMORIES, payload).points_selector(
                    PointsSelectorOneOf::Points(PointsIdsList {
                        ids: vec![id.into()],
                    }),
                ),
            )
            .await?;
        Ok(())
    }

    fn retrieval_filter(
        realm: Option<&str>,
        tags: Option<&[String]>,
        visibility: Option<&str>,
    ) -> Filter {
        let mut conditions = Vec::new();
        if let Some(realm) = realm {
            conditions.push(Condition::matches("realm_name", realm.to_string()));
        }
        for tag in tags.unwrap_or_default() {
            conditions.push(Condition::matches("tags", tag.clone()));
        }
        if let Some(visibility) = visibility {
            conditions.push(Condition::matches(
                "visibility",
                normalize_visibility(visibility).to_string(),
            ));
        }
        Filter::must(conditions)
    }

    pub async fn coverage_scores(
        &self,
        vector: &[f32],
        limit: usize,
        realm: Option<&str>,
        tags: Option<&[String]>,
        visibility: Option<&str>,
    ) -> anyhow::Result<Vec<f32>> {
        let result = self
            .client
            .search_points(
                SearchPointsBuilder::new(MEMORIES, vector, limit as u64)
                    .filter(Self::retrieval_filter(realm, tags, visibility))
                    .with_payload(false)
                    .with_vectors(false),
            )
            .await?;
        Ok(result.result.into_iter().map(|r| r.score).collect())
    }

    /// Memories whose `source_hash` equals `hash` (at most `limit`). The caller
    /// must still compare content: `edit_memory` rewrites content without
    /// touching `source_hash`, so a hash match alone is not identity.
    pub async fn memories_with_source_hash(
        &self,
        hash: &str,
        limit: u32,
    ) -> anyhow::Result<Vec<MemoryPoint>> {
        let resp = self
            .client
            .scroll(
                ScrollPointsBuilder::new(MEMORIES)
                    .limit(limit)
                    .with_payload(true)
                    .with_vectors(false)
                    .filter(Filter::must([Condition::matches(
                        "source_hash",
                        hash.to_string(),
                    )])),
            )
            .await?;
        Ok(resp
            .result
            .into_iter()
            .map(|point| {
                let pid = point_id_to_string(point.id.as_ref());
                memory_from_payload(&pid, &map_to_json(&point.payload))
            })
            .collect())
    }

    pub async fn has_matching_memory(
        &self,
        realm: &str,
        tags: Option<&[String]>,
        visibility: Option<&str>,
    ) -> anyhow::Result<bool> {
        let result = self
            .client
            .scroll(
                ScrollPointsBuilder::new(MEMORIES)
                    .limit(1)
                    .filter(Self::retrieval_filter(Some(realm), tags, visibility))
                    .with_payload(false)
                    .with_vectors(false),
            )
            .await?;
        Ok(!result.result.is_empty())
    }

    /// Cosine-score a given set of memory IDs against `vector`, applying the same
    /// realm/visibility filter as search. Missing or filtered-out IDs are simply
    /// absent. Used to give keyword-only candidates a real similarity score.
    /// Score memories of the given types against `vector` (best first), under
    /// the same realm/visibility retrieval filter as search. Used by person
    /// lookup to reach long-lived facts that rank below the dense candidates.
    pub async fn score_by_types(
        &self,
        vector: &[f32],
        types: &[&str],
        limit: usize,
        realm: Option<&str>,
        visibility: Option<&str>,
    ) -> anyhow::Result<Vec<SearchResult>> {
        if types.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut filter = Self::retrieval_filter(realm, None, visibility);
        filter.must.push(Condition::matches(
            "memory_type",
            types.iter().map(|t| t.to_string()).collect::<Vec<_>>(),
        ));
        let result = self
            .client
            .search_points(
                SearchPointsBuilder::new(MEMORIES, vector, limit as u64)
                    .filter(filter)
                    .with_payload(true)
                    .with_vectors(false),
            )
            .await?;
        Ok(result
            .result
            .into_iter()
            .map(|r| {
                let id = point_id_to_string(r.id.as_ref());
                SearchResult {
                    payload: memory_from_payload(&id, &map_to_json(&r.payload)),
                    id,
                    score: r.score,
                }
            })
            .collect())
    }

    pub async fn score_ids(
        &self,
        vector: &[f32],
        ids: &[String],
        realm: Option<&str>,
        visibility: Option<&str>,
    ) -> anyhow::Result<Vec<SearchResult>> {
        let point_ids: Vec<qdrant_client::qdrant::PointId> = ids
            .iter()
            .filter_map(|id| uuid::Uuid::parse_str(id).ok())
            .map(|u| u.to_string().into())
            .collect();
        if point_ids.is_empty() {
            return Ok(Vec::new());
        }
        let limit = point_ids.len() as u64;
        let mut filter = Self::retrieval_filter(realm, None, visibility);
        filter.must.push(Condition::has_id(point_ids));
        let result = self
            .client
            .search_points(
                SearchPointsBuilder::new(MEMORIES, vector, limit)
                    .filter(filter)
                    .with_payload(true)
                    .with_vectors(false),
            )
            .await?;
        Ok(result
            .result
            .into_iter()
            .map(|r| {
                let id = point_id_to_string(r.id.as_ref());
                SearchResult {
                    payload: memory_from_payload(&id, &map_to_json(&r.payload)),
                    id,
                    score: r.score,
                }
            })
            .collect())
    }

    pub async fn search_filtered(
        &self,
        vector: &[f32],
        limit: usize,
        min_score: f32,
        realm: Option<&str>,
        tags: Option<&[String]>,
        visibility: Option<&str>,
    ) -> anyhow::Result<Vec<SearchResult>> {
        let result = self
            .client
            .search_points(
                SearchPointsBuilder::new(MEMORIES, vector, limit as u64)
                    .filter(Self::retrieval_filter(realm, tags, visibility))
                    .with_payload(true)
                    .with_vectors(false),
            )
            .await?;
        Ok(result
            .result
            .into_iter()
            .filter(|r| r.score >= min_score)
            .map(|r| {
                let id = point_id_to_string(r.id.as_ref());
                SearchResult {
                    payload: memory_from_payload(&id, &map_to_json(&r.payload)),
                    id,
                    score: r.score,
                }
            })
            .collect())
    }

    pub async fn search(
        &self,
        query_vector: &[f32],
        limit: usize,
        min_score: f32,
        realm_filter: Option<&str>,
    ) -> anyhow::Result<Vec<SearchResult>> {
        let mut builder = SearchPointsBuilder::new(MEMORIES, query_vector, limit as u64)
            .with_payload(true)
            .with_vectors(false);

        if let Some(realm) = realm_filter {
            builder = builder.filter(Filter::must([Condition::matches(
                "realm_name",
                realm.to_string(),
            )]));
        }

        let resp = self.client.search_points(builder).await?;

        Ok(resp
            .result
            .into_iter()
            .filter(|r| r.score >= min_score)
            .filter_map(|r| {
                let pid = point_id_to_string(r.id.as_ref());
                let map = map_to_json(&r.payload);
                let mem = memory_from_payload(&pid, &map);
                Some(SearchResult {
                    id: mem.id.clone(),
                    score: r.score,
                    payload: mem,
                })
            })
            .collect())
    }

    pub async fn delete_memory(&self, id: &str) -> anyhow::Result<()> {
        self.refuse_evidence_mutation(id).await?;
        self.delete_projection_after_erasure_intent(id).await
    }

    /// Internal projection step; the engine must first persist an erasure intent.
    pub(crate) async fn delete_projection_after_erasure_intent(
        &self,
        id: &str,
    ) -> anyhow::Result<()> {
        self.client
            .delete_points(
                DeletePointsBuilder::new(MEMORIES)
                    .points(PointsIdsList {
                        ids: vec![id.into()],
                    })
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    /// Store a memory with a pre-computed vector (for consolidated summaries).
    /// `memory_type` controls Weibull decay — pass the most-stable type of
    /// the source memories so the summary doesn't decay after 7 days when
    /// the originals are long-lived (profile/preference/entity/etc).
    pub async fn store_memory_with_vector(
        &self,
        id: &str,
        content: &str,
        vector: &[f32],
        realm_id: Option<&str>,
        realm_name: Option<&str>,
        importance: f32,
        source_file: Option<&str>,
        memory_type: Option<&str>,
        metadata: &ConsolidationMetadata,
    ) -> anyhow::Result<()> {
        crate::engine::redaction::required(content)?;
        crate::engine::redaction::ensure_clean(&(content, realm_name, source_file, memory_type))?;
        let ingested_at = chrono::Utc::now().to_rfc3339();

        let payload: Payload = serde_json::json!({
            "content": content,
            "realm_id": realm_id,
            "realm_name": realm_name.unwrap_or("general"),
            "importance": importance,
            "upvotes": 0u32,
            "access_count": 0u32,
            "ingested_at": ingested_at,
            "last_accessed": ingested_at,
            "source_file": source_file.unwrap_or(""),
            "source_hash": metadata.source_fingerprint,
            "chunk_type": "consolidated",
            "consolidated_from": metadata.source_ids,
            "derived_by": "consolidation",
            "consolidated_at": ingested_at,
            "consolidated_evidence": metadata.evidence,
            "related_memory_ids": Vec::<String>::new(),
            "association_strengths": Vec::<f32>::new(),
            "reaction_score": 0.0f32,
            "emotional_valence": 0.0f32,
            "emotional_intensity": 0.0f32,
            "affect_tags": Vec::<String>::new(),
            "relational_weight": 0.0f32,
            "interior_state": Option::<String>::None,
            "topic_clusters": Vec::<String>::new(),
            "memory_type": memory_type.unwrap_or("general"),
            "visibility": normalize_visibility(&metadata.visibility),
        })
        .try_into()
        .unwrap_or_default();

        let point = PointStruct::new(id.to_string(), vector.to_vec(), payload);
        self.client
            .upsert_points(UpsertPointsBuilder::new(MEMORIES, vec![point]).wait(true))
            .await?;
        Ok(())
    }

    pub async fn update_upvotes(
        &self,
        id: &str,
        upvotes: u32,
        importance: f32,
    ) -> anyhow::Result<()> {
        let payload: Payload = serde_json::json!({
            "upvotes": upvotes,
            "importance": importance,
        })
        .try_into()
        .unwrap_or_default();

        self.client
            .set_payload(
                SetPayloadPointsBuilder::new(MEMORIES, payload)
                    .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                        ids: vec![id.into()],
                    }))
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    /// Touch a memory: increment access_count, update last_accessed, bump importance.
    /// This is the core of the "human memory" model — frequently recalled memories
    /// become stronger and more likely to surface in future searches.
    pub async fn track_access(&self, id: &str, importance_bump: f32) -> anyhow::Result<()> {
        let current = self.get_memory(id).await?;
        let (new_access_count, new_importance) = if let Some(mem) = current {
            let count = mem.access_count + 1;
            let importance = (mem.importance + importance_bump).min(1.0);
            (count, importance)
        } else {
            return Ok(());
        };

        let now = chrono::Utc::now().to_rfc3339();
        let payload: Payload = serde_json::json!({
            "last_accessed": now,
            "access_count": new_access_count,
            "importance": new_importance,
        })
        .try_into()
        .unwrap_or_default();

        self.client
            .set_payload(
                SetPayloadPointsBuilder::new(MEMORIES, payload)
                    .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                        ids: vec![id.into()],
                    }))
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    /// Touch multiple memories in a single batch (for search results).
    pub async fn track_access_batch(
        &self,
        ids: &[&str],
        importance_bump: f32,
    ) -> anyhow::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }

        let point_ids: Vec<qdrant_client::qdrant::PointId> =
            ids.iter().map(|id| (*id).into()).collect();
        let resp = self
            .client
            .get_points(
                GetPointsBuilder::new(MEMORIES, point_ids)
                    .with_payload(true)
                    .with_vectors(false),
            )
            .await?;

        let now = chrono::Utc::now().to_rfc3339();

        for point in resp.result {
            let pid = point_id_to_string(point.id.as_ref());
            let map = map_to_json(&point.payload);
            let mem = memory_from_payload(&pid, &map);

            let new_count = mem.access_count + 1;
            let new_importance = (mem.importance + importance_bump).min(1.0);

            let payload: Payload = serde_json::json!({
                "last_accessed": now,
                "access_count": new_count,
                "importance": new_importance,
            })
            .try_into()
            .unwrap_or_default();

            self.client
                .set_payload(
                    SetPayloadPointsBuilder::new(MEMORIES, payload)
                        .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                            ids: vec![pid.into()],
                        }))
                        .wait(false),
                )
                .await?;
        }

        Ok(())
    }

    pub async fn scroll_all_memories(&self) -> anyhow::Result<Vec<MemoryPoint>> {
        let results = self.scroll_memories_internal(false).await?;
        Ok(results.into_iter().map(|m| m.memory).collect())
    }

    /// Scroll all memories WITH a visibility filter (server-side).
    /// Used by the `GET /api/v1/memories?visibility=public` and the
    /// `/memories/public` discovery endpoint. Visibility values other
    /// than "private" / "public" are treated as "private" so legacy
    /// records cannot leak.
    pub async fn scroll_memories_by_visibility(
        &self,
        visibility: &str,
    ) -> anyhow::Result<Vec<MemoryPoint>> {
        let target = normalize_visibility(visibility);
        let mut memories = Vec::new();
        let mut offset: Option<String> = None;
        let filter = Filter::must([Condition::matches("visibility", target.to_string())]);

        loop {
            let mut builder = ScrollPointsBuilder::new(MEMORIES)
                .limit(500)
                .with_payload(true)
                .filter(filter.clone());
            if let Some(ref off) = offset {
                builder = builder.offset(off.clone());
            }

            let resp = self.client.scroll(builder).await?;
            for point in resp.result {
                let pid = point_id_to_string(point.id.as_ref());
                let map = map_to_json(&point.payload);
                memories.push(memory_from_payload(&pid, &map));
            }

            if resp.next_page_offset.is_none() {
                break;
            }
            offset = resp
                .next_page_offset
                .as_ref()
                .map(|p| point_id_to_string(Some(p)));
        }
        Ok(memories)
    }

    /// Backfill the `visibility` field on every existing memory that
    /// doesn't have it. Idempotent: memories already stamped are
    /// skipped. Called from `ensure_collections()` after index creation
    /// so an upgrade from a pre-visibility memex8 silently gets a safe
    /// default. Logs at info level for transparency.
    pub async fn backfill_visibility(&self) -> anyhow::Result<u64> {
        use std::collections::HashSet;
        let all = self.scroll_all_memories().await?;
        let mut updated: u64 = 0;
        let mut seen_ids: HashSet<String> = HashSet::new();
        for mem in &all {
            if !seen_ids.insert(mem.id.clone()) {
                continue; // defensive: scroll could theoretically re-emit
            }
            if mem.visibility.is_empty() {
                let payload: Payload = serde_json::json!({
                    "visibility": "private",
                })
                .try_into()
                .unwrap_or_default();
                self.client
                    .set_payload(
                        SetPayloadPointsBuilder::new(MEMORIES, payload)
                            .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                                ids: vec![mem.id.clone().into()],
                            }))
                            .wait(false),
                    )
                    .await?;
                updated += 1;
            }
        }
        if updated > 0 {
            tracing::info!(
                "🔒 backfill_visibility: stamped {} legacy memories as 'private'",
                updated
            );
        }
        Ok(updated)
    }

    /// Scroll all memories WITH their embedding vectors.
    /// Used by slumber for ScalarQuant compression.
    pub async fn scroll_all_memories_with_vectors(&self) -> anyhow::Result<Vec<MemoryWithVector>> {
        let raw = self.scroll_memories_internal(true).await?;
        Ok(raw
            .into_iter()
            .filter_map(|m| {
                m.vector.map(|v| MemoryWithVector {
                    memory: m.memory,
                    vector: v,
                })
            })
            .collect())
    }

    pub(crate) async fn scroll_memories_internal(
        &self,
        with_vectors: bool,
    ) -> anyhow::Result<Vec<MemoryPointWithVector>> {
        let mut memories = Vec::new();
        let mut offset: Option<String> = None;

        loop {
            let mut builder = ScrollPointsBuilder::new(MEMORIES)
                .limit(500)
                .with_payload(true);
            if with_vectors {
                builder = builder.with_vectors(true);
            }
            if let Some(ref off) = offset {
                builder = builder.offset(off.clone());
            }

            let resp = self.client.scroll(builder).await?;
            for point in resp.result {
                let pid = point_id_to_string(point.id.as_ref());
                let map = map_to_json(&point.payload);
                let vector = extract_vector(&point);

                memories.push(MemoryPointWithVector {
                    memory: memory_from_payload(&pid, &map),
                    vector,
                });
            }

            if resp.next_page_offset.is_none() {
                break;
            }
            offset = resp
                .next_page_offset
                .as_ref()
                .map(|p| point_id_to_string(Some(p)));
        }

        Ok(memories)
    }

    pub async fn count_memories(&self) -> anyhow::Result<u64> {
        let resp = self.client.count(CountPointsBuilder::new(MEMORIES)).await?;
        Ok(resp.result.map(|r| r.count as u64).unwrap_or(0))
    }

    /// Count memories by verification status. Cheap scroll over payloads
    /// (Qdrant has no group-by aggregate; the memories collection is small
    /// enough that a payload-only scroll is fine — same pattern as
    /// `get_tag_suggestions`).
    pub async fn count_by_verification_status(&self) -> anyhow::Result<VerificationStatusCounts> {
        let all = self.scroll_all_memories().await?;
        let mut counts = VerificationStatusCounts::default();
        for mem in &all {
            match mem.verification_status.as_str() {
                "certified" => counts.certified += 1,
                "verified" => counts.verified += 1,
                "stale" => counts.stale += 1,
                "contradicted" => counts.contradicted += 1,
                // "" (never stamped) and anything unexpected counts as unverified
                _ => counts.unverified += 1,
            }
        }
        Ok(counts)
    }

    pub async fn delete_by_realm(&self, realm_id: &str) -> anyhow::Result<()> {
        let filter = Filter::must([Condition::matches("realm_id", realm_id.to_string())]);
        self.client
            .delete_points(
                DeletePointsBuilder::new(MEMORIES)
                    .points(PointsSelectorOneOf::Filter(filter))
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    pub async fn search_by_tags(
        &self,
        query_vector: &[f32],
        tags: &[String],
        limit: usize,
    ) -> anyhow::Result<Vec<SearchResult>> {
        let filter = Filter::must(tags.iter().map(|t| Condition::matches("tags", t.clone())));

        let resp = self
            .client
            .search_points(
                SearchPointsBuilder::new(MEMORIES, query_vector, limit as u64)
                    .filter(filter)
                    .with_payload(true)
                    .with_vectors(false),
            )
            .await?;

        Ok(resp
            .result
            .into_iter()
            .filter_map(|r| {
                let pid = point_id_to_string(r.id.as_ref());
                let map = map_to_json(&r.payload);
                let mem = memory_from_payload(&pid, &map);
                Some(SearchResult {
                    id: mem.id.clone(),
                    score: r.score,
                    payload: mem,
                })
            })
            .collect())
    }

    /// Search for tag suggestions — returns the most common tags.
    pub async fn get_tag_suggestions(&self, limit: usize) -> anyhow::Result<Vec<(String, u32)>> {
        let all = self.scroll_all_memories().await?;
        let mut tag_counts: std::collections::HashMap<String, u32> =
            std::collections::HashMap::new();
        for mem in &all {
            for tag in &mem.tags {
                *tag_counts.entry(tag.clone()).or_insert(0) += 1;
            }
        }
        let mut tags: Vec<_> = tag_counts.into_iter().collect();
        tags.sort_by(|a, b| b.1.cmp(&a.1));
        tags.truncate(limit);
        Ok(tags)
    }

    // ── realms CRUD ───────────────────────────────────────────────────────────

    pub async fn list_realms(&self) -> anyhow::Result<Vec<RealmPoint>> {
        let mut realms = Vec::new();
        let mut offset: Option<String> = None;

        loop {
            let mut builder = ScrollPointsBuilder::new(REALMS)
                .limit(100)
                .with_payload(true);
            if let Some(ref off) = offset {
                builder = builder.offset(off.clone());
            }

            let resp = self.client.scroll(builder).await?;
            for point in resp.result {
                let pid = point_id_to_string(point.id.as_ref());
                let map = map_to_json(&point.payload);
                if let Some(realm) = realm_from_payload(&pid, &map) {
                    realms.push(realm);
                }
            }

            if resp.next_page_offset.is_none() {
                break;
            }
            offset = resp.next_page_offset.map(|p| point_id_to_string(Some(&p)));
        }

        Ok(realms)
    }

    pub async fn get_realm(&self, id: &str) -> anyhow::Result<Option<RealmPoint>> {
        let resp = self
            .client
            .get_points(
                GetPointsBuilder::new(REALMS, vec![id.into()])
                    .with_payload(true)
                    .with_vectors(false),
            )
            .await?;

        if let Some(point) = resp.result.into_iter().next() {
            let pid = point_id_to_string(point.id.as_ref());
            let map = map_to_json(&point.payload);
            return Ok(realm_from_payload(&pid, &map));
        }
        Ok(None)
    }

    pub async fn find_realm_by_name(&self, name: &str) -> anyhow::Result<Option<RealmPoint>> {
        let filter = Filter::must([Condition::matches("name", name.to_string())]);
        let resp = self
            .client
            .scroll(
                ScrollPointsBuilder::new(REALMS)
                    .filter(filter)
                    .limit(1)
                    .with_payload(true),
            )
            .await?;

        if let Some(point) = resp.result.into_iter().next() {
            let pid = point_id_to_string(point.id.as_ref());
            let map = map_to_json(&point.payload);
            return Ok(realm_from_payload(&pid, &map));
        }
        Ok(None)
    }

    pub async fn store_realm(
        &self,
        id: &str,
        centroid: &[f32],
        name: &str,
        description: Option<&str>,
        is_user_pinned: bool,
    ) -> anyhow::Result<()> {
        let count = self.count_memories_in_realm(id).await?;
        let realm = RealmPoint {
            id: id.to_string(),
            name: name.to_string(),
            description: description.map(|s| s.to_string()),
            memory_count: count,
            is_user_pinned,
            centroid: centroid.to_vec(),
        };

        if let Some(existing) = self.find_realm_by_name(name).await? {
            let centroid_arr: Vec<serde_json::Value> =
                centroid.iter().map(|v| serde_json::json!(v)).collect();
            let payload: Payload = serde_json::json!({
                "memory_count": count,
                "is_user_pinned": is_user_pinned,
                "centroid": centroid_arr,
            })
            .try_into()
            .unwrap_or_default();
            self.client
                .set_payload(
                    SetPayloadPointsBuilder::new(REALMS, payload)
                        .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                            ids: vec![existing.id.into()],
                        }))
                        .wait(true),
                )
                .await?;
            return Ok(());
        }

        let payload = realm_to_payload(&realm);
        let point = PointStruct::new(id.to_string(), centroid.to_vec(), payload);
        self.client
            .upsert_points(UpsertPointsBuilder::new(REALMS, vec![point]).wait(true))
            .await?;
        Ok(())
    }

    pub async fn delete_realm(&self, id: &str) -> anyhow::Result<()> {
        self.client
            .delete_points(
                DeletePointsBuilder::new(REALMS)
                    .points(PointsIdsList {
                        ids: vec![id.into()],
                    })
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    async fn count_memories_in_realm(&self, realm_id: &str) -> anyhow::Result<u32> {
        let filter = Filter::must([Condition::matches("realm_id", realm_id.to_string())]);
        let resp = self
            .client
            .count(CountPointsBuilder::new(MEMORIES).filter(filter))
            .await?;
        Ok(resp.result.map(|r| r.count).unwrap_or(0) as u32)
    }

    pub async fn update_realm_counts(&self) -> anyhow::Result<()> {
        let realms = self.list_realms().await?;
        for realm in realms {
            let count = self.count_memories_in_realm(&realm.id).await?;
            let payload: Payload = serde_json::json!({ "memory_count": count })
                .try_into()
                .unwrap_or_default();
            self.client
                .set_payload(
                    SetPayloadPointsBuilder::new(REALMS, payload)
                        .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                            ids: vec![realm.id.into()],
                        }))
                        .wait(true),
                )
                .await?;
        }
        Ok(())
    }

    /// Update the name of a realm.
    pub async fn update_realm_name(&self, id: &str, name: &str) -> anyhow::Result<()> {
        let payload: Payload = serde_json::json!({ "name": name })
            .try_into()
            .unwrap_or_default();
        self.client
            .set_payload(
                SetPayloadPointsBuilder::new(REALMS, payload)
                    .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                        ids: vec![id.into()],
                    }))
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    // ── stats ─────────────────────────────────────────────────────────────────

    pub async fn get_collection_stats(&self, collection: &str) -> anyhow::Result<CollectionStats> {
        let info = self.client.collection_info(collection).await?;
        let vectors_count = info
            .result
            .map(|r| r.points_count)
            .unwrap_or(Some(0))
            .unwrap_or(0);

        Ok(CollectionStats {
            vector_count: vectors_count,
            size_bytes: 0,
        })
    }

    pub fn clone_store(&self) -> Self {
        self.clone()
    }

    /// Update arbitrary payload fields on a memory point.
    /// Every memory ID, without payloads or vectors.
    pub async fn all_memory_ids(&self) -> anyhow::Result<Vec<String>> {
        let mut ids = Vec::new();
        let mut offset = None;
        loop {
            let mut builder = ScrollPointsBuilder::new(MEMORIES)
                .limit(1000)
                .with_payload(false)
                .with_vectors(false);
            if let Some(off) = offset.take() {
                builder = builder.offset(off);
            }
            let page = self.client.scroll(builder).await?;
            ids.extend(
                page.result
                    .iter()
                    .map(|p| point_id_to_string(p.id.as_ref())),
            );
            match page.next_page_offset {
                Some(next) => offset = Some(next),
                None => return Ok(ids),
            }
        }
    }

    /// Write a marker into a memory's payload and wait for Qdrant to answer.
    pub async fn set_write_probe(&self, id: &str, nonce: &str) -> anyhow::Result<()> {
        let payload: Payload = serde_json::json!({ WRITE_PROBE_KEY: nonce })
            .try_into()
            .unwrap_or_default();
        self.client
            .set_payload(
                SetPayloadPointsBuilder::new(MEMORIES, payload)
                    .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                        ids: vec![id.into()],
                    }))
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    pub async fn read_write_probe(&self, id: &str) -> anyhow::Result<Option<String>> {
        let resp = self
            .client
            .get_points(
                GetPointsBuilder::new(MEMORIES, vec![id.into()])
                    .with_payload(true)
                    .with_vectors(false),
            )
            .await?;
        Ok(resp.result.into_iter().next().and_then(|point| {
            map_to_json(&point.payload)
                .get(WRITE_PROBE_KEY)
                .and_then(|v| v.as_str())
                .map(str::to_string)
        }))
    }

    pub async fn clear_write_probe(&self, id: &str) -> anyhow::Result<()> {
        self.client
            .delete_payload(
                DeletePayloadPointsBuilder::new(MEMORIES, vec![WRITE_PROBE_KEY.to_string()])
                    .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                        ids: vec![id.into()],
                    }))
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    pub async fn update_memory_payload(&self, id: &str, payload: Payload) -> anyhow::Result<()> {
        self.refuse_evidence_mutation(id).await?;
        let value: serde_json::Value = payload.clone().into();
        crate::engine::redaction::ensure_clean(&value)?;
        if let Some(content) = value.get("content").and_then(|v| v.as_str()) {
            crate::engine::redaction::required(content)?;
        }

        self.client
            .set_payload(
                SetPayloadPointsBuilder::new(MEMORIES, payload)
                    .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                        ids: vec![id.into()],
                    }))
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    pub async fn count_realms(&self) -> anyhow::Result<u64> {
        let resp = self.client.count(CountPointsBuilder::new(REALMS)).await?;
        Ok(resp.result.map(|r| r.count as u64).unwrap_or(0))
    }

    /// Compute the mean vector (centroid) for all memories in a realm.
    pub async fn compute_realm_centroid(&self, realm_id: &str) -> anyhow::Result<Option<Vec<f32>>> {
        let all = self.scroll_all_memories_with_vectors().await?;
        let realm_memories: Vec<_> = all
            .into_iter()
            .filter(|m| m.memory.realm_id.as_deref() == Some(realm_id))
            .collect();

        if realm_memories.is_empty() {
            return Ok(None);
        }

        let dims = realm_memories[0].vector.len();
        let mut centroid = vec![0.0f32; dims];
        for mem in &realm_memories {
            for (i, &v) in mem.vector.iter().enumerate() {
                centroid[i] += v;
            }
        }
        for x in centroid.iter_mut() {
            *x /= realm_memories.len() as f32;
        }

        Ok(Some(centroid))
    }

    /// Recompute centroids for all realms and update their vectors.
    pub async fn recompute_all_realm_centroids(&self) -> anyhow::Result<usize> {
        let realms = self.list_realms().await?;
        let mut updated = 0;

        for realm in &realms {
            if let Some(centroid) = self.compute_realm_centroid(&realm.id).await? {
                // Update the realm's vector AND centroid payload in Qdrant
                let centroid_arr: Vec<serde_json::Value> =
                    centroid.iter().map(|v| serde_json::json!(v)).collect();
                let payload: Payload = serde_json::json!({
                    "name": realm.name,
                    "memory_count": realm.memory_count,
                    "is_user_pinned": realm.is_user_pinned,
                    "description": realm.description,
                    "centroid": centroid_arr,
                })
                .try_into()
                .unwrap_or_default();

                let point =
                    qdrant_client::qdrant::PointStruct::new(realm.id.clone(), centroid, payload);
                self.client
                    .upsert_points(UpsertPointsBuilder::new(REALMS, vec![point]).wait(true))
                    .await?;
                updated += 1;
            }
        }

        Ok(updated)
    }

    /// Update optimizer config for a collection (triggers background optimization).
    pub async fn update_collection_optimizer(
        &self,
        collection_name: &str,
        config: qdrant_client::qdrant::OptimizersConfigDiff,
    ) -> anyhow::Result<()> {
        self.client
            .update_collection(
                qdrant_client::qdrant::UpdateCollectionBuilder::new(collection_name.to_string())
                    .optimizers_config(config)
                    .build(),
            )
            .await?;
        Ok(())
    }

    /// Batch update payload on multiple memory points.
    /// Each entry is (point_id, payload) — updates are sent without wait (fire-and-forget).
    pub async fn batch_update_payload(
        &self,
        ids_and_payloads: &[(&str, Payload)],
    ) -> anyhow::Result<()> {
        if ids_and_payloads.is_empty() {
            return Ok(());
        }

        for (id, _) in ids_and_payloads {
            self.refuse_evidence_mutation(id).await?;
        }
        for (id, payload) in ids_and_payloads {
            self.client
                .set_payload(
                    SetPayloadPointsBuilder::new(MEMORIES, payload.clone())
                        .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                            ids: vec![(*id).into()],
                        }))
                        .wait(false),
                )
                .await?;
        }

        Ok(())
    }

    pub async fn batch_update_unprotected_payload(
        &self,
        ids_and_payloads: &[(&str, Payload)],
    ) -> anyhow::Result<()> {
        for (id, payload) in ids_and_payloads {
            self.update_unprotected_payload(id, payload.clone()).await?;
        }
        Ok(())
    }

    /// Find top-K nearest neighbors for a given memory by vector similarity.
    /// Returns vec of (memory_id, cosine_similarity).
    /// The memory_id itself is excluded from results.
    pub async fn find_similar(
        &self,
        memory_id: &str,
        top_k: usize,
    ) -> anyhow::Result<Vec<(String, f32)>> {
        // Get the vector for this memory
        let resp = self
            .client
            .get_points(
                GetPointsBuilder::new(MEMORIES, vec![memory_id.into()])
                    .with_payload(false)
                    .with_vectors(true),
            )
            .await?;

        let vector = resp
            .result
            .into_iter()
            .next()
            .and_then(|p| extract_vector(&p));

        let Some(vector) = vector else {
            return Ok(vec![]);
        };

        // Search for similar vectors (ask for top_k + 1 to account for self)
        let resp = self
            .client
            .search_points(
                SearchPointsBuilder::new(MEMORIES, vector.as_slice(), (top_k + 1) as u64)
                    .with_payload(false)
                    .with_vectors(false),
            )
            .await?;

        let results: Vec<(String, f32)> = resp
            .result
            .into_iter()
            .filter(|r| point_id_to_string(r.id.as_ref()) != memory_id)
            .map(|r| (point_id_to_string(r.id.as_ref()), r.score))
            .take(top_k)
            .collect();

        Ok(results)
    }

    // ── Gap Storage ─────────────────────────────────────────────────────────────

    /// Store a detected knowledge gap.
    pub async fn store_gap(&self, gap: &GapPoint) -> anyhow::Result<()> {
        let payload: qdrant_client::Payload = serde_json::json!({
            "gap_type": gap.gap_type,
            "status": gap.status,
            "cluster_id": gap.cluster_id,
            "suggested_topic": gap.suggested_topic,
            "description": gap.description,
            "related_memory_ids": gap.related_memory_ids,
            "suggested_search_queries": gap.suggested_search_queries,
            "importance": gap.importance,
            "created_at": gap.created_at,
        })
        .try_into()
        .unwrap_or_default();

        // Gaps don't need real vectors, but the collection is created with a
        // vector config, so a zero vector of the collection's dims keeps writes
        // working (an empty vec is rejected: "expected dim: N, got 0"). Same
        // approach as store_graph_edge.
        let info = self.client.collection_info(GAPS).await?;
        let dims = match info
            .result
            .and_then(|i| i.config)
            .and_then(|c| c.params)
            .and_then(|p| p.vectors_config)
            .and_then(|v| v.config)
        {
            Some(qdrant_client::qdrant::vectors_config::Config::Params(p)) => p.size as usize,
            _ => anyhow::bail!("unsupported gap vector configuration"),
        };
        let vector = vec![0.0f32; dims];

        self.client
            .upsert_points(UpsertPointsBuilder::new(
                GAPS,
                vec![PointStruct::new(gap.id.clone(), vector, payload)],
            ))
            .await?;
        Ok(())
    }

    /// List all gaps, optionally filtered by status.
    pub async fn list_gaps(&self, status: Option<&str>) -> anyhow::Result<Vec<GapPoint>> {
        let filter = match status {
            Some(s) => Filter::must([Condition::matches("status", s.to_string())]),
            None => Filter::must([]),
        };

        let resp = self
            .client
            .scroll(
                ScrollPointsBuilder::new(GAPS)
                    .with_payload(true)
                    .with_vectors(false)
                    .limit(100)
                    .filter(filter),
            )
            .await?;

        let gaps: Vec<GapPoint> = resp
            .result
            .into_iter()
            .filter_map(|p| {
                let map = map_to_json(&p.payload);
                Some(GapPoint {
                    id: point_id_to_string(p.id.as_ref()),
                    vector: vec![],
                    gap_type: map_str(&map, "gap_type").unwrap_or_default(),
                    status: map_str(&map, "status").unwrap_or_default(),
                    cluster_id: map_str(&map, "cluster_id").unwrap_or_default(),
                    suggested_topic: map_str(&map, "suggested_topic").unwrap_or_default(),
                    description: map_str(&map, "description").unwrap_or_default(),
                    related_memory_ids: map_tags(&map, "related_memory_ids"),
                    suggested_search_queries: map_tags(&map, "suggested_search_queries"),
                    importance: map_f32(&map, "importance"),
                    created_at: map_str(&map, "created_at").unwrap_or_default(),
                })
            })
            .collect();
        Ok(gaps)
    }

    /// Update gap status (resolve or dismiss).
    pub async fn update_gap_status(&self, gap_id: &str, status: &str) -> anyhow::Result<()> {
        let payload: qdrant_client::Payload = serde_json::json!({
            "status": status,
        })
        .try_into()
        .unwrap_or_default();

        self.client
            .set_payload(
                SetPayloadPointsBuilder::new(GAPS, payload)
                    .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                        ids: vec![gap_id.into()],
                    }))
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    /// Delete a gap.
    pub async fn delete_gap(&self, gap_id: &str) -> anyhow::Result<()> {
        let filter = Filter::must([Condition::matches("id", gap_id.to_string())]);
        self.client
            .delete_points(
                DeletePointsBuilder::new(GAPS).points(PointsSelectorOneOf::Filter(filter)),
            )
            .await?;
        Ok(())
    }

    // ── Graph Edge Storage ────────────────────────────────────────────────────

    /// Store a graph edge in the graph_edges collection.
    pub async fn store_graph_edge(&self, edge: &GraphEdge) -> anyhow::Result<()> {
        // Qdrant accepts UUID/u64 point IDs, not the former `edge:from:to` string.
        // A stable SHA-256-derived UUID retains directed-pair upsert semantics.
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(
            format!("edge:{}:{}", edge.from_memory_id, edge.to_memory_id).as_bytes(),
        );
        let point_id = uuid::Uuid::from_bytes(digest[..16].try_into()?).to_string();
        let info = self.client.collection_info(GRAPHS).await?;
        let dims = match info
            .result
            .and_then(|i| i.config)
            .and_then(|c| c.params)
            .and_then(|p| p.vectors_config)
            .and_then(|v| v.config)
        {
            Some(qdrant_client::qdrant::vectors_config::Config::Params(p)) => p.size as usize,
            _ => anyhow::bail!("unsupported graph vector configuration"),
        };
        let vector = vec![0.0f32; dims];
        let payload: qdrant_client::Payload = serde_json::json!({
            "from_memory_id": &edge.from_memory_id,
            "to_memory_id": &edge.to_memory_id,
            "relation_type": &edge.relation_type,
            "weight": edge.weight,
        })
        .try_into()
        .unwrap_or_default();

        self.client
            .upsert_points(
                UpsertPointsBuilder::new(GRAPHS, vec![PointStruct::new(point_id, vector, payload)])
                    .wait(true),
            )
            .await?;
        Ok(())
    }

    /// Get all graph edges for a specific memory.
    pub async fn get_graph_edges_for_memory(
        &self,
        memory_id: &str,
    ) -> anyhow::Result<Vec<GraphEdge>> {
        let filter = Filter::should([
            Condition::matches("from_memory_id", memory_id.to_string()),
            Condition::matches("to_memory_id", memory_id.to_string()),
        ]);

        let mut edges = Vec::new();
        let mut offset: Option<String> = None;

        loop {
            let mut builder = ScrollPointsBuilder::new(GRAPHS)
                .limit(500)
                .with_payload(true)
                .filter(filter.clone());
            if let Some(ref off) = offset {
                builder = builder.offset(off.clone());
            }

            let resp = self.client.scroll(builder).await?;
            for point in resp.result {
                let map = map_to_json(&point.payload);
                if let Some(edge) = graph_edge_from_payload(&map) {
                    edges.push(edge);
                }
            }

            if resp.next_page_offset.is_none() {
                break;
            }
            offset = resp
                .next_page_offset
                .as_ref()
                .map(|p| point_id_to_string(Some(p)));
        }

        Ok(edges)
    }

    /// Get all graph edges.
    pub async fn get_all_graph_edges(&self) -> anyhow::Result<Vec<GraphEdge>> {
        let mut edges = Vec::new();
        let mut offset: Option<String> = None;

        loop {
            let mut builder = ScrollPointsBuilder::new(GRAPHS)
                .limit(500)
                .with_payload(true);
            if let Some(ref off) = offset {
                builder = builder.offset(off.clone());
            }

            let resp = self.client.scroll(builder).await?;
            for point in resp.result {
                let map = map_to_json(&point.payload);
                if let Some(edge) = graph_edge_from_payload(&map) {
                    edges.push(edge);
                }
            }

            if resp.next_page_offset.is_none() {
                break;
            }
            offset = resp
                .next_page_offset
                .as_ref()
                .map(|p| point_id_to_string(Some(p)));
        }

        Ok(edges)
    }

    /// Delete all graph edges (for rebuilding).
    pub async fn delete_all_graph_edges(&self) -> anyhow::Result<()> {
        let mut point_ids = Vec::new();
        let mut offset: Option<String> = None;

        loop {
            let mut builder = ScrollPointsBuilder::new(GRAPHS).limit(500);
            if let Some(ref off) = offset {
                builder = builder.offset(off.clone());
            }

            let resp = self.client.scroll(builder).await?;
            for point in resp.result {
                if let Some(pid) = &point.id {
                    point_ids.push(pid.clone());
                }
            }

            if resp.next_page_offset.is_none() {
                break;
            }
            offset = resp
                .next_page_offset
                .as_ref()
                .map(|p| point_id_to_string(Some(p)));
        }

        if !point_ids.is_empty() {
            self.client
                .delete_points(
                    DeletePointsBuilder::new(GRAPHS)
                        .points(PointsIdsList { ids: point_ids })
                        .wait(true),
                )
                .await?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for visibility normalization and payload round-trips.
    //!
    //! These run without a live Qdrant — they exercise only the pure
    //! helper + the in-process payload serializer, so they're safe to
    //! run in CI and on a developer laptop with no docker-compose.
    use super::*;
    use serde_json::json;

    #[test]
    fn normalize_visibility_accepts_public() {
        assert_eq!(normalize_visibility("public"), "public");
        assert_eq!(normalize_visibility("PUBLIC"), "public");
        assert_eq!(normalize_visibility("  Public  "), "public");
    }

    #[test]
    fn normalize_visibility_defaults_private_on_unknown() {
        // Fail-closed: any unrecognized value becomes "private" so a
        // malformed caller can never accidentally mark a memory
        // shareable.
        assert_eq!(normalize_visibility("private"), "private");
        assert_eq!(normalize_visibility(""), "private");
        assert_eq!(normalize_visibility("public-all"), "private");
        assert_eq!(normalize_visibility("wat"), "private");
        assert_eq!(normalize_visibility("🦀"), "private");
    }

    #[test]
    fn memory_round_trip_preserves_visibility_tags_and_source() {
        let original = MemoryPoint {
            id: "test-1".into(),
            content: "hello".into(),
            summary: None,
            source_file: Some("codex:session-1".into()),
            realm_id: None,
            realm_name: "general".into(),
            importance: 1.0,
            upvotes: 0,
            tags: vec!["project:Ex8-ca/memex8".into(), "agent:codex".into()],
            ingested_at: "2026-01-01T00:00:00Z".into(),
            last_accessed: "2026-01-01T00:00:00Z".into(),
            access_count: 0,
            chunk_type: "manual".into(),
            heading: None,
            source_hash: "".into(),
            consolidated_from: vec!["source-a".into(), "source-b".into()],
            derived_by: "consolidation".into(),
            consolidated_at: Some("2026-11-08T00:00:00Z".into()),
            no_consolidate_until: Some("2026-12-08T00:00:00Z".into()),
            consolidated_evidence: vec!["evidence-fingerprint".into()],
            no_dedup_until: Some("2026-12-08T00:00:00Z".into()),
            dedup_applied_operations: vec!["operation-id".into()],
            dedup_access_contributions: [("source-a".into(), 4)].into(),
            related_memory_ids: vec![],
            association_strengths: vec![],
            reaction_score: 0.0,
            emotional_valence: 0.0,
            emotional_intensity: 0.0,
            affect_tags: vec![],
            relational_weight: 0.0,
            interior_state: None,
            topic_clusters: vec![],
            quantized_bit_width: 0.0,
            last_verified: None,
            verification_confidence: None,
            verification_status: "certified".into(),
            certified_at: Some("2026-11-08T00:00:00Z".into()),
            certified_by: Some("marc".into()),
            certification_note: Some("Confirmed".into()),
            memory_type: "general".into(),
            visibility: "public".into(),
            evidence_refs: vec![],
        };

        // payload -> JSON object -> payload value -> Map.
        // We don't talk to Qdrant in this test; we only verify that
        // memory_to_payload + memory_from_payload round-trip the new
        // visibility field through the same code path the engine uses.
        let payload = memory_to_payload(&original);
        let as_json: serde_json::Value = payload.into();
        let obj = as_json
            .as_object()
            .expect("payload should serialize to a JSON object");
        assert_eq!(obj.get("visibility"), Some(&json!("public")));

        let decoded = memory_from_payload("test-1", obj);
        assert_eq!(decoded.visibility, "public");
        assert_eq!(decoded.consolidated_from, original.consolidated_from);
        assert_eq!(decoded.derived_by, original.derived_by);
        assert_eq!(decoded.consolidated_at, original.consolidated_at);
        assert_eq!(decoded.no_consolidate_until, original.no_consolidate_until);
        assert_eq!(decoded.no_dedup_until, original.no_dedup_until);
        assert_eq!(
            decoded.dedup_applied_operations,
            original.dedup_applied_operations
        );
        assert_eq!(
            decoded.dedup_access_contributions,
            original.dedup_access_contributions
        );
        assert_eq!(
            decoded.consolidated_evidence,
            original.consolidated_evidence
        );
        assert!(decoded.is_certified());
        assert_eq!(decoded.certified_at, original.certified_at);
        assert_eq!(decoded.certified_by, original.certified_by);
        assert_eq!(decoded.certification_note, original.certification_note);
        assert_eq!(decoded.tags, original.tags);
        assert_eq!(decoded.source_file, original.source_file);
    }

    #[test]
    fn legacy_memory_reads_as_private() {
        // Pre-visibility records: no "visibility" key in the payload.
        // memory_from_payload must default to "private" so the
        // backfill in ensure_collections() is correct-by-construction.
        let mut map = serde_json::Map::new();
        map.insert("content".into(), json!("legacy"));
        map.insert("realm_name".into(), json!("general"));
        let decoded = memory_from_payload("legacy-1", &map);
        assert!(decoded.consolidated_from.is_empty());
        assert!(decoded.derived_by.is_empty());
        assert!(decoded.consolidated_at.is_none());
        assert!(decoded.no_consolidate_until.is_none());
        assert!(decoded.no_dedup_until.is_none());
        assert!(decoded.dedup_applied_operations.is_empty());
        assert!(decoded.dedup_access_contributions.is_empty());
        assert!(decoded.consolidated_evidence.is_empty());
        assert!(!decoded.is_certified());
        assert!(decoded.certified_at.is_none());
        assert!(decoded.certified_by.is_none());
        assert!(decoded.certification_note.is_none());
        assert_eq!(decoded.visibility, "private");
    }
}

#[cfg(test)]
mod replacement_tests {
    use super::*;

    fn point(content: &str, status: &str) -> MemoryPoint {
        MemoryPoint {
            id: "m1".into(),
            content: content.into(),
            verification_status: status.into(),
            ..serde_json::from_value(serde_json::json!({
                "id": "m1", "content": "", "summary": null, "source_file": null,
                "realm_id": null, "realm_name": "", "importance": 0.0, "upvotes": 0,
                "tags": [], "ingested_at": "", "last_accessed": "", "access_count": 0,
                "chunk_type": "manual", "heading": null, "source_hash": ""
            }))
            .unwrap()
        }
    }

    #[test]
    fn a_replacement_that_reads_back_as_written_is_applied() {
        let written = point("new", "unverified");
        assert!(ensure_replacement_applied(&written, Some(&written.clone())).is_ok());
    }

    #[test]
    fn a_replacement_that_reads_back_unchanged_is_reported() {
        let written = point("new", "unverified");
        let stale = point("old", "verified");
        let err = ensure_replacement_applied(&written, Some(&stale)).unwrap_err();
        assert!(err.downcast_ref::<IgnoredWriteError>().is_some());
        assert!(err.to_string().contains("ignoring updates"));
    }

    #[test]
    fn a_vanished_memory_is_reported() {
        let written = point("new", "unverified");
        assert!(ensure_replacement_applied(&written, None).is_err());
    }
}
