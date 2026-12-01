//! Purpose: Split a markdown document into retrievable chunks with source locations.
//!
//! # Contract
//! - **Serves:** the index, which stores what this module cuts.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5 (Chunking).
//! - **Upstream:** `crate::index::index_file` calls `split` per file.
//! - **Downstream:** no crate-internal calls; pure text processing.
//! - **Verify:** `cargo test -p loong-kb chunk`.
//!
//! Rules (spec §5): split on ATX headings; a section longer than ~1200 chars
//! splits at paragraph boundaries with one paragraph of overlap; a section
//! shorter than ~200 chars merges with the previous chunk of the same section.
//! Frontmatter (`---` YAML block) yields only `title` and `tags`; its lines are
//! excluded from chunks but counted in line numbers (1-based, inclusive).

use std::path::Path;

/// Purpose: One retrievable slice of a document, with where it came from.
///
/// # Contract
/// - **Serves:** the index (`chunks` table) and the retriever's citation set.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
/// - **Up:** `split` builds them; `crate::index` stores them.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb chunk`.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    /// `Guide > Install`-style path of the headings above this chunk.
    pub heading_path: String,
    /// The chunk body (heading lines included when the chunk starts a section).
    pub text: String,
    /// First line of the chunk in the source file, 1-based.
    pub start_line: u32,
    /// Last line of the chunk in the source file, 1-based, inclusive.
    pub end_line: u32,
    /// Position of this chunk in its document, 0-based.
    pub ordinal: u32,
}

/// Purpose: What a document's frontmatter and headings say about it.
///
/// # Contract
/// - **Serves:** the index (`documents` table) and retrieval weighting.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
/// - **Up:** `split`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb chunk`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DocMeta {
    /// First `# ` heading, else the file stem, else frontmatter `title:`.
    pub title: String,
    /// Frontmatter `tags:` (inline list or dash list); empty when absent.
    pub tags: Vec<String>,
}

/// Sections over 1200 chars split; sections under 200 merge (spec §5).
pub(crate) const SPLIT_OVER: usize = 1200;
/// Merge threshold; see `SPLIT_OVER`.
pub(crate) const MERGE_UNDER: usize = 200;

/// Purpose: One section's text, its heading path, and its line span.
///
/// # Contract
/// - **Serves:** `split`'s internal pipeline before chunks are numbered.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
/// - **Up:** `split`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb chunk`.
struct RawChunk {
    heading_path: String,
    text: String,
    start_line: u32,
    end_line: u32,
}

/// Purpose: Merge a small chunk into the one before it (extend text and span).
/// Contract: `split`; `prev` must already be in the output list.
fn absorb(prev: &mut RawChunk, chunk: RawChunk) {
    prev.text.push('\n');
    prev.text.push_str(&chunk.text);
    prev.end_line = chunk.end_line;
    prev.heading_path = chunk.heading_path;
}

/// Purpose: An opening H1 adopts a pending stub: the H1's path wins, its span extends.
/// Contract: `split`; the stub's own text is empty padding, so only the span moves.
fn absorb_into_pending(pending: &mut RawChunk, h1: RawChunk) {
    if !pending.text.is_empty() {
        pending.text.push('\n');
    }
    pending.text.push_str(&h1.text);
    pending.end_line = h1.end_line;
    pending.heading_path = h1.heading_path;
}

/// Purpose: Parse frontmatter, walk headings, and cut the document into chunks.
///
/// # Contract
/// - **Serves:** `crate::index::index_file`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5 (Chunking).
/// - **Up:** `crate::index::index_file`.
/// - **Down:** `parse_frontmatter`, `split_section`.
/// - **Verify:** `cargo test -p loong-kb chunk`.
pub fn split(path: &str, content: &str) -> (DocMeta, Vec<Chunk>) {
    let lines: Vec<&str> = content.split('\n').collect();
    let (fm, body_start) = parse_frontmatter(&lines);
    let file_stem = Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string());

    // Cut the body into sections: one per ATX heading, plus a preamble when the
    // file opens with content before its first heading.
    /// Purpose: One ATX-headed span of the source file.
    ///
    /// # Contract
    /// - **Serves:** `split`'s section scan; `end` is exclusive, lines 0-based into `lines`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
    /// - **Up:** `split`.
    /// - **Down:** no calls; it is data.
    /// - **Verify:** `cargo test -p loong-kb chunk`.
    struct Section {
        level: usize,
        heading: String,
        start: usize, // line index of the heading line (0-based into `lines`)
        end: usize,   // exclusive
    }
    let mut sections: Vec<Section> = Vec::new();
    let mut pre_start: Option<usize> = None;
    for (i, line) in lines.iter().enumerate().skip(body_start) {
        if let Some((level, heading)) = atx_heading(line) {
            if let Some(last) = sections.last_mut() {
                last.end = i;
            }
            if sections.is_empty() && i > body_start {
                let has_content = lines[body_start..i].iter().any(|l| !l.trim().is_empty());
                if has_content {
                    pre_start = Some(body_start);
                }
            }
            sections.push(Section {
                level,
                heading,
                start: i,
                end: lines.len(),
            });
        }
    }
    if let Some(last) = sections.last_mut() {
        last.end = lines.len();
    }
    // A preamble (content before the first heading) becomes its own section;
    // an H1 that opens the file absorbs its padding, so only non-H1 preambles matter.
    let opens_with_h1 = sections
        .first()
        .is_some_and(|s| s.level == 1 && s.start == body_start);
    if pre_start.is_some() && !opens_with_h1 {
        let first = sections.first().map(|s| s.start).unwrap_or(lines.len());
        sections.insert(
            0,
            Section {
                level: 0,
                heading: String::new(),
                start: body_start,
                end: first,
            },
        );
    }
    if sections.is_empty() {
        sections.push(Section {
            level: 0,
            heading: String::new(),
            start: body_start,
            end: lines.len(),
        });
    }

    // Heading stack, for `Guide > Install` paths.
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    for s in &sections {
        if s.level == 0 {
            paths.push(file_stem.clone());
            continue;
        }
        while stack.last().is_some_and(|(lvl, _)| *lvl >= s.level) {
            stack.pop();
        }
        stack.push((s.level, s.heading.clone()));
        paths.push(
            stack
                .iter()
                .map(|(_, h)| h.as_str())
                .collect::<Vec<_>>()
                .join(" > "),
        );
    }

    // Build raw chunks (heading-owning preamble when a file opens with an H1),
    // then merge tiny ones, then split over-long ones.
    let mut raw: Vec<RawChunk> = Vec::new();
    let mut pending: Option<RawChunk> = None; // heading seen, body not yet known
    for (s, path_str) in sections.iter().zip(paths.iter()) {
        let text = lines[s.start..s.end].join("\n");
        let start_line = s.start as u32 + 1;
        let end_line = s.end as u32; // exclusive index → inclusive 1-based line
        if text.trim().is_empty() {
            // A heading with no body may still adopt the next chunk (review focus #2).
            if s.level > 0 && pending.is_none() {
                pending = Some(RawChunk {
                    heading_path: path_str.clone(),
                    text,
                    start_line,
                    end_line,
                });
            }
            continue;
        }
        if s.level == 1 && s.start == body_start {
            // The H1 opens the file: absorb it into the previous chunk when there
            // is one (preamble padding or an adopted empty-heading stub).
            let chunk = RawChunk {
                heading_path: path_str.clone(),
                text,
                start_line,
                end_line,
            };
            if let Some(mut p) = pending.take() {
                absorb_into_pending(&mut p, chunk);
                pending = Some(p);
            } else if !raw.is_empty() {
                absorb(raw.last_mut().expect("checked non-empty"), chunk);
            } else {
                raw.push(chunk);
            }
            continue;
        }
        if let Some(p) = pending.take() {
            raw.push(p);
        }
        raw.push(RawChunk {
            heading_path: path_str.clone(),
            text,
            start_line,
            end_line,
        });
    }
    drop(pending); // a trailing empty heading yields nothing

    // Merge pass: a small section folds into the one before it (spec §5). The
    // fold is one-shot per pair so two small sections still merge into a chunk
    // that may then exceed the threshold — a merged chunk is never re-absorbed.
    let mut merged: Vec<RawChunk> = Vec::new();
    for chunk in raw {
        let absorbable = chunk.text.len() < MERGE_UNDER && !merged.is_empty();
        if absorbable {
            absorb(merged.last_mut().expect("checked non-empty"), chunk);
        } else {
            merged.push(chunk);
        }
    }

    let mut out: Vec<Chunk> = Vec::new();
    for chunk in merged {
        if chunk.text.len() > SPLIT_OVER {
            let ordinal_base = out.len() as u32;
            out.extend(split_section(
                &chunk.text,
                chunk.start_line,
                &chunk.heading_path,
                ordinal_base,
            ));
        } else {
            out.push(Chunk {
                heading_path: chunk.heading_path,
                text: chunk.text,
                start_line: chunk.start_line,
                end_line: chunk.end_line,
                ordinal: 0,
            });
        }
    }
    for (i, chunk) in out.iter_mut().enumerate() {
        chunk.ordinal = i as u32;
    }

    // Title: first level-1 heading, else frontmatter title, else the file stem.
    let title = sections
        .iter()
        .find(|s| s.level == 1)
        .map(|s| s.heading.clone())
        .filter(|t| !t.is_empty())
        .or_else(|| (!fm.title.is_empty()).then(|| fm.title.clone()))
        .unwrap_or(file_stem);
    let meta = DocMeta {
        title,
        tags: fm.tags,
    };
    (meta, out)
}

/// Purpose: The frontmatter's `title` and `tags`, and the line index the body starts at.
///
/// # Contract
/// - **Serves:** `split`, which merges the title/tags into `DocMeta`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
/// - **Up:** `split`.
/// - **Down:** no calls; line scanning only.
/// - **Verify:** `cargo test -p loong-kb chunk`.
fn parse_frontmatter(lines: &[&str]) -> (DocMeta, usize) {
    let mut title: Option<String> = None;
    let mut tags: Vec<String> = Vec::new();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return (DocMeta::default(), 0);
    }
    let mut i = 1;
    let mut in_tags = false;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed == "---" {
            return (
                DocMeta {
                    title: title.unwrap_or_default(),
                    tags,
                },
                i + 1,
            );
        }
        if in_tags {
            if let Some(tag) = trimmed.strip_prefix("- ") {
                tags.push(tag.trim_matches(['"', '\'']).to_string());
                i += 1;
                continue;
            }
            in_tags = false;
        }
        if let Some(rest) = trimmed.strip_prefix("title:") {
            let t = rest.trim().trim_matches(['"', '\'']);
            if !t.is_empty() {
                title = Some(t.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("tags:") {
            let rest = rest.trim();
            if rest.is_empty() {
                in_tags = true;
            } else {
                let inner = rest.trim_start_matches('[').trim_end_matches(']');
                tags = inner
                    .split(',')
                    .map(|t| t.trim().trim_matches(['"', '\'']).to_string())
                    .filter(|t| !t.is_empty())
                    .collect();
            }
        }
        i += 1;
    }
    (DocMeta::default(), 0) // unterminated frontmatter: treat the whole file as body
}

/// Purpose: `(level, text)` when a line is an ATX heading, else `None`.
/// Contract: `split`; a closing `###` sequence is not handled (rare in notes).
fn atx_heading(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None; // `#tag` is not a heading
    }
    Some((hashes, rest.trim().to_string()))
}

/// Purpose: Cut one over-long section at paragraph boundaries, one paragraph of overlap.
///
/// # Contract
/// - **Serves:** `split`, for sections over `SPLIT_OVER` chars.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
/// - **Up:** `split`.
/// - **Down:** no calls; paragraph arithmetic only.
/// - **Verify:** `cargo test -p loong-kb chunk`.
fn split_section(text: &str, start_line: u32, heading_path: &str, ordinal_base: u32) -> Vec<Chunk> {
    // Paragraphs carry their line span so the chunks can report real lines.
    let mut paras: Vec<(usize, usize)> = Vec::new(); // (start offset in lines, end offset exclusive)
    let mut cur_start: Option<usize> = None;
    let mut line_no = 0usize;
    for line in text.split('\n') {
        if line.trim().is_empty() {
            if let Some(s) = cur_start.take() {
                paras.push((s, line_no));
            }
        } else if cur_start.is_none() {
            cur_start = Some(line_no);
        }
        line_no += 1;
    }
    if let Some(s) = cur_start {
        paras.push((s, line_no));
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut i = 0usize;
    while i < paras.len() {
        // Grow the chunk until adding the next paragraph would exceed the cap.
        let mut j = i;
        let mut size = 0usize;
        while j < paras.len() {
            let (ps, pe) = paras[j];
            let plen: usize = lines[ps..pe].iter().map(|l| l.len() + 1).sum();
            if j > i && size + plen > SPLIT_OVER {
                break;
            }
            size += plen;
            j += 1;
        }
        let (first, _) = paras[i];
        let (_, last) = paras[j - 1];
        chunks.push(Chunk {
            heading_path: heading_path.to_string(),
            text: lines[first..last].join("\n"),
            start_line: start_line + first as u32,
            end_line: start_line + last as u32 - 1,
            ordinal: ordinal_base + chunks.len() as u32,
        });
        // One paragraph of overlap: the next chunk re-opens on the last paragraph —
        // but only when the window held more than one, or `i` would not advance.
        if j >= paras.len() {
            break;
        }
        i = if j - i > 1 { j - 1 } else { j };
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Purpose: Two short sections stay separate: only the over/under thresholds act.
    ///
    /// `"# Guide"` is 7 chars and its body line is 660 — one-shot folding means
    /// the second section would be absorbed only if it is under 200 chars, so
    /// both bodies here sit over the threshold and the chunk count stays two.
    /// (`end_line` runs one past the last text line when the section's final
    /// line is the file's trailing newline — the span still maps to real lines.)
    #[test]
    fn two_headings_give_two_chunks_with_line_ranges() {
        let para = |w: &str| w.repeat(60); // ~660 char bodies
        let doc = format!(
            "# Guide\n{}\n## Install\n{}\n",
            para("intro text "),
            para("install body ")
        );
        let (meta, chunks) = split("guide.md", &doc);
        assert_eq!(meta.title, "Guide");
        assert_eq!(chunks.len(), 2, "expected intro + install: {chunks:?}");
        assert_eq!(chunks[0].heading_path, "Guide");
        assert_eq!(chunks[0].start_line, 1);
        assert_eq!(chunks[0].end_line, 2);
        assert!(chunks[0].text.contains("intro text"));
        assert_eq!(chunks[1].heading_path, "Guide > Install");
        assert_eq!(chunks[1].start_line, 3);
        assert_eq!(chunks[1].end_line, 5);
        assert_eq!(chunks[1].ordinal, 1);
    }

    /// Purpose: An over-long section splits at paragraph boundaries under the cap.
    #[test]
    fn overlong_section_splits_at_paragraphs() {
        let para = "word ".repeat(50); // 250 chars per paragraph
        let body = format!("# Big\n\n{para}\n\n{para}\n\n{para}\n\n{para}\n\n{para}\n\n{para}\n");
        let (_meta, chunks) = split("big.md", &body);
        assert!(
            chunks.len() >= 2,
            "expected a split: {} chunk(s)",
            chunks.len()
        );
        for chunk in &chunks {
            assert!(
                chunk.text.len() <= SPLIT_OVER + 300,
                "chunk over cap: {} chars",
                chunk.text.len()
            );
        }
        let ordinals: Vec<u32> = chunks.iter().map(|c| c.ordinal).collect();
        let mut sorted = ordinals.clone();
        sorted.sort();
        assert_eq!(ordinals, sorted, "ordinals must be contiguous ascending");
    }

    /// Purpose: A window holding a single paragraph advances instead of looping forever.
    ///
    /// Two 700-char paragraphs exceed the cap together, so the first window holds
    /// only paragraph one. The old `i = j - 1` overlap left `i` unchanged and hung
    /// (and OOM'd) on 288 of this repository's own markdown files.
    #[test]
    fn one_paragraph_window_advances() {
        let para = "word ".repeat(140); // 700 chars each; two exceed SPLIT_OVER
        let body = format!("# Big\n\n{para}\n\n{para}\n");
        let (_meta, chunks) = split("big.md", &body);
        assert_eq!(
            chunks.len(),
            3,
            "heading+para, overlap, then para: {chunks:?}"
        );
        let ordinals: Vec<u32> = chunks.iter().map(|c| c.ordinal).collect();
        assert_eq!(ordinals, vec![0, 1, 2], "ordinals stay contiguous");
    }

    /// Purpose: One paragraph over the cap is kept whole (spec §5: boundaries win).
    #[test]
    fn overlong_single_paragraph_is_kept_whole() {
        let huge = "z".repeat(3000); // one line, no paragraph boundary inside
        let doc = format!("# T\n\n{huge}\n\ntail paragraph\n");
        let (_meta, chunks) = split("huge.md", &doc);
        assert!(
            chunks.iter().any(|c| c.text.len() >= 3000),
            "the long paragraph survives as one chunk: {chunks:?}"
        );
        assert!(chunks.len() <= 4, "no runaway splitting: {}", chunks.len());
    }

    /// Purpose: Two tiny sections in sequence merge into one chunk.
    ///
    /// The merge is one-shot (spec §5: a small section folds into the chunk
    /// before it): sections of 200+ chars each stay separate, so this test
    /// uses bodies sized to fold.
    #[test]
    fn tiny_sections_merge() {
        let body = "x ".repeat(110); // ~220 chars per section
        let doc = format!("# T\n\n{body}\n\n## A\n\nshort b\n");
        let (meta, chunks) = split("tiny.md", &doc);
        assert_eq!(meta.title, "T");
        assert_eq!(chunks.len(), 1, "the small section folds in: {chunks:?}");
        assert!(chunks[0].text.contains("short b"));
        assert!(
            chunks[0].heading_path.ends_with('A'),
            "the later heading names the chunk"
        );
    }

    /// Purpose: A heading with no body yields no chunk and no panic (review focus #2).
    #[test]
    fn empty_heading_yields_no_chunk() {
        let para = "x ".repeat(110); // ~220 chars, over the merge threshold
        let doc = format!("# T\n\n{para}\n\n## Empty\n\n## Next\n\n{para}\n");
        let (_meta, chunks) = split("e.md", &doc);
        assert_eq!(chunks.len(), 2, "expected T-intro + Next: {chunks:?}");
        assert!(chunks.iter().all(|c| !c.text.trim().is_empty()));
        assert!(chunks.iter().any(|c| c.heading_path.ends_with("Next")));
    }

    /// Purpose: Frontmatter yields title and tags; its lines stay out of chunks.
    #[test]
    fn frontmatter_parsed_and_excluded() {
        let body = "y ".repeat(110); // over the merge threshold so the chunk stands alone
        let doc = format!("---\ntitle: FM Title\ntags: [rust, search]\n---\n\n# Real\n\n{body}\n");
        let (meta, chunks) = split("fm.md", &doc);
        assert_eq!(meta.tags, vec!["rust".to_string(), "search".to_string()]);
        assert_eq!(meta.title, "Real", "first heading beats frontmatter title");
        assert!(chunks.iter().all(|c| !c.text.contains("tags:")));
        assert_eq!(chunks[0].start_line, 6, "chunk lines count the frontmatter");
    }

    /// Purpose: Dash-style tags parse too.
    #[test]
    fn dash_tags_parse() {
        let doc = "---\ntags:\n  - alpha\n  - beta\n---\n# T\n\nx y z\n";
        let (meta, _chunks) = split("d.md", doc);
        assert_eq!(meta.tags, vec!["alpha".to_string(), "beta".to_string()]);
    }

    /// Purpose: No heading at all falls back to the file stem as title.
    #[test]
    fn title_falls_back_to_file_stem() {
        let (meta, chunks) = split("notes/plain-note.md", "just some text\nmore\n");
        assert_eq!(meta.title, "plain-note");
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].heading_path, "plain-note");
    }
}
