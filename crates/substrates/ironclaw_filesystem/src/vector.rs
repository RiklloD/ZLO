//! Shared vector helpers used by every backend that serves
//! `Filter::VectorNearest`.
//!
//! Backends store embeddings as little-endian `f32` blobs under an
//! `IndexValue::Bytes` projection. Decoding and similarity scoring is
//! identical across backends; centralising the implementation here keeps the
//! three implementations from drifting (the in-memory, libSQL, and Postgres
//! backends each used to carry their own byte-identical copy).
//!
//! The SQL backends may additionally maintain an approximate
//! nearest-neighbour (ANN) side index for a declared
//! `IndexKind::Vector { dim }` (libSQL `libsql_vector_idx`, PostgreSQL
//! pgvector HNSW). The ANN index only *proposes* an oversampled candidate
//! set ([`ann_candidate_budget`]); every backend then scores candidates with
//! the same exact [`score_indexed_embedding`] and orders them with
//! [`rank_scored`], so the score, the tie-break, and which rows are
//! rankable at all are identical on the indexed and brute-force paths.

use std::collections::BTreeMap;

use ironclaw_host_api::path::VirtualPath;

use crate::{IndexKey, IndexValue, RecordVersion};

/// Which strategy a SQL backend uses to serve a top-level
/// [`Filter::VectorNearest`](crate::Filter::VectorNearest) query for a given
/// prefix, key, and query dimension. An operator and test diagnostic: the
/// plan never changes scores, ordering, or which rows are rankable — only
/// the ANN path's recall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VectorSearchPlan {
    /// An ANN side index proposes oversampled candidates which are then
    /// re-scored by exact cosine similarity.
    Ann,
    /// Every row under the prefix is scored by exact cosine similarity.
    BruteForce,
}

/// Candidate multiplier applied to the caller's `limit` when an ANN index
/// proposes candidates for exact re-scoring.
pub(crate) const ANN_OVERSAMPLE_FACTOR: u32 = 4;
/// Floor on the candidate set so small `limit`s still re-rank a useful pool.
pub(crate) const ANN_MIN_CANDIDATES: u32 = 64;
/// Ceiling on the candidate set. pgvector caps `hnsw.ef_search` at 1000; a
/// request whose `limit` alone exceeds this is served exactly by the
/// brute-force scan instead.
pub(crate) const ANN_MAX_CANDIDATES: u32 = 1000;

/// How many ANN candidates to fetch for a top-`limit` query, or `None` when
/// the request should be served by the exact brute-force scan.
pub(crate) fn ann_candidate_budget(limit: u32) -> Option<u32> {
    if limit == 0 || limit > ANN_MAX_CANDIDATES {
        return None;
    }
    Some(
        limit
            .saturating_mul(ANN_OVERSAMPLE_FACTOR)
            .clamp(ANN_MIN_CANDIDATES, ANN_MAX_CANDIDATES),
    )
}

/// A query embedding the ANN path can serve: non-empty, every component
/// finite, and non-zero magnitude. Anything else ranks nothing on the
/// brute-force path either ([`cosine_similarity`] returns `None`), and is
/// kept off the ANN path so a NaN never reaches a native vector parser.
pub(crate) fn ann_query_is_rankable(embedding: &[f32]) -> bool {
    !embedding.is_empty()
        && embedding.iter().all(|value| value.is_finite())
        && embedding.iter().any(|value| *value != 0.0)
}

/// Exact cosine score of the `IndexValue::Bytes` embedding stored under
/// `key`, or `None` when the row is not rankable against `embedding`.
pub(crate) fn score_indexed_embedding(
    indexed: &BTreeMap<IndexKey, IndexValue>,
    key: &IndexKey,
    embedding: &[f32],
) -> Option<f32> {
    let Some(IndexValue::Bytes(bytes)) = indexed.get(key) else {
        return None;
    };
    let stored = decode_embedding_blob(bytes)?;
    cosine_similarity(embedding, &stored)
}

/// Sort by descending cosine score, then ascending path for a stable
/// tie-breaker so equal-score rows truncate deterministically across runs
/// and across backends (the in-memory reference uses the same order), then
/// keep the top `limit`.
pub(crate) fn rank_scored(ranked: &mut Vec<(VirtualPath, RecordVersion, f32)>, limit: u32) {
    ranked.sort_by(|a, b| {
        b.2.partial_cmp(&a.2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.as_str().cmp(b.0.as_str()))
    });
    ranked.truncate(limit as usize);
}

/// Render a rankable query embedding as the `[a,b,c]` text both
/// `vector32(...)` (libSQL) and `::vector` (pgvector) parse. Rust's `f32`
/// `Display` is the shortest round-tripping decimal and never uses exponent
/// notation, so the native parser recovers the exact `f32`.
pub(crate) fn embedding_vector_literal(embedding: &[f32]) -> String {
    let mut out = String::with_capacity(embedding.len() * 10 + 2);
    out.push('[');
    for (index, value) in embedding.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&value.to_string());
    }
    out.push(']');
    out
}

/// Names of the backend-native objects that carry one declared vector
/// index's ANN side structure. Derived from the declaring prefix and the
/// spec name through [`sql_index_name`](crate::db::sql_index_name), so each
/// stays within PostgreSQL's identifier limit and distinct inputs never
/// collide.
pub(crate) struct AnnObjectNames {
    /// Side table: one row per rankable entry under the prefix.
    pub(crate) table: String,
    /// The native ANN index over the side table's embedding column.
    pub(crate) index: String,
    /// Sync trigger on `root_filesystem_entries` for `INSERT`.
    pub(crate) insert_trigger: String,
    /// Sync trigger on `root_filesystem_entries` for `UPDATE`.
    pub(crate) update_trigger: String,
    /// Sync trigger on `root_filesystem_entries` for `DELETE`.
    pub(crate) delete_trigger: String,
}

impl AnnObjectNames {
    pub(crate) fn new(prefix: &str, index_name: &str) -> Self {
        Self {
            table: crate::db::sql_index_name(prefix, &format!("{index_name}__annt")),
            index: crate::db::sql_index_name(prefix, &format!("{index_name}__anni")),
            insert_trigger: crate::db::sql_index_name(prefix, &format!("{index_name}__anni_ai")),
            update_trigger: crate::db::sql_index_name(prefix, &format!("{index_name}__anni_au")),
            delete_trigger: crate::db::sql_index_name(prefix, &format!("{index_name}__anni_ad")),
        }
    }
}

/// The ANN sync triggers splice the declaring prefix into DDL string
/// literals (trigger definitions have no parameter binding). Only build an
/// ANN side index for prefixes made of unambiguously literal-safe
/// characters; any other prefix keeps the exact brute-force scan.
pub(crate) fn ann_prefix_is_literal_safe(prefix: &str) -> bool {
    prefix
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '.' | '-'))
}

/// Decode a little-endian `f32` blob written by an `IndexValue::Bytes`
/// projection. Returns `None` if the blob is empty or has a length that
/// isn't a multiple of `f32`'s byte size.
pub(crate) fn decode_embedding_blob(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.is_empty() || !bytes.len().is_multiple_of(std::mem::size_of::<f32>()) {
        return None;
    }
    // `as_chunks` over `chunks_exact` (clippy `chunks_exact_to_as_chunks`,
    // enforced by CI's floating stable toolchain): the const chunk size gives
    // `[u8; 4]` arrays directly, so the per-element indexing disappears. The
    // remainder is empty by the multiple-of-size check above.
    Some(
        bytes
            .as_chunks::<{ std::mem::size_of::<f32>() }>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect(),
    )
}

/// Cosine similarity between two equal-length vectors. Returns `None` for
/// mismatched lengths, empty inputs, zero-magnitude vectors, or non-finite
/// scores (NaN / inf). Backends treat `None` as "no rank" and drop the
/// candidate from the result set.
pub(crate) fn cosine_similarity(left: &[f32], right: &[f32]) -> Option<f32> {
    if left.len() != right.len() || left.is_empty() {
        return None;
    }
    let mut dot = 0.0_f32;
    let mut left_norm = 0.0_f32;
    let mut right_norm = 0.0_f32;
    for (l, r) in left.iter().zip(right.iter()) {
        dot += l * r;
        left_norm += l * l;
        right_norm += r * r;
    }
    if left_norm <= 0.0 || right_norm <= 0.0 {
        return None;
    }
    let score = dot / (left_norm.sqrt() * right_norm.sqrt());
    if score.is_finite() { Some(score) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_rejects_misaligned_and_empty_blobs() {
        assert_eq!(decode_embedding_blob(&[]), None);
        assert_eq!(decode_embedding_blob(&[0u8, 1, 2]), None);
        let expected = vec![1.0_f32, -1.0];
        let bytes: Vec<u8> = expected.iter().flat_map(|f| f.to_le_bytes()).collect();
        assert_eq!(decode_embedding_blob(&bytes), Some(expected));
    }

    #[test]
    fn cosine_handles_zero_and_nan_inputs() {
        assert_eq!(cosine_similarity(&[], &[]), None);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 1.0]), None);
        assert_eq!(cosine_similarity(&[1.0], &[1.0, 2.0]), None);
        let identical = cosine_similarity(&[1.0, 0.0, 0.0], &[1.0, 0.0, 0.0]).unwrap();
        assert!((identical - 1.0).abs() < 1e-6);
    }

    #[test]
    fn ann_budget_oversamples_and_falls_back_past_the_cap() {
        assert_eq!(ann_candidate_budget(0), None);
        assert_eq!(ann_candidate_budget(1), Some(ANN_MIN_CANDIDATES));
        assert_eq!(ann_candidate_budget(50), Some(200));
        assert_eq!(ann_candidate_budget(400), Some(ANN_MAX_CANDIDATES));
        assert_eq!(
            ann_candidate_budget(ANN_MAX_CANDIDATES),
            Some(ANN_MAX_CANDIDATES)
        );
        assert_eq!(ann_candidate_budget(ANN_MAX_CANDIDATES + 1), None);
    }

    #[test]
    fn ann_query_rejects_unrankable_embeddings() {
        assert!(ann_query_is_rankable(&[0.5, -1.0]));
        assert!(!ann_query_is_rankable(&[]));
        assert!(!ann_query_is_rankable(&[0.0, 0.0]));
        assert!(!ann_query_is_rankable(&[f32::NAN, 1.0]));
        assert!(!ann_query_is_rankable(&[f32::INFINITY, 1.0]));
    }

    #[test]
    fn vector_literal_round_trips_f32() {
        let values = [1.0_f32, -0.1, 1e-10, 3.402_823_5e38, 0.333_333_34];
        let literal = embedding_vector_literal(&values);
        let parsed: Vec<f32> = serde_json::from_str(&literal).unwrap();
        assert_eq!(parsed, values);
        assert!(!literal.contains('e'), "no exponent notation: {literal}");
    }

    #[test]
    fn ann_object_names_are_distinct_and_bounded() {
        let long = "/memory/tenants/acme/users/someone/agents/agent/projects/project";
        let names = AnnObjectNames::new(long, "memory_chunks_embedding_0123456789abcdef");
        let all = [
            &names.table,
            &names.index,
            &names.insert_trigger,
            &names.update_trigger,
            &names.delete_trigger,
        ];
        for name in all {
            assert!(name.len() <= 62, "{name}");
        }
        let distinct: std::collections::BTreeSet<_> = all.iter().collect();
        assert_eq!(distinct.len(), all.len());
        assert!(ann_prefix_is_literal_safe(long));
        assert!(!ann_prefix_is_literal_safe("/memory/o'brien"));
    }
}
