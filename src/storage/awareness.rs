//! Owner feedback kept on the source point, outside [`MemoryPoint`].
//!
//! The keys are merged with `set_payload`, so content, vector, certification and
//! the memory schema are untouched. A full-point rewrite (content edit, import,
//! restore) drops them, which for an edit is intended: the verdict judged the
//! old text.
use super::*;

const VERDICT: &str = "awareness_verdict";
const USEFUL: &str = "awareness_useful";
const LAST_USEFUL: &str = "awareness_last_useful";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Useful,
    Known,
    Irrelevant,
    Outdated,
    Incorrect,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnerFeedback {
    pub useful: u32,
    pub last_useful: Option<String>,
    pub verdict: Option<Verdict>,
}

impl OwnerFeedback {
    /// The latest verdict wins; the usefulness history is only ever added to.
    pub fn record(&mut self, verdict: Verdict, now: &str) {
        if verdict == Verdict::Useful {
            self.useful = self.useful.saturating_add(1);
            self.last_useful = Some(now.to_string());
        }
        self.verdict = Some(verdict);
    }

    fn from_payload(map: &serde_json::Map<String, serde_json::Value>) -> Self {
        Self {
            useful: map_u32(map, USEFUL),
            last_useful: map_str(map, LAST_USEFUL),
            verdict: map.get(VERDICT).and_then(|v| Verdict::deserialize(v).ok()),
        }
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            VERDICT: self.verdict,
            USEFUL: self.useful,
            LAST_USEFUL: self.last_useful,
        })
    }
}

impl QdrantStore {
    /// Live points among `ids` (canonical UUIDs) with their feedback, in one read.
    pub(crate) async fn awareness_points(
        &self,
        ids: &[String],
    ) -> anyhow::Result<Vec<(MemoryPoint, OwnerFeedback)>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<qdrant_client::qdrant::PointId> =
            ids.iter().map(|id| id.clone().into()).collect();
        let response = self
            .client
            .get_points(
                GetPointsBuilder::new(MEMORIES, ids)
                    .with_payload(true)
                    .with_vectors(false),
            )
            .await?;
        Ok(response
            .result
            .into_iter()
            .map(|point| {
                let id = point_id_to_string(point.id.as_ref());
                let map = map_to_json(&point.payload);
                (
                    memory_from_payload(&id, &map),
                    OwnerFeedback::from_payload(&map),
                )
            })
            .collect())
    }

    /// Write only the feedback keys and confirm they read back. The caller holds
    /// the maintenance guard and has checked that the point exists.
    pub(crate) async fn set_owner_feedback(
        &self,
        id: &str,
        feedback: &OwnerFeedback,
    ) -> anyhow::Result<()> {
        self.client
            .set_payload(
                SetPayloadPointsBuilder::new(MEMORIES, Payload::try_from(feedback.to_json())?)
                    .points_selector(PointsSelectorOneOf::Points(PointsIdsList {
                        ids: vec![id.into()],
                    }))
                    .wait(true),
            )
            .await?;
        let stored = self.awareness_points(&[id.to_string()]).await?;
        if stored.first().map(|(_, f)| f) != Some(feedback) {
            return Err(IgnoredWriteError(id.to_string()).into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn useful_counts_accumulate_and_survive_later_verdicts() {
        let mut feedback = OwnerFeedback::default();
        feedback.record(Verdict::Useful, "2026-01-01T00:00:00Z");
        feedback.record(Verdict::Useful, "2026-01-02T00:00:00Z");
        feedback.record(Verdict::Outdated, "2026-01-03T00:00:00Z");
        assert_eq!(feedback.useful, 2);
        assert_eq!(
            feedback.last_useful.as_deref(),
            Some("2026-01-02T00:00:00Z")
        );
        assert_eq!(feedback.verdict, Some(Verdict::Outdated));
    }

    #[test]
    fn payload_round_trip_touches_only_feedback_keys() {
        let mut feedback = OwnerFeedback::default();
        feedback.record(Verdict::Useful, "2026-01-01T00:00:00Z");
        let value = feedback.to_json();
        let map = value.as_object().unwrap();
        let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, [LAST_USEFUL, USEFUL, VERDICT]);
        assert_eq!(value[VERDICT], json!("useful"));
        assert_eq!(OwnerFeedback::from_payload(map), feedback);
    }

    #[test]
    fn legacy_or_unknown_payloads_read_as_no_feedback() {
        let map = json!({"content": "x", "awareness_verdict": "certified"});
        assert_eq!(
            OwnerFeedback::from_payload(map.as_object().unwrap()),
            OwnerFeedback::default()
        );
    }
}
