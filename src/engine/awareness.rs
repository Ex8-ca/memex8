//! Owner feedback and a live, source-backed projection over memories.
//!
//! Nothing here is stored as a memory and no memory text leaves this module: the
//! only free text returned is the bounded, sanitized key of an explicit
//! `Decision [key]: value` line. Projections cover exactly the requested IDs, so
//! deleted evidence disappears and late arrivals change the answer.
//!
//! Routes (wired by the router): `intelligence` is a read and belongs behind the
//! read gate; `feedback` is a writer and must stay outside it.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::Json;
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};

use super::Engine;
use crate::api::error::ApiError;
use crate::api::server::AppState;
use crate::storage::qdrant::{normalize_visibility, MemoryPoint};
pub use crate::storage::qdrant::{OwnerFeedback, Verdict};

pub const MAX_INTELLIGENCE_IDS: usize = 100;
const MAX_KEY_CHARS: usize = 80;

#[derive(Debug, Deserialize)]
pub struct IntelligenceRequest {
    pub ids: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct IntelligenceResponse {
    pub items: Vec<Intelligence>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Intelligence {
    pub id: String,
    pub useful: u32,
    pub last_useful: Option<String>,
    pub verdict: Option<Verdict>,
    pub verification_status: String,
    pub confidence: Option<f32>,
    pub last_verified: Option<String>,
    pub related: Vec<String>,
    pub decision: Option<Decision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Decision {
    pub key: String,
    pub current: String,
    pub supporting: Vec<String>,
    pub prior: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedbackRequest {
    pub verdict: Verdict,
}

#[derive(Debug, Serialize)]
pub struct FeedbackResponse {
    pub status: &'static str,
}

/// Canonical forms of 1..=100 distinct memory UUIDs.
pub fn validate_ids(ids: &[String]) -> Result<Vec<String>, &'static str> {
    const ERROR: &str = "ids must contain between 1 and 100 distinct memory UUIDs";
    if ids.is_empty() || ids.len() > MAX_INTELLIGENCE_IDS {
        return Err(ERROR);
    }
    let mut seen = HashSet::new();
    ids.iter()
        .map(|id| {
            canonical(id)
                .filter(|id| seen.insert(id.clone()))
                .ok_or(ERROR)
        })
        .collect()
}

fn canonical(id: &str) -> Option<String> {
    uuid::Uuid::parse_str(id).ok().map(|u| u.to_string())
}

/// Project live points; output follows the order of `points`.
pub fn project(points: &[(MemoryPoint, OwnerFeedback)]) -> Vec<Intelligence> {
    let visibility: HashMap<&str, &str> = points
        .iter()
        .map(|(m, _)| (m.id.as_str(), normalize_visibility(&m.visibility)))
        .collect();
    let decisions = decisions(points);
    points
        .iter()
        .map(|(memory, feedback)| {
            let status = match memory.verification_status.as_str() {
                s @ ("verified" | "stale" | "contradicted" | "certified") => s,
                _ => "unverified",
            };
            let mut seen = HashSet::from([memory.id.as_str()]);
            let own = visibility.get(memory.id.as_str());
            let related = memory
                .related_memory_ids
                .iter()
                .filter(|id| visibility.get(id.as_str()) == own && seen.insert(id))
                .cloned()
                .collect();
            Intelligence {
                id: memory.id.clone(),
                useful: feedback.useful,
                last_useful: timestamp(feedback.last_useful.as_deref()),
                verdict: feedback.verdict,
                verification_status: status.into(),
                confidence: memory
                    .verification_confidence
                    .filter(|c| status != "unverified" && (0.0..=1.0).contains(c)),
                last_verified: timestamp(memory.last_verified.as_deref()),
                related,
                decision: decisions.get(&memory.id).cloned(),
            }
        })
        .collect()
}

/// Stored strings are only passed on when they really are timestamps.
fn timestamp(value: Option<&str>) -> Option<String> {
    value
        .filter(|v| DateTime::parse_from_rfc3339(v).is_ok())
        .map(str::to_string)
}

/// `Decision [key]: value` on the first non-empty line of a source memory.
/// Summaries and dreams are inferred text, never explicit decisions.
fn explicit_decision(memory: &MemoryPoint) -> Option<(String, String)> {
    if !memory.derived_by.is_empty()
        || !memory.consolidated_from.is_empty()
        || memory.chunk_type == "consolidated"
        || memory.memory_type == super::dream::DREAM_TYPE
    {
        return None;
    }
    let content = super::redaction::text(&memory.content);
    let line = content.lines().map(str::trim).find(|l| !l.is_empty())?;
    let (key, value) = line.strip_prefix("Decision [")?.split_once("]:")?;
    let key = words(key).to_lowercase();
    let value = words(value);
    let safe = !key.is_empty()
        && key.chars().count() <= MAX_KEY_CHARS
        && key
            .chars()
            .all(|c| c.is_alphanumeric() || " -_./".contains(c));
    (safe && !value.is_empty()).then_some((key, value))
}

fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Version<'a> {
    at: Option<DateTime<FixedOffset>>,
    id: &'a str,
    value: String,
    certified: bool,
    rejected: bool,
}

/// Group explicit decisions by realm, visibility and key. The newest certified
/// version holds; without one, the newest version the owner has not marked
/// outdated or incorrect. A group with neither has no current decision.
fn decisions(points: &[(MemoryPoint, OwnerFeedback)]) -> HashMap<String, Decision> {
    let mut groups: BTreeMap<(&str, &str, String), Vec<Version>> = BTreeMap::new();
    for (memory, feedback) in points {
        let Some((key, value)) = explicit_decision(memory) else {
            continue;
        };
        let realm = memory.realm_id.as_deref().unwrap_or(&memory.realm_name);
        groups
            .entry((realm, normalize_visibility(&memory.visibility), key))
            .or_default()
            .push(Version {
                at: DateTime::parse_from_rfc3339(&memory.ingested_at).ok(),
                id: &memory.id,
                value,
                certified: memory.is_certified(),
                rejected: matches!(
                    feedback.verdict,
                    Some(Verdict::Outdated | Verdict::Incorrect)
                ),
            });
    }
    let mut result = HashMap::new();
    for ((_, _, key), mut versions) in groups {
        versions.sort_by(|a, b| (a.at, a.id).cmp(&(b.at, b.id)));
        let Some(current) = versions
            .iter()
            .rfind(|v| v.certified)
            .or_else(|| versions.iter().rfind(|v| !v.rejected))
        else {
            continue;
        };
        let decision = Decision {
            key,
            current: current.id.into(),
            supporting: versions
                .iter()
                .filter(|v| v.value == current.value && (!v.rejected || v.id == current.id))
                .map(|v| v.id.into())
                .collect(),
            prior: versions
                .iter()
                .filter(|v| v.value != current.value)
                .map(|v| v.id.into())
                .collect(),
        };
        for version in &versions {
            result.insert(version.id.to_string(), decision.clone());
        }
    }
    result
}

impl Engine {
    /// Items for the live memories among `ids`, in request order. Missing and
    /// erased IDs are silently absent.
    pub async fn intelligence(&self, ids: &[String]) -> anyhow::Result<Vec<Intelligence>> {
        let ids = validate_ids(ids).map_err(anyhow::Error::msg)?;
        let _read = self.store.maintenance_read_guard().await;
        let erased = self.erased_ids()?;
        let mut points = self.store.awareness_points(&ids).await?;
        points.retain(|(m, _)| !erased.contains(&m.id));
        points.sort_by_key(|(m, _)| ids.iter().position(|id| *id == m.id));
        Ok(project(&points))
    }

    /// `false` when there is no such live memory; nothing is written then.
    pub async fn record_feedback(&self, id: &str, verdict: Verdict) -> anyhow::Result<bool> {
        let Some(id) = canonical(id) else {
            return Ok(false);
        };
        // Exclusive: no lost counts, and no write racing a deletion.
        let _guard = self.store.maintenance_guard().await;
        if self.erased_ids()?.contains(&id) {
            return Ok(false);
        }
        let points = self
            .store
            .awareness_points(std::slice::from_ref(&id))
            .await?;
        let Some((_, mut feedback)) = points.into_iter().next() else {
            return Ok(false);
        };
        feedback.record(verdict, &chrono::Utc::now().to_rfc3339());
        self.store.set_owner_feedback(&id, &feedback).await?;
        Ok(true)
    }

    /// The IDs (as passed in) whose owner verdict should keep them out of peek.
    /// Call inside `read_gated` or while holding no maintenance guard.
    pub(crate) async fn awareness_excluded(
        &self,
        ids: &[String],
    ) -> anyhow::Result<HashSet<String>> {
        let wanted: Vec<String> = ids.iter().filter_map(|id| canonical(id)).collect();
        let _read = self.store.maintenance_read_guard().await;
        let excluded: HashSet<String> = self
            .store
            .awareness_points(&wanted)
            .await?
            .into_iter()
            .filter(|(_, f)| {
                matches!(
                    f.verdict,
                    Some(Verdict::Irrelevant | Verdict::Outdated | Verdict::Incorrect)
                )
            })
            .map(|(m, _)| m.id)
            .collect();
        Ok(ids
            .iter()
            .filter(|id| canonical(id).is_some_and(|id| excluded.contains(&id)))
            .cloned()
            .collect())
    }
}

pub async fn intelligence(
    State(state): State<Arc<AppState>>,
    Json(request): Json<IntelligenceRequest>,
) -> Result<Json<IntelligenceResponse>, ApiError> {
    let ids = validate_ids(&request.ids).map_err(|m| ApiError::BadRequest(m.into()))?;
    Ok(Json(IntelligenceResponse {
        items: state.engine.intelligence(&ids).await?,
    }))
}

pub async fn feedback(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<FeedbackRequest>,
) -> Result<Json<FeedbackResponse>, ApiError> {
    if !state.engine.record_feedback(&id, request.verdict).await? {
        // Never echo the ID: missing, malformed and erased look the same.
        return Err(ApiError::NotFound("memory".into()));
    }
    Ok(Json(FeedbackResponse { status: "recorded" }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn point(id: &str, content: &str, day: u32) -> (MemoryPoint, OwnerFeedback) {
        let at = format!("2026-01-{day:02}T00:00:00Z");
        let memory = serde_json::from_value(json!({
            "id": id, "content": content, "summary": null, "source_file": null,
            "realm_id": "r1", "realm_name": "work", "importance": 1.0, "upvotes": 0,
            "tags": [], "ingested_at": at, "last_accessed": at, "access_count": 0,
            "chunk_type": "manual", "heading": null, "source_hash": "",
            "visibility": "private", "verification_status": "unverified"
        }))
        .unwrap();
        (memory, OwnerFeedback::default())
    }

    fn decision(items: &[Intelligence], id: &str) -> Option<Decision> {
        items.iter().find(|i| i.id == id).unwrap().decision.clone()
    }

    fn expected(current: &str, supporting: &[&str], prior: &[&str]) -> Option<Decision> {
        let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
        Some(Decision {
            key: "database".into(),
            current: current.into(),
            supporting: own(supporting),
            prior: own(prior),
        })
    }

    #[test]
    fn newest_explicit_decision_is_current_whatever_order_it_arrives_in() {
        let items = project(&[
            point("c", "Decision [Database]:   Postgres\nbecause reasons", 3),
            point("a", "Decision [database]: SQLite", 1),
            point("b", "Decision [database]: Postgres", 2),
        ]);
        for id in ["a", "b", "c"] {
            assert_eq!(decision(&items, id), expected("c", &["b", "c"], &["a"]));
        }
    }

    #[test]
    fn certified_decision_is_not_overruled_by_a_newer_uncertified_one() {
        let mut held = point("a", "Decision [database]: SQLite", 1);
        held.0.verification_status = "certified".into();
        let items = project(&[held, point("b", "Decision [database]: Postgres", 2)]);
        assert_eq!(decision(&items, "b"), expected("a", &["a"], &["b"]));
    }

    #[test]
    fn realms_and_visibility_do_not_collide() {
        let mut other_realm = point("b", "Decision [database]: Postgres", 2);
        other_realm.0.realm_id = Some("r2".into());
        let mut public = point("c", "Decision [database]: MySQL", 3);
        public.0.visibility = "public".into();
        let items = project(&[
            point("a", "Decision [database]: SQLite", 1),
            other_realm,
            public,
        ]);
        for id in ["a", "b", "c"] {
            assert_eq!(decision(&items, id), expected(id, &[id], &[]));
        }
    }

    #[test]
    fn rejected_decisions_stop_being_current() {
        let mut wrong = point("b", "Decision [database]: Postgres", 2);
        wrong.1.verdict = Some(Verdict::Incorrect);
        let items = project(&[point("a", "Decision [database]: SQLite", 1), wrong.clone()]);
        assert_eq!(decision(&items, "b"), expected("a", &["a"], &["b"]));
        assert_eq!(decision(&project(&[wrong]), "b"), None);
    }

    #[test]
    fn inferred_derived_and_unsafe_text_is_not_an_explicit_decision() {
        let mut derived = point("a", "Decision [database]: SQLite", 1);
        derived.0.derived_by = "consolidation".into();
        let mut dreamt = point("b", "Decision [database]: SQLite", 1);
        dreamt.0.memory_type = "dream".into();
        let long = format!("Decision [{}]: x", "k".repeat(81));
        let items = project(&[
            derived,
            dreamt,
            point("c", "we should use SQLite for the database", 1),
            point("d", "notes\nDecision [database]: SQLite", 1),
            point("e", "Decision [<private>token</private>]: x", 1),
            point("f", "Decision [<script>]: x", 1),
            point("g", &long, 1),
            point("h", "Decision [database]:   ", 1),
        ]);
        assert!(items.iter().all(|i| i.decision.is_none()), "{items:?}");
    }

    #[test]
    fn related_links_stay_inside_the_request_and_visibility() {
        let mut source = point("a", "one", 1);
        source.0.related_memory_ids = ["b", "c", "deleted", "a", "b"].map(String::from).into();
        let mut public = point("c", "three", 1);
        public.0.visibility = "public".into();
        let items = project(&[source, point("b", "two", 1), public]);
        assert_eq!(items[0].related, ["b"]);
    }

    #[test]
    fn response_carries_no_source_text_and_no_unverified_percentage() {
        let mut source = point("a", "Decision [database]: SECRET-VALUE", 1);
        source.0.heading = Some("SECRET-HEADING".into());
        source.0.verification_status = "SECRET-STATUS".into();
        source.0.last_verified = Some("SECRET-TIME".into());
        source.0.verification_confidence = Some(0.9);
        source.1.last_useful = Some("SECRET-USE".into());
        let value = serde_json::to_value(&project(&[source])[0]).unwrap();
        assert!(!value.to_string().contains("SECRET"), "{value}");
        assert_eq!(value["verification_status"], "unverified");
        assert_eq!(value["confidence"], json!(null));
        assert_eq!(value["verdict"], json!(null));
    }

    #[test]
    fn verified_confidence_is_passed_through() {
        let mut source = point("a", "one", 1);
        source.0.verification_status = "verified".into();
        source.0.verification_confidence = Some(0.5);
        source.0.last_verified = Some("2026-01-02T00:00:00Z".into());
        let item = &project(&[source])[0];
        assert_eq!(item.confidence, Some(0.5));
        assert_eq!(item.last_verified.as_deref(), Some("2026-01-02T00:00:00Z"));
    }

    #[test]
    fn ids_must_be_one_to_one_hundred_distinct_uuids() {
        let id = |n: u128| uuid::Uuid::from_u128(n).to_string();
        let many: Vec<String> = (1..=101).map(id).collect();
        assert!(validate_ids(&[]).is_err());
        assert!(validate_ids(&many).is_err());
        assert_eq!(validate_ids(&many[..100]).unwrap().len(), 100);
        assert!(validate_ids(&["nope".into()]).is_err());
        let upper = "AAAAAAAA-0000-0000-0000-000000000001".to_string();
        assert!(validate_ids(&[upper.clone(), upper.to_lowercase()]).is_err());
        assert_eq!(
            validate_ids(&[upper.clone()]).unwrap(),
            [upper.to_lowercase()]
        );
    }
}
