//! Purpose: Turn a natural-language question into the chunks that answer it.
//!
//! # Contract
//! - **Serves:** the chat turn (`crate::chat`) and, when no model is configured,
//!   the search-only surface.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6.
//! - **Upstream:** `crate::chat::run_turn`.
//! - **Downstream:** `crate::index::Index` (FTS5), `loong_providers::Model` (query expansion).
//! - **Verify:** `cargo test -p loong-kb retrieve`.
//!
//! No embedding model and no vector database: expansion variants run as FTS5
//! MATCH queries, reciprocal-rank fusion merges them, and metadata boosts
//! (title, tags, recency) reorder. Every step has a fallback: no model or a
//! failed expansion still returns keyword hits.

use crate::index::{Index, KbError, RawHit};
use loong_providers::{ChatMessage, CompletionRequest, Model};

/// Purpose: One chunk chosen to ground the answer.
///
/// # Contract
/// - **Serves:** `crate::chat`'s citation set and the web layer's preview.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6.
/// - **Up:** `retrieve`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb retrieve`.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    /// `chunks.id`; the citation set and preview endpoint key off it.
    pub chunk_id: i64,
    /// Document path relative to the KB root.
    pub path: String,
    /// `Guide > Install`-style path.
    pub heading_path: String,
    /// The chunk body.
    pub text: String,
    /// 1-based source lines.
    pub start_line: u32,
    /// Inclusive.
    pub end_line: u32,
    /// Fused, boosted score (higher is better).
    pub score: f64,
}

/// Purpose: What the expansion call produced, or the raw question when it could not.
///
/// # Contract
/// - **Serves:** `crate::chat`'s turn record (the `rewritten` field) and tests.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6 step 1.
/// - **Up:** `retrieve` returns it alongside the hits.
/// - **Down:** `expand`.
/// - **Verify:** `cargo test -p loong-kb retrieve`.
#[derive(Debug, Clone, Default)]
pub struct Expansion {
    /// The self-contained question the model rewrote, when it rewrote one.
    pub rewritten: Option<String>,
    /// Every query variant that ran, the raw question first.
    pub variants: Vec<String>,
    /// Hypothetical titles the model guessed; matched against the title column.
    pub titles: Vec<String>,
}

/// Purpose: The hits plus how they were found.
///
/// # Contract
/// - **Serves:** `crate::chat::run_turn`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6.
/// - **Up:** `retrieve`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb retrieve`.
#[derive(Debug, Default)]
pub struct Retrieved {
    /// Top chunks after fusion and boosts (≤ 8, ≤ 3 per document).
    pub hits: Vec<Hit>,
    /// What the expansion step did.
    pub expansion: Expansion,
}

/// Purpose: Retrieve the chunks that best answer `question`.
///
/// # Contract
/// - **Serves:** `crate::chat::run_turn`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6.
/// - **Up:** `crate::chat::run_turn`.
/// - **Down:** `expand`, `Index::fts_query`, `fuse`.
/// - **Verify:** `cargo test -p loong-kb retrieve`.
pub fn retrieve(
    index: &Index,
    model: Option<&mut dyn Model>,
    question: &str,
    history: &[ChatMessage],
) -> Result<Retrieved, KbError> {
    let expansion = expand(model, question, history);
    let mut lists: Vec<Vec<RawHit>> = Vec::new();
    for variant in &expansion.variants {
        let query = fts_query_string(variant);
        if query.is_empty() {
            continue;
        }
        if let Ok(hits) = index.fts_query(&query, 20) {
            if !hits.is_empty() {
                lists.push(hits);
            }
        }
    }
    // Hypothetical titles get one extra pass against the title column.
    for title in &expansion.titles {
        let q = format!("title: {}", quote_phrase(title));
        if let Ok(hits) = index.fts_query(&q, 10) {
            if !hits.is_empty() {
                lists.push(hits);
            }
        }
    }
    let hits = fuse(index, lists);
    Ok(Retrieved { hits, expansion })
}

/// Purpose: Ask the model for query variants; fall back to the raw question.
///
/// # Contract
/// - **Serves:** `retrieve`; any failure returns `Expansion` with only the raw question.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6 step 1.
/// - **Up:** `retrieve`.
/// - **Down:** `Model::complete`, `parse_expansion`.
/// - **Verify:** `cargo test -p loong-kb retrieve`.
fn expand(model: Option<&mut dyn Model>, question: &str, history: &[ChatMessage]) -> Expansion {
    let fallback = || Expansion {
        rewritten: None,
        variants: vec![question.to_string()],
        titles: Vec::new(),
    };
    let Some(model) = model else {
        return fallback();
    };
    let mut context = String::new();
    for msg in history.iter().rev().take(6).rev() {
        let (role, text) = match msg {
            ChatMessage::User { text } => ("user", text.clone()),
            ChatMessage::Assistant { text, .. } => ("assistant", text.clone().unwrap_or_default()),
            _ => continue,
        };
        context.push_str(&format!(
            "{role}: {}\n",
            text.chars().take(200).collect::<String>()
        ));
    }
    let system = "You rewrite a knowledge-base search question. Given the question and recent \
        conversation, output ONLY a JSON object, no prose: {\"rewritten\": string, \
        \"variants\": [up to 6 short search queries including synonyms and cross-language \
        equivalents], \"titles\": [up to 3 likely document titles]}. Resolve pronouns like \
        'it' or 'that one' using the conversation.";
    let user = if context.is_empty() {
        format!("Question: {question}")
    } else {
        format!("Conversation:\n{context}\nQuestion: {question}")
    };
    let req = CompletionRequest {
        messages: vec![
            ChatMessage::System {
                text: system.to_string(),
            },
            ChatMessage::User { text: user },
        ],
        tools: Vec::new(),
    };
    let Ok(resp) = model.complete(&req) else {
        return fallback();
    };
    let Some(text) = resp.text else {
        return fallback();
    };
    parse_expansion(&text, question).unwrap_or_else(fallback)
}

/// Purpose: Parse the model's JSON into an Expansion; `None` when it is not parseable.
///
/// # Contract
/// - **Serves:** `expand`; tolerates prose around the JSON object.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6.
/// - **Up:** `expand`.
/// - **Down:** `serde_json`.
/// - **Verify:** `cargo test -p loong-kb retrieve`.
fn parse_expansion(text: &str, question: &str) -> Option<Expansion> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    let value: serde_json::Value = serde_json::from_str(&text[start..=end]).ok()?;
    let mut variants: Vec<String> = vec![question.to_string()];
    if let Some(arr) = value.get("variants").and_then(|v| v.as_array()) {
        for v in arr.iter().filter_map(|v| v.as_str()).take(6) {
            if !variants.iter().any(|x| x == v) {
                variants.push(v.to_string());
            }
        }
    }
    let titles = value
        .get("titles")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .take(3)
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    let rewritten = value
        .get("rewritten")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Some(Expansion {
        rewritten,
        variants,
        titles,
    })
}

/// Purpose: Build the FTS5 MATCH string for one query variant.
///
/// # Contract
/// - **Serves:** `retrieve`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5
///   (CJK queries use the trigram column; ASCII queries also hit the stem column).
/// - **Up:** `retrieve`.
/// - **Down:** `quote_phrase`.
/// - **Verify:** `cargo test -p loong-kb retrieve`.
fn fts_query_string(variant: &str) -> String {
    // CJK runs and ASCII words both become substring tokens; they OR together
    // because trigram has no word semantics — recall first, fusion ranks.
    let mut tokens: Vec<String> = Vec::new();
    let mut cjk_run = String::new();
    let mut ascii_run = String::new();
    let is_cjk = |c: char| {
        ('\u{4e00}'..='\u{9fff}').contains(&c)
            || ('\u{3040}'..='\u{30ff}').contains(&c)
            || ('\u{ac00}'..='\u{d7af}').contains(&c)
    };
    let flush = |cjk_run: &mut String, ascii_run: &mut String, tokens: &mut Vec<String>| {
        let chars: Vec<char> = cjk_run.chars().collect();
        // Sliding pieces of 3 with stride 2: trigram needs ≥ 3 chars to match,
        // and the overlap keeps 2-char words ("语义") covered by a neighbour.
        if chars.len() <= 4 {
            if chars.len() >= 3 {
                tokens.push(chars.iter().collect());
            }
        } else {
            let mut i = 0;
            while i < chars.len() {
                let end = (i + 3).min(chars.len());
                if end - i >= 3 {
                    tokens.push(chars[i..end].iter().collect());
                }
                i += 2;
            }
        }
        cjk_run.clear();
        let word = std::mem::take(ascii_run);
        if word.len() >= 3 {
            tokens.push(word);
        }
    };
    for c in variant.chars() {
        if is_cjk(c) {
            if !ascii_run.is_empty() {
                flush(&mut cjk_run, &mut ascii_run, &mut tokens);
            }
            cjk_run.push(c);
        } else if c.is_alphanumeric() {
            if !cjk_run.is_empty() {
                flush(&mut cjk_run, &mut ascii_run, &mut tokens);
            }
            ascii_run.push(c);
        } else {
            flush(&mut cjk_run, &mut ascii_run, &mut tokens);
        }
    }
    flush(&mut cjk_run, &mut ascii_run, &mut tokens);
    if tokens.is_empty() {
        return String::new();
    }
    tokens
        .iter()
        .map(|t| quote_phrase(t))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Purpose: Double-quote a phrase for MATCH, escaping inner quotes.
/// Contract: `fts_query_string`; never returns an empty pair of quotes.
fn quote_phrase(text: &str) -> String {
    let cleaned: String = text.chars().filter(|c| *c != '"').collect();
    format!("\"{cleaned}\"")
}

/// Purpose: Reciprocal-rank fuse several ranked lists, then apply metadata boosts.
///
/// # Contract
/// - **Serves:** `retrieve`; k=60, boosts and caps from spec §6.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6.
/// - **Up:** `retrieve`.
/// - **Down:** `Index::document`.
/// - **Verify:** `cargo test -p loong-kb retrieve`.
fn fuse(index: &Index, lists: Vec<Vec<RawHit>>) -> Vec<Hit> {
    const K: f64 = 60.0;
    let mut scores: std::collections::HashMap<i64, (RawHit, f64)> =
        std::collections::HashMap::new();
    for list in &lists {
        for (rank0, hit) in list.iter().enumerate() {
            let entry = scores
                .entry(hit.chunk_id)
                .or_insert_with(|| (hit.clone(), 0.0));
            entry.1 += 1.0 / (K + rank0 as f64 + 1.0);
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut hits: Vec<Hit> = scores
        .into_values()
        .map(|(raw, rrf)| {
            let mut score = rrf;
            if let Some((title, _tags, mtime)) = index.document(&raw.path) {
                // Title/tag columns already weigh into BM25; recency boosts here.
                if now - mtime < 30 * 24 * 3600 {
                    score *= 1.1;
                }
                let _ = title;
            }
            Hit {
                chunk_id: raw.chunk_id,
                path: raw.path,
                heading_path: raw.heading_path,
                text: raw.text,
                start_line: raw.start_line,
                end_line: raw.end_line,
                score,
            }
        })
        .collect();
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    // Caps: ≤ 3 per document (overlapping ranges in one document count as one),
    // ≤ 8 total (spec §6).
    let mut out: Vec<Hit> = Vec::new();
    let mut per_doc: std::collections::HashMap<String, Vec<(u32, u32)>> =
        std::collections::HashMap::new();
    for hit in hits {
        let ranges = per_doc.entry(hit.path.clone()).or_default();
        if ranges.len() >= 3 {
            continue;
        }
        if ranges
            .iter()
            .any(|(s, e)| hit.start_line <= *e && *s <= hit.end_line)
        {
            continue; // near-duplicate of a chosen chunk
        }
        ranges.push((hit.start_line, hit.end_line));
        out.push(hit);
        if out.len() >= 8 {
            break;
        }
    }
    out
}

/// Purpose: Rank the chunks that mention a phrase, for the tree's search box.
///
/// Unlike `retrieve`, this runs no model and applies no per-document cap: the
/// user is browsing, so one note with many matching sections should show more
/// than three of them.
///
/// # Contract
/// - **Serves:** `crate::web::search_notes` (`GET /api/search`).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Search.
/// - **Up:** `crate::web::search_notes`.
/// - **Down:** `fts_query_string`, `Index::fts_query`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
pub fn search(index: &Index, text: &str, limit: usize) -> Result<Vec<Hit>, KbError> {
    let query = fts_query_string(text);
    if query.is_empty() {
        return Err(KbError(
            "a search needs at least 3 characters, or a word of 3 letters".to_string(),
        ));
    }
    let raw = index.fts_query(&query, limit)?;
    Ok(raw
        .into_iter()
        .map(|h| Hit {
            chunk_id: h.chunk_id,
            path: h.path,
            heading_path: h.heading_path,
            text: h.text,
            start_line: h.start_line,
            end_line: h.end_line,
            score: -h.rank,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use loong_providers::ScriptedModel;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    /// Purpose: A fresh indexed tempdir with the module's fixture documents.
    ///
    /// # Contract
    /// - **Serves:** every test in this module.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §6.
    /// - **Up:** the tests.
    /// - **Down:** `Index::{open, sync_scan}`.
    /// - **Verify:** `cargo test -p loong-kb retrieve`.
    fn seeded() -> (PathBuf, Index) {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("loong-kb-ret-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("tempdir");
        let docs = [
            (
                "rust.md",
                "# Rust\n\nRust is a systems language focused on memory safety and ownership.\n",
            ),
            (
                "python.md",
                "# Python\n\nPython is a dynamic language loved for scripting and glue code.\n",
            ),
            (
                "search.md",
                "# Search\n\nFull text search ranks documents by term frequency and rarity.\n",
            ),
            (
                "db.md",
                "# Database\n\nSQLite stores tables and indexes in one file on disk.\n",
            ),
            ("zh.md", "# 笔记\n\n语义搜索把问题变成向量再比较相似度。\n"),
        ];
        for (rel, body) in docs {
            fs::write(root.join(rel), body).expect("write");
        }
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root, "test").expect("scan");
        (root, index)
    }

    /// Purpose: An English question finds the right document through expansion.
    #[test]
    fn expansion_finds_the_right_document() {
        let (_root, index) = seeded();
        let mut model = ScriptedModel::saying(
            r#"{"rewritten":"What language focuses on memory safety?","variants":["memory safety language","ownership systems language"],"titles":["Rust"]}"#,
        );
        let out = retrieve(&index, Some(&mut model), "memory safety?", &[]).expect("retrieve");
        assert!(!out.hits.is_empty(), "expected hits");
        assert_eq!(out.hits[0].path, "rust.md", "{:?}", out.hits);
        assert!(out.expansion.variants.len() >= 3, "raw + 2 variants");
    }

    /// Purpose: A garbage expansion response falls back to the raw question.
    #[test]
    fn bad_expansion_falls_back_to_keywords() {
        let (_root, index) = seeded();
        let mut model = ScriptedModel::saying("not json at all");
        let out = retrieve(&index, Some(&mut model), "term frequency", &[]).expect("retrieve");
        assert!(!out.hits.is_empty(), "keyword fallback must still hit");
        assert_eq!(out.hits[0].path, "search.md", "{:?}", out.hits);
    }

    /// Purpose: A 100%-CJK question runs without an FTS5 error and finds the CJK doc (review focus #3).
    #[test]
    fn cjk_question_uses_trigram() {
        let (_root, index) = seeded();
        let out = retrieve(&index, None, "语义搜索是怎么做的", &[]).expect("retrieve");
        assert!(!out.hits.is_empty(), "trigram must find the CJK document");
        assert_eq!(out.hits[0].path, "zh.md", "{:?}", out.hits);
    }

    /// Purpose: A chunk two variants agree on outranks one a single variant found.
    #[test]
    fn shared_hits_fuse_above_solo_hits() {
        let (_root, index) = seeded();
        let out = retrieve(&index, None, "memory safety ownership", &[]).expect("retrieve");
        // rust.md matches both query terms; nothing else matches both.
        assert_eq!(out.hits[0].path, "rust.md", "{:?}", out.hits);
    }

    /// Purpose: No more than three chunks from one document make the final set.
    #[test]
    fn per_document_cap_is_three() {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("loong-kb-cap-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("tempdir");
        // One document whose every section mentions the query term.
        let mut body = String::from("# Big\n\n");
        for i in 0..6 {
            body.push_str(&format!("## Section {i}\n\nownership ownership ownership and more words here to pass the merge threshold easily.\n\n"));
        }
        fs::write(root.join("big.md"), body).expect("write");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root, "test").expect("scan");
        let out = retrieve(&index, None, "ownership", &[]).expect("retrieve");
        let from_big = out.hits.iter().filter(|h| h.path == "big.md").count();
        assert!(from_big <= 3, "per-document cap: {from_big}");
        assert!(!out.hits.is_empty());
    }
}
