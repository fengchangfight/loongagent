//! Purpose: One chat turn: retrieve, answer with citations, validate, record.
//!
//! # Contract
//! - **Serves:** the web chat loop — everything between a user message and the
//!   rendered answer with its citation chips.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §7.
//! - **Upstream:** `crate::web`'s WebSocket loop.
//! - **Downstream:** `crate::retrieve`, `crate::session::SessionStore`,
//!   `loong_providers::Model`.
//! - **Verify:** `cargo test -p loong-kb chat`.
//!
//! Citations are the trust boundary: the model may only cite chunk numbers it
//! was given, and any marker outside `1..=N` is stripped before the answer is
//! stored or shown (spec §7; review focus #4). When nothing was retrieved the
//! model answers from general knowledge, self-declares, and cites nothing.

use crate::index::{Index, KbError};
use crate::retrieve::{self, Hit};
use crate::session::{Record, SessionStore};
use loong_providers::{ChatMessage, CompletionRequest, Model};

/// Purpose: The outcome of one turn: the answer and its grounding.
///
/// # Contract
/// - **Serves:** the web layer, which renders `answer` and the citation chips.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §7.
/// - **Up:** `run_turn`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb chat`.
#[derive(Debug, Default)]
pub struct Turn {
    /// The answer text with validated citation markers.
    pub answer: String,
    /// The chunks the turn retrieved, citation number = position + 1.
    pub hits: Vec<Hit>,
    /// Citation numbers (1-based into `hits`) the validated answer kept.
    pub citations: Vec<usize>,
    /// The rewritten question, when expansion rewrote one.
    pub rewritten: Option<String>,
    /// Whether the turn had any retrieved chunks to ground on.
    pub had_hits: bool,
}

/// Purpose: Which part of a turn is running; sent as a `stage` frame (spec §8).
///
/// # Contract
/// - **Serves:** the page's thinking bubble, which must never sit silent.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `run_turn`, `crate::web`'s WS loop.
/// - **Down:** none.
/// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
#[derive(Clone, Copy, Debug)]
pub enum Stage {
    /// Looking things up: search, including the query-expansion model call.
    Retrieving,
    /// The answer model is being called; text follows.
    Answering,
}

impl Stage {
    /// Purpose: The name the wire and the page use.
    ///
    /// # Contract
    /// - **Serves:** the `stage` frame and the page's label lookup.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `crate::web`'s forwarding loop.
    /// - **Down:** none.
    /// - **Verify:** `cargo test -p loong-kb --test web_smoke`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Stage::Retrieving => "retrieving",
            Stage::Answering => "answering",
        }
    }
}

/// Purpose: Run one question through retrieval and cited answering.
///
/// # Contract
/// - **Serves:** `crate::web`'s WS loop; `on_stage` reports progress, `on_delta`
///   receives streamed text as it arrives.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §7, §8.
/// - **Up:** `crate::web`.
/// - **Down:** `crate::retrieve::retrieve`, `Model::complete_streaming`, `SessionStore::append`.
/// - **Verify:** `cargo test -p loong-kb chat`.
pub fn run_turn(
    index: &Index,
    store: &SessionStore,
    session_id: &str,
    mut model: Option<&mut dyn Model>,
    question: &str,
    on_stage: &mut dyn FnMut(Stage),
    on_delta: &mut dyn FnMut(&str),
) -> Result<Turn, KbError> {
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    };
    // History feeds both the expansion (pronoun resolution) and the answer prompt.
    let history_records = store.history(session_id)?;
    let history: Vec<ChatMessage> = history_records
        .iter()
        .rev()
        .take(10)
        .rev()
        .filter_map(|r| match r {
            Record::User { content, .. } => Some(ChatMessage::User {
                text: content.clone(),
            }),
            Record::Assistant { content, .. } => Some(ChatMessage::Assistant {
                text: Some(content.clone()),
                tool_calls: Vec::new(),
            }),
        })
        .collect();

    // The model drives both expansion (inside retrieve) and answering; the two
    // uses are sequential reborrows of the same &mut.
    on_stage(Stage::Retrieving);
    let retrieved = match model.as_mut() {
        Some(m) => retrieve::retrieve(index, Some(&mut **m), question, &history)?,
        None => retrieve::retrieve(index, None, question, &history)?,
    };

    let had_hits = !retrieved.hits.is_empty();
    let mut context = String::new();
    for (i, hit) in retrieved.hits.iter().enumerate() {
        context.push_str(&format!(
            "[{}] ({} — {})\n{}\n\n",
            i + 1,
            hit.path,
            hit.heading_path,
            hit.text
        ));
    }
    let user_prompt = if had_hits {
        format!("Knowledge-base chunks:\n\n{context}Question: {question}")
    } else {
        format!(
            "No knowledge-base chunks matched this question. Question: {question}\n\n\
             Say that nothing in the knowledge base matched, then answer from your \
             general knowledge if you can — clearly marked as general knowledge, \
             with no citations."
        )
    };

    let answer = match model {
        Some(model) => {
            let mut messages = vec![ChatMessage::System {
                text: answer_system_prompt().to_string(),
            }];
            messages.extend(history.iter().cloned());
            messages.push(ChatMessage::User { text: user_prompt });
            let req = CompletionRequest {
                messages,
                tools: Vec::new(),
            };
            on_stage(Stage::Answering);
            // Stream, don't collect: the page must see the answer as it is
            // written (spec §8). `complete_streaming` is a *preview* by contract,
            // so the authoritative text stays `resp.text`, which citation
            // validation below cleans up.
            let resp = model
                .complete_streaming(&req, on_delta)
                .map_err(|e| KbError(e.to_string()))?;
            resp.text.unwrap_or_default()
        }
        None => {
            // No provider configured: the caller shows the hits without synthesis.
            String::new()
        }
    };
    let (cleaned, citations) = validate_citations(&answer, retrieved.hits.len());
    // Record number + file together: the number is what the text says, the file
    // is what a reloaded page renders. Recording a bare chunk id loses both (the
    // reported "only an id after F5" bug).
    let sources = citations
        .iter()
        .filter_map(|n| {
            retrieved
                .hits
                .get(n - 1)
                .map(|h| crate::session::CitationSource {
                    n: *n,
                    chunk_id: h.chunk_id,
                    path: h.path.clone(),
                    heading_path: h.heading_path.clone(),
                })
        })
        .collect();
    store.append(
        session_id,
        &Record::User {
            content: question.to_string(),
            ts: now(),
        },
    )?;
    store.append(
        session_id,
        &Record::Assistant {
            content: cleaned.clone(),
            sources,
            retrieved: retrieved.hits.iter().map(|h| h.chunk_id).collect(),
            rewritten: retrieved.expansion.rewritten.clone(),
            ts: now(),
        },
    )?;
    Ok(Turn {
        answer: cleaned,
        hits: retrieved.hits,
        citations,
        rewritten: retrieved.expansion.rewritten,
        had_hits,
    })
}

/// Purpose: Validate `[n]` markers against the retrieved set: keep 1..=N, strip the rest.
///
/// # Contract
/// - **Serves:** `run_turn`, before the answer is stored or shown.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §7
///   (out-of-range citations are stripped and logged).
/// - **Up:** `run_turn`.
/// - **Down:** no calls; pure text processing.
/// - **Verify:** `cargo test -p loong-kb chat`.
pub fn validate_citations(answer: &str, n_chunks: usize) -> (String, Vec<usize>) {
    let mut kept: Vec<usize> = Vec::new();
    let mut out = String::with_capacity(answer.len());
    let chars: Vec<char> = answer.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            // Parse "[digits]" — anything else passes through untouched.
            let mut j = i + 1;
            let mut digits = String::new();
            while j < chars.len() && chars[j].is_ascii_digit() {
                digits.push(chars[j]);
                j += 1;
            }
            if j < chars.len() && chars[j] == ']' && !digits.is_empty() {
                if let Ok(n) = digits.parse::<usize>() {
                    if n >= 1 && n <= n_chunks {
                        if !kept.contains(&n) {
                            kept.push(n);
                        }
                        out.push_str(&format!("[{n}]"));
                        i = j + 1;
                        continue;
                    }
                    // Out of range: strip the marker entirely.
                    i = j + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    kept.sort_unstable();
    (out, kept)
}

/// Purpose: The system prompt the answering model runs under (spec §7).
/// Contract: `run_turn`; kept in one place so the rules stay reviewable.
fn answer_system_prompt() -> &'static str {
    "You answer questions using the user's personal knowledge base. You are given \
     numbered chunks from it. Rules:\n\
     1. Answer from the chunks. After each claim that comes from a chunk, cite it \
     as [n] with the chunk's number.\n\
     2. Never invent a citation number; only use numbers of chunks you were given.\n\
     3. If the chunks do not contain the answer, say so plainly, then you may \
     answer from your general knowledge — but state clearly that this part is not \
     from the knowledge base, and give it no citations.\n\
     4. Answer in the user's language."
}

#[cfg(test)]
mod tests {
    use super::*;
    use loong_providers::ScriptedModel;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    /// Purpose: A fresh indexed tempdir + session store per test.
    ///
    /// # Contract
    /// - **Serves:** this module's tests; one document about Rust.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §7.
    /// - **Up:** the tests.
    /// - **Down:** `Index::{open, sync_scan}`, `SessionStore::new`.
    /// - **Verify:** `cargo test -p loong-kb chat`.
    fn seeded() -> (PathBuf, Index, SessionStore) {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("loong-kb-chat-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("tempdir");
        fs::write(
            root.join("rust.md"),
            "# Rust\n\nRust is a systems language focused on memory safety and ownership guarantees.\n",
        )
        .expect("write");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root, "test").expect("scan");
        let store = SessionStore::new(&root).expect("store");
        (root, index, store)
    }

    /// Purpose: An out-of-range citation is stripped; valid ones stay (review focus #4).
    #[test]
    fn out_of_range_citations_are_stripped() {
        let (clean, kept) =
            validate_citations("Rust is fast [1]. Also [9]! See [2] and [1] again.", 2);
        assert_eq!(clean, "Rust is fast [1]. Also ! See [2] and [1] again.");
        assert_eq!(kept, vec![1, 2]);
    }

    /// Purpose: A turn cites the chunk the model referenced and records both messages.
    #[test]
    fn turn_cites_and_records() {
        let (_root, index, store) = seeded();
        let session = store.create().expect("create");
        // First call: query expansion (JSON). Second call: the answer with citations.
        let mut model = ScriptedModel::new(vec![
            loong_providers::CompletionResponse {
                text: Some(
                    r#"{"rewritten":"memory safety?","variants":["memory safety"],"titles":[]}"#
                        .to_string(),
                ),
                tool_calls: Vec::new(),
                usage: Default::default(),
            },
            loong_providers::CompletionResponse {
                text: Some("Rust guarantees memory safety [1]. Also [9].".to_string()),
                tool_calls: Vec::new(),
                usage: Default::default(),
            },
        ]);
        let mut deltas: Vec<String> = Vec::new();
        let mut stages: Vec<&'static str> = Vec::new();
        let turn = run_turn(
            &index,
            &store,
            &session.id,
            Some(&mut model),
            "memory safety",
            &mut |s| stages.push(s.as_str()),
            &mut |d| deltas.push(d.to_string()),
        )
        .expect("turn");
        assert_eq!(turn.citations, vec![1], "{:?}", turn);
        assert!(turn.had_hits);
        assert!(!turn.answer.contains("[9]"), "stripped: {}", turn.answer);
        // Progress is reported in order, before the answer text (spec §8).
        assert_eq!(stages, vec!["retrieving", "answering"], "{stages:?}");
        let history = store.history(&session.id).expect("history");
        assert_eq!(history.len(), 2, "user + assistant");
    }

    /// Purpose: With no hits, the turn reports had_hits=false and keeps no citations.
    #[test]
    fn no_hits_means_no_citations() {
        let (_root, index, store) = seeded();
        let session = store.create().expect("create");
        let mut model = ScriptedModel::saying("I could not find this in your knowledge base.");
        let turn = run_turn(
            &index,
            &store,
            &session.id,
            Some(&mut model),
            "quantum entanglement zebra crossings",
            &mut |_| {},
            &mut |_| {},
        )
        .expect("turn");
        assert!(!turn.had_hits, "{:?}", turn);
        assert!(turn.citations.is_empty());
    }
}
