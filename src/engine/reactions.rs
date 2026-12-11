//! Reaction Tracking — Phase 1 of Proactive Memory Inference
//!
//! Analyzes text content to infer emotional/engagement reaction scores,
//! which are used to boost or dampen memory importance during decay.

/// Reaction score range — negative (negative engagement) to positive (positive engagement).
pub type ReactionScore = f32;

/// Infer a reaction score from text content.
/// Returns a value in range [-1.0, 1.0]:
///   - 1.0  → very positive ("great!", "awesome", "perfect", "thanks", "love it")
///   - 0.0  → neutral / passive ("ok", "sure", "whatever")
///   - -1.0 → very negative ("frustrated", "annoying", "broken", "hate", "terrible")
///
/// ## Signals
/// - **Positive**: strong approval words, gratitude, enthusiasm markers
/// - **Negative**: frustration words, complaints, problem indicators
/// - **Engagement**: detailed responses, questions, follow-ups suggest high engagement
/// - **Passive**: one-word answers, acknowledgments without elaboration
pub fn infer_reaction(text: &str) -> ReactionScore {
    let text_lower = text.to_lowercase();

    // ── Positive signals ──────────────────────────────────────────
    let positive_words = [
        "great",
        "awesome",
        "perfect",
        "thanks",
        "thank you",
        "love",
        "loved",
        "excellent",
        "amazing",
        "wonderful",
        "fantastic",
        "brilliant",
        "superb",
        "helpful",
        "impressive",
        "nice",
        "good",
        "best",
        "better",
        "happy",
        "glad",
        "pleased",
        "satisfied",
        "excited",
        "thrilled",
        "enjoyed",
        "wow",
        "cool",
        "sweet",
        "yes",
        "yeah",
        "yay",
        "works great",
        "solved",
        "fixed",
        "resolved",
        "success",
        "successful",
    ];

    // ── Negative signals ──────────────────────────────────────────
    let negative_words = [
        "frustrated",
        "frustrating",
        "annoying",
        "annoyed",
        "broken",
        "hate",
        "terrible",
        "awful",
        "horrible",
        "worst",
        "bad",
        "failed",
        "failure",
        "error",
        "bug",
        "issue",
        "problem",
        "not working",
        "doesn't work",
        "cant stand",
        "can't stand",
        "disappointed",
        "disappointing",
        "upset",
        "angry",
        "mad",
        "furious",
        "annoyed",
        "irritated",
        "sucks",
        "sucked",
        "difficult",
        "hard",
        "struggle",
        "struggling",
        "confused",
        "confusing",
    ];

    // ── Engagement signals (boost score magnitude) ───────────────
    let engagement_words = [
        "because",
        "since",
        "however",
        "but",
        "also",
        " moreover",
        "therefore",
        "explained",
        "described",
        "detailed",
        "basically",
        "essentially",
        "actually",
        "really",
        "very",
        "extremely",
        "incredibly",
        "question",
        "wondering",
        "curious",
        "want to know",
        "figured out",
        "discovered",
        "realized",
        "found that",
        "notice",
        "observed",
    ];

    // Passive indicators (dampen score)
    let passive_words = [
        "ok",
        "okay",
        "sure",
        "whatever",
        "alright",
        "fine",
        "i see",
        "noted",
        "understood",
        "acknowledged",
        "received",
        "k",
    ];

    let word_count = text.split_whitespace().count().max(1) as f32;

    // Count positive matches
    let pos_count = positive_words
        .iter()
        .filter(|w| text_lower.contains(*w))
        .count() as f32;

    // Count negative matches
    let neg_count = negative_words
        .iter()
        .filter(|w| text_lower.contains(*w))
        .count() as f32;

    // Count engagement matches
    let eng_count = engagement_words
        .iter()
        .filter(|w| text_lower.contains(*w))
        .count() as f32;

    // Count passive matches
    let pas_count = passive_words
        .iter()
        .filter(|w| text_lower.contains(*w))
        .count() as f32;

    // Base score from sentiment
    let sentiment = (pos_count - neg_count) / word_count.max(10.0);

    // Engagement multiplier — detailed content suggests higher engagement
    let eng_multiplier = 1.0 + (eng_count * 0.1);

    // Passive damping — passive responses reduce the magnitude
    let passive_dampen = 1.0 - (pas_count * 0.2).min(0.5);

    // Compute final score
    let score = sentiment * 5.0 * eng_multiplier * passive_dampen;

    // Clamp to [-1.0, 1.0]
    score.clamp(-1.0, 1.0)
}

/// Compute the reaction boost factor used in decay_memories.
///
/// `reaction_boost = 1.0 + (reaction_score * 0.3)`
/// Range: 0.7 (very negative) to 1.3 (very positive)
#[inline]
pub fn reaction_boost(reaction_score: ReactionScore) -> f32 {
    1.0 + (reaction_score * 0.3)
}

/// Inferred affect dimensions from text content.
///
/// Returns `(valence, intensity, tags)`:
/// - **valence**: -1.0 (very negative) to 1.0 (very positive). Independent of
///   engagement (reaction_score): a memory can be positive-valence but low-engagement.
/// - **intensity**: 0.0 (neutral/passive) to 1.0 (vivid). How strongly it's felt.
/// - **tags**: categorical affect labels (e.g., "warmth", "curiosity", "tension").
///
/// Keyword-driven for v1; an LLM pass can upgrade it later.
pub fn infer_affect(text: &str) -> (f32, f32, Vec<String>) {
    let text_lower = text.to_lowercase();
    let word_count = text.split_whitespace().count().max(1) as f32;

    // Tokenize into alphanumeric words for whole-word matching. This avoids
    // substring traps like "whatever" matching "hate" (wat[HATE]er).
    let tokens: Vec<String> = text_lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    // A term matches if it's a whole word (single-token) or a phrase substring.
    let matches = |w: &&str| -> bool {
        if w.contains(' ') {
            text_lower.contains(*w)
        } else {
            tokens.iter().any(|t| t == *w)
        }
    };

    // ── Valence from sentiment words ──────────────────────────────
    let positive_words = [
        "great",
        "awesome",
        "perfect",
        "thanks",
        "thank you",
        "love",
        "loved",
        "excellent",
        "amazing",
        "wonderful",
        "fantastic",
        "brilliant",
        "superb",
        "helpful",
        "impressive",
        "nice",
        "good",
        "best",
        "better",
        "happy",
        "glad",
        "pleased",
        "satisfied",
        "excited",
        "thrilled",
        "enjoyed",
        "wow",
        "cool",
        "sweet",
        "yes",
        "yeah",
        "yay",
        "works great",
        "solved",
        "fixed",
        "resolved",
        "success",
        "successful",
    ];
    let negative_words = [
        "frustrated",
        "frustrating",
        "annoying",
        "annoyed",
        "broken",
        "hate",
        "terrible",
        "awful",
        "horrible",
        "worst",
        "bad",
        "failed",
        "failure",
        "error",
        "bug",
        "issue",
        "problem",
        "not working",
        "doesn't work",
        "cant stand",
        "can't stand",
        "disappointed",
        "disappointing",
        "upset",
        "angry",
        "mad",
        "furious",
        "irritated",
        "sucks",
        "sucked",
        "difficult",
        "hard",
        "struggle",
        "struggling",
        "confused",
        "confusing",
    ];

    let pos_count = positive_words.iter().filter(|w| matches(w)).count() as f32;
    let neg_count = negative_words.iter().filter(|w| matches(w)).count() as f32;

    // Valence: sentiment normalized, clamped to [-1, 1]
    let valence = (((pos_count - neg_count) / word_count.max(10.0)) * 5.0).clamp(-1.0, 1.0);

    // ── Intensity from strong-word density + punctuation ──────────
    let strong_words = [
        "very",
        "extremely",
        "incredibly",
        "really",
        "amazing",
        "terrible",
        "awesome",
        "horrible",
        "love",
        "hate",
        "furious",
        "thrilled",
    ];
    let strong_count = strong_words.iter().filter(|w| matches(w)).count() as f32;
    let exclamations = text.matches('!').count() as f32;
    // Longer text = more content; strong words and punctuation amplify.
    let density = (word_count / 50.0).min(1.0);
    let intensity = (density * 0.4 + strong_count * 0.15 + exclamations * 0.1).clamp(0.0, 1.0);

    // ── Categorical affect tags ───────────────────────────────────
    let mut tags: Vec<String> = Vec::new();
    if text_lower.contains("love")
        || text_lower.contains("warm")
        || text_lower.contains("friend")
        || text_lower.contains("care")
    {
        tags.push("warmth".to_string());
    }
    if text_lower.contains("curious")
        || text_lower.contains("wonder")
        || text_lower.contains("interesting")
        || text_lower.contains("question")
    {
        tags.push("curiosity".to_string());
    }
    if text_lower.contains("frustrat")
        || text_lower.contains("annoy")
        || text_lower.contains("tension")
        || text_lower.contains("stress")
        || text_lower.contains("angry")
    {
        tags.push("tension".to_string());
    }
    if text_lower.contains("joy")
        || text_lower.contains("happy")
        || text_lower.contains("excited")
        || text_lower.contains("thrilled")
        || text_lower.contains("great")
    {
        tags.push("joy".to_string());
    }
    if text_lower.contains("grief")
        || text_lower.contains("loss")
        || text_lower.contains("sad")
        || text_lower.contains("miss")
        || text_lower.contains("gone")
    {
        tags.push("grief".to_string());
    }
    if text_lower.contains("anticipat")
        || text_lower.contains("looking forward")
        || text_lower.contains("future")
    {
        tags.push("anticipation".to_string());
    }
    if text_lower.contains("tender")
        || text_lower.contains("gentle")
        || text_lower.contains("soft")
        || text_lower.contains("comfort")
    {
        tags.push("tenderness".to_string());
    }

    (valence, intensity, tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_positive_reaction() {
        let score = infer_reaction("This is great! Thank you so much, awesome work!");
        assert!(score > 0.5, "Expected positive score, got {}", score);
    }

    #[test]
    fn test_negative_reaction() {
        let score = infer_reaction("This is broken and frustrating. I hate this bug.");
        assert!(score < -0.3, "Expected negative score, got {}", score);
    }

    #[test]
    fn test_neutral_reaction() {
        let score = infer_reaction("Ok, fine, whatever.");
        assert!(score.abs() < 0.3, "Expected near-zero score, got {}", score);
    }

    #[test]
    fn test_engagement_boost() {
        // Detailed response should be scored higher than passive acknowledgment
        let detailed = "I solved the issue because I realized the config was wrong. The server worked after I fixed the port.";
        let simple = "ok";
        assert!(
            infer_reaction(detailed) > infer_reaction(simple),
            "Detailed response should score higher"
        );
    }

    #[test]
    fn test_reaction_boost_range() {
        assert!((reaction_boost(1.0) - 1.3).abs() < 0.001);
        assert!((reaction_boost(-1.0) - 0.7).abs() < 0.001);
        assert!((reaction_boost(0.0) - 1.0).abs() < 0.001);
    }

    #[test]
    fn test_infer_affect_positive_valence() {
        let (valence, intensity, tags) =
            infer_affect("This is great! I love it, awesome work, thank you so much!");
        assert!(valence > 0.3, "expected positive valence, got {}", valence);
        assert!(
            intensity > 0.0,
            "expected positive intensity, got {}",
            intensity
        );
        assert!(
            tags.contains(&"joy".to_string()),
            "expected joy tag, got {:?}",
            tags
        );
    }

    #[test]
    fn test_infer_affect_negative_valence() {
        let (valence, _intensity, _tags) =
            infer_affect("This is broken and frustrating. I hate this bug. Terrible.");
        assert!(valence < -0.2, "expected negative valence, got {}", valence);
    }

    #[test]
    fn test_infer_affect_neutral_valence() {
        let (valence, _intensity, _tags) = infer_affect("Ok, fine, whatever.");
        assert!(
            valence.abs() < 0.3,
            "expected near-zero valence, got {}",
            valence
        );
    }

    #[test]
    fn test_infer_affect_warmth_tag() {
        let (_v, _i, tags) =
            infer_affect("Marc considered me a friend and our conversation has warmth.");
        assert!(
            tags.contains(&"warmth".to_string()),
            "expected warmth tag, got {:?}",
            tags
        );
    }

    #[test]
    fn test_infer_affect_curiosity_tag() {
        let (_v, _i, tags) = infer_affect("I'm curious and wondering about the Gaberil language.");
        assert!(
            tags.contains(&"curiosity".to_string()),
            "expected curiosity tag, got {:?}",
            tags
        );
    }

    #[test]
    fn test_infer_affect_intensity_scales_with_content() {
        // A short passive note should have lower intensity than a vivid, detailed one.
        let (_, short_i, _) = infer_affect("ok");
        let (_, long_i, _) = infer_affect(
            "This is an extremely vivid and detailed memory that really stuck with me! Absolutely amazing!",
        );
        assert!(
            long_i > short_i,
            "expected longer intensity {}, got short {}",
            long_i,
            short_i
        );
    }
}
