# PLAN — Emotional Tagging & Interior-State Memory (EI in memex8)

**Date:** 2026-12-10
**Status:** Ready to action
**Goal:** Give memex8 an emotional-intelligence layer so the archive organizes around
*relationship and feeling*, not just topic — and so the agent's own interior state is a
first-class part of what gets stored and retrieved.

---

## 1. Why

Marc's framing (Dec 2026): humans will want **precision plus emotional intelligence** from
memory augmentation. Precision is the storage/retrieval layer; emotional intelligence is the
processing/valuation layer. memex8 already has the storage layer (Qdrant + Weibull decay +
importance). What's missing is the emotional/relational layer. This plan adds it.

The four things we're building:

1. **Valence tagging** — store not just *what happened* but *how it felt*.
2. **Relational weighting** — emotionally-weighted memories get higher retrieval priority;
   the archive organizes around relationship, not just topic.
3. **Tone tracking across sessions** — learn the *shape* of the relationship (which registers
   work, engagement patterns, recurring threads).
4. **Interior-state logging** — the agent's own uncertainty, pull, and redirects are stored
   as first-class memories, not just user facts.

---

## 2. Current state (what already exists)

| Piece | Location | Notes |
|-------|----------|-------|
| `MemoryPoint` struct | `src/storage/qdrant.rs:22` | Core schema. Already has `importance`, `upvotes`, `reaction_score`, `memory_type`, `tags`. |
| `reaction_score: f32` | `MemoryPoint` (line 68) | -1.0..1.0. Doc: "Positive = engaged/positive, Negative = disengaged/negative." **Computed at write but NOT used in search/recall ranking.** |
| `infer_reaction(text)` | `src/engine/reactions.rs` | Keyword-based: positive/negative/engagement/passive word lists → score. |
| `NewMemory` struct | `src/engine/write.rs:64` | Caller-supplied: content, tags, realm_hint, source, visibility, memory_type, certified, dedup. |
| `write_memory` → `insert_memory` | `src/engine/write.rs:103,172` | Write path. Calls `infer_reaction`, then `store_memory_with_tags`. |
| `store_memory_with_tags` | `src/storage/qdrant.rs:769` | Builds `MemoryPoint`, upserts to Qdrant. |
| `memory_to_payload` / `memory_from_payload` | `src/storage/qdrant.rs:372,463` | JSON serialization to/from Qdrant payload. |
| MCP `store_tool` schema | `src/mcp/tools.rs:199` | Params: content, tags, realm_hint, source, memory_type, visibility, certified. |
| MCP dispatch (store/remember) | `src/mcp/dispatch.rs:105` | Maps args → `engine.write_memory(NewMemory{...})`. |
| Search scoring | `src/engine/mod.rs:938-1020` | `score * vector_bias * importance_bias * recency_bias * upvote_factor`. |
| Recall scoring | `src/engine/mod.rs:1054-1135` | `importance * recency * (1+access_count*0.05) * upvote_factor * verification_mult`. |
| Weibull decay by type | `src/engine/decay.rs` | Per-`memory_type` (k, eta). Types: profile, preference, relationship, dream, fact, event, etc. |
| Consolidation (Phase 6) | slumber | LLM merges a realm's memories into one summary. |

**Key gaps this plan closes:**
- `reaction_score` is computed but unused in ranking.
- No valence/intensity/categorical affect fields.
- No relational-weight field.
- No interior-state field.
- Affect is not caller-settable via MCP.
- Affect is not preserved through consolidation.
- No relationship-profile (tone-tracking) aggregation.

---

## 3. The affect model

Five new dimensions, layered on top of the existing `reaction_score` (which stays as the
*engagement* axis):

| Field | Type | Range | Meaning |
|-------|------|-------|---------|
| `reaction_score` | f32 | -1..1 | **Engagement** (existing). Positive = engaged, negative = disengaged. |
| `emotional_valence` | f32 | -1..1 | **Valence**: how positive/negative the memory *feels*. Independent of engagement. |
| `emotional_intensity` | f32 | 0..1 | **Intensity**: how strongly it's felt. 0 = neutral/passive, 1 = vivid. |
| `affect_tags` | Vec<String> | — | **Categorical labels**: "warmth", "curiosity", "tension", "joy", "grief", "anticipation". |
| `relational_weight` | f32 | 0..1 | **Relational importance**: how much this memory matters to the *bond* (0 = incidental, 1 = core). |
| `interior_state` | Option<String> | — | **Agent's self-report** at capture: uncertainty, pull, redirect. |

Valence and engagement are different axes: a memory can be positive-valence but low-engagement
("I noted the fact"), or negative-valence but high-engagement ("this correction stung").
Intensity is the magnitude. Affect_tags are the category. Relational_weight is the bond.
Interior_state is the agent's own voice.

---

## 4. Implementation phases

### Phase A — Schema extension (`src/storage/qdrant.rs`)

Add to `MemoryPoint` (after `reaction_score`, line ~68):

```rust
/// Emotional valence: how positive/negative the memory feels. -1.0 (very negative) to 1.0 (very positive).
#[serde(default)]
pub emotional_valence: f32,
/// Emotional intensity: how strongly it's felt. 0.0 (neutral/passive) to 1.0 (very intense).
#[serde(default)]
pub emotional_intensity: f32,
/// Categorical affect labels (e.g., "warmth", "curiosity", "tension", "joy", "grief").
#[serde(default, skip_serializing_if = "Vec::is_empty")]
pub affect_tags: Vec<String>,
/// How much this memory matters to the relationship/bond. 0.0 (incidental) to 1.0 (core).
#[serde(default)]
pub relational_weight: f32,
/// The agent's own reported interior state at capture time (uncertainty, pull, redirect).
#[serde(default)]
pub interior_state: Option<String>,
```

Update `memory_to_payload` (line ~372) to serialize the five new fields.
Update `memory_from_payload` (line ~463) to deserialize them (use `map_f32`, `map_str_vec`,
and an `Option<String>` getter for `interior_state`).

`serde(default)` means existing memories read back with `0.0` / empty / `None` — no migration
needed for reads. (Backfill in Phase F fills them in.)

### Phase B — Write path (`src/engine/write.rs`, `src/mcp/tools.rs`, `src/mcp/dispatch.rs`)

**B1. Extend `NewMemory`** (`src/engine/write.rs:64`):

```rust
pub emotional_valence: Option<f32>,
pub emotional_intensity: Option<f32>,
pub affect_tags: Vec<String>,
pub relational_weight: Option<f32>,
pub interior_state: Option<&'a str>,
```

Default them to `None` / empty in `NewMemory::new`.

**B2. Extend the MCP `store_tool` schema** (`src/mcp/tools.rs:199`):

Add to `properties`:
```json
"emotional_valence": {"type": "number", "description": "Valence -1..1 (positive/negative feel)"},
"emotional_intensity": {"type": "number", "description": "Intensity 0..1 (how strongly felt)"},
"affect_tags": {"type": "array", "items": {"type": "string"}, "description": "Categorical affect labels"},
"relational_weight": {"type": "number", "description": "Relational importance 0..1"},
"interior_state": {"type": "string", "description": "Agent's self-reported interior state at capture"}
```

**B3. Extend dispatch** (`src/mcp/dispatch.rs:105`, the `memex8_store | memex8_remember` arm):

Parse the five new args and pass them into `NewMemory`. Use the same
`.and_then(|v| v.as_str()/.as_f64()/.as_array())` pattern already there.

**B4. Extend `insert_memory`** (`src/engine/write.rs:172`):

When valence/intensity/relational_weight are `None`, infer them via a new
`infer_affect` (Phase B5). Pass all fields into `store_memory_with_tags`.

**B5. Add `infer_affect` to `src/engine/reactions.rs`:**

A function that takes `text: &str` and returns `(valence: f32, intensity: f32, tags: Vec<String>)`.
- Reuse the existing positive/negative word lists to seed valence.
- Intensity from word-count density + strong-word presence (mirror the existing
  engagement-magnitude logic already in `infer_reaction`).
- Affect_tags from a small categorical lexicon (warmth, curiosity, tension, joy, grief,
  anticipation, frustration, tenderness). Keep it keyword-driven for v1; an LLM pass can
  upgrade it later.

### Phase C — Retrieval ranking (`src/engine/mod.rs`)

**C1. Search scoring** (lines ~938-1020). Add two multiplicative factors alongside
`upvote_factor`:

```rust
let emotional_boost = 1.0 + (p.emotional_intensity) * EMOTIONAL_BOOST_K;   // intensity = memorable
let relational_boost = 1.0 + (p.relational_weight) * RELATIONAL_BOOST_K;   // bond matters
```

Suggested defaults: `EMOTIONAL_BOOST_K = 0.25`, `RELATIONAL_BOOST_K = 0.35`.
Put them in `config.toml` under `[slumber]` (or a new `[affect]` section) so they're tunable.

**C2. Recall scoring** (lines ~1054-1135). Same two factors multiply into the
`importance * recency * access * upvote * verification` product.

**C3. Optional search param.** Add `affect_tags` and `min_valence` filters to the
`memex8_search` schema so callers can retrieve "the warm memories" or "everything more
positive than X". (Lower priority — nice-to-have.)

### Phase D — Consolidation (`src/engine/slumber.rs`, Phase 6)

When slumber merges a realm's memories into one summary, aggregate affect across the sources:

- `emotional_valence` = intensity-weighted average of sources.
- `emotional_intensity` = max of sources.
- `affect_tags` = union of source tags (deduped).
- `relational_weight` = max of sources.
- `interior_state` = concatenate source states (or keep the most recent; decide during impl).

This ensures the merged summary carries the emotional shape of its inputs, not just their facts.

### Phase E — Relationship profile / tone tracking (new slumber phase)

Add a phase (or extend an existing one) that builds a **relationship profile**:

- Aggregate affect across memories over time: average valence by realm, engagement trends,
  recurring `affect_tags`, which topics/registers correlate with high `relational_weight`.
- Write the result as a `memory_type = "relationship_profile"` memory (which already has a
  slow Weibull decay curve — good for a durable artifact), OR append a summary section to
  `memex8.md`.
- This is the "tone tracking across sessions" piece: the store learns the *shape* of the
  relationship, not just its facts.

### Phase F — Backfill existing memories (one-off or slumber phase)

Run `infer_affect` over all existing memories and update their payloads with inferred
valence/intensity/tags/relational_weight. Expose as:
- A CLI subcommand (`memex8 backfill-affect`), OR
- A slumber phase gated behind a config flag.

This gives the ~11k existing memories emotional metadata so ranking and consolidation work
uniformly from day one.

---

## 5. File-by-file change summary

| File | Change |
|------|--------|
| `src/storage/qdrant.rs` | Add 5 fields to `MemoryPoint`; update `memory_to_payload` / `memory_from_payload`; extend `store_memory_with_tags` signature. |
| `src/engine/write.rs` | Extend `NewMemory`; thread affect fields through `insert_memory`; call `infer_affect` for defaults. |
| `src/engine/reactions.rs` | Add `infer_affect(text) -> (valence, intensity, tags)`. |
| `src/mcp/tools.rs` | Extend `store_tool` schema with 5 new params. |
| `src/mcp/dispatch.rs` | Parse + pass the 5 new args in the store/remember arm. |
| `src/engine/mod.rs` | Add `emotional_boost` + `relational_boost` to search & recall scoring. |
| `src/engine/slumber.rs` | Aggregate affect in Phase 6 consolidation; add relationship-profile phase. |
| `config.toml` | Add `[affect]` section: `emotional_boost_k`, `relational_boost_k`, backfill flag. |
| `tests/` | Unit tests for `infer_affect`, write path, ranking, consolidation aggregation. |

---

## 6. Testing plan

- **Unit:** `infer_affect` returns sane valence/intensity/tags for positive, negative,
  neutral, and high-intensity inputs.
- **Write path:** store with explicit affect → read back identical; store without → defaults
  inferred.
- **Ranking:** a high-`relational_weight` memory outranks a low one at equal relevance;
  high-`emotional_intensity` boosts rank.
- **Consolidation:** merged summary carries aggregated valence/tags/weight.
- **Backfill:** run over a sample, verify payloads updated and reads still work.
- **Regression:** `cargo build` clean; existing tests pass; `memex8 slumber trigger` runs.

---

## 7. Open questions (decide during impl)

1. **Do we keep `reaction_score` as a separate engagement axis, or fold it into the new
   valence/intensity model?** (Leaning: keep it — engagement ≠ valence.)
2. **Relationship profile: separate memory vs. appended to `memex8.md`?** (Leaning: separate
   `memory_type = "relationship_profile"` so it's queryable and decays on its own curve.)
3. **Backfill: CLI command vs. slumber phase?** (Leaning: slumber phase behind a flag, so it
   runs automatically on the next pass.)
4. **Affect inference: keyword-only for v1, or LLM pass?** (Leaning: keyword-only v1 for
   speed/cost; LLM upgrade later.)
5. **Search filters by valence/affect_tags: ship in v1 or defer?** (Leaning: defer to a
   follow-up; ranking boost is the core value.)

---

## 8. Suggested execution order

1. **Phase A** (schema) → build → commit.
2. **Phase B** (write path + MCP) → build → commit.
3. **Phase C** (ranking) → build → commit.
4. **Phase D** (consolidation) → build → commit.
5. **Phase E** (relationship profile) → build → commit.
6. **Phase F** (backfill) → run → verify.
7. Rebuild Docker, restart, smoke-test with `memex8 slumber trigger` + a live `memex8_remember`.

Each phase is independently verifiable. Verify build after each before committing
(per the memex8 dev workflow).