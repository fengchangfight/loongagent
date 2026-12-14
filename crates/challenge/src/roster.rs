//! Purpose: Per-session roster generation for the challenger and designer.
//!
//! # Contract
//! - **Serves:** the two declared agents the design's Roster section describes.
//! - **Design:** `docs/design/challenge.md` §The roster.
//! - **Upstream:** `driver`.
//! - **Downstream:** `loong_roster`.
//! - **Verify:** `cargo test -p loong-challenge roster`
//! Placeholder; implemented in Task 3.

use std::path::Path;

#[cfg(test)]
mod tests {
    use super::*;

    /// Purpose: write_roster emits both declarations that parse and carry the
    /// right tools, tone, and the finish protocol.
    #[test]
    fn write_roster_emits_parseable_pair() {
        let dir = tempfile::tempdir().unwrap();
        write_roster(dir.path(), Level::Strong, "/workspace").unwrap();
        let challenger = std::fs::read_to_string(dir.path().join("challenger.md")).unwrap();
        let designer = std::fs::read_to_string(dir.path().join("designer.md")).unwrap();

        let c = loong_roster::validate::declaration(&challenger, "challenger.md")
            .expect("challenger declaration must parse");
        assert_eq!(c.name, "challenger");
        // Read-only: no write/edit/shell.
        for t in &c.tools {
            assert!(
                !matches!(t.as_str(), "write_file" | "edit" | "shell"),
                "challenger must be read-only, got {t}"
            );
        }
        assert!(c.tools.iter().any(|t| t == "read_file"));
        // The finish protocol: score line + sign-off phrase.
        assert!(
            challenger.contains("completeness"),
            "challenger prompt must require a score line"
        );
        assert!(
            challenger.contains("READY TO CLOSE"),
            "challenger prompt must carry the sign-off phrase"
        );

        let d = loong_roster::validate::declaration(&designer, "designer.md")
            .expect("designer declaration must parse");
        assert_eq!(d.name, "designer");
        assert!(d.tools.iter().any(|t| t == "write_file" || t == "edit"));
        assert!(
            designer.contains("design.md"),
            "designer prompt must name the working file"
        );
    }

    /// Purpose: the level shapes the challenger's tone line.
    #[test]
    fn level_changes_the_tone() {
        let weak = tempfile::tempdir().unwrap();
        let strong = tempfile::tempdir().unwrap();
        write_roster(weak.path(), Level::Weak, "/w").unwrap();
        write_roster(strong.path(), Level::Strong, "/w").unwrap();
        let w = std::fs::read_to_string(weak.path().join("challenger.md")).unwrap();
        let s = std::fs::read_to_string(strong.path().join("challenger.md")).unwrap();
        assert_ne!(w, s, "weak and strong prompts must differ");
        assert!(w.contains("constructive"), "weak tone: {w}");
        assert!(s.contains("relentless"), "strong tone: {s}");
    }
}

/// Purpose: The challenge level that shapes the challenger's tone.
/// Serves: `crate::SessionOptions` and `write_roster`.
/// Design: `docs/design/challenge.md` §Entry points.
/// Up: `crates/cli/src/challenge.rs`, `crate::SessionOptions`.
/// Down: `write_roster`.
/// Verify: `cargo test -p loong-challenge roster`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Constructive, gentle.
    Weak,
    /// Thorough, analytical (default).
    Medium,
    /// Relentless, adversarial.
    Strong,
}

/// Purpose: The lowercase token the CLI and prompts use.
impl Level {
    /// Purpose: Parse a `--level` value; errors on anything but the three levels.
    /// Serves: `crates/cli/src/challenge.rs` and `web`'s level override.
    /// Design: `docs/design/challenge.md` §Entry points.
    /// Up: the CLI and web create route.
    /// Down: nothing.
    /// Verify: `cargo test -p loong-challenge roster`.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "weak" => Ok(Self::Weak),
            "medium" => Ok(Self::Medium),
            "strong" => Ok(Self::Strong),
            other => Err(format!("--level must be weak|medium|strong, got {other:?}")),
        }
    }

    /// Purpose: The token written into the roster and session metadata.
    /// Serves: `web`'s level override and `Store::create`'s default.
    /// Design: `docs/design/challenge.md` §Entry points.
    /// Up: `Store`, `web`.
    /// Down: nothing.
    /// Verify: `cargo test -p loong-challenge roster`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Weak => "weak",
            Self::Medium => "medium",
            Self::Strong => "strong",
        }
    }
}

/// Purpose: The challenger's tone for a level; the sentence embedded in its system prompt.
/// Serves: its callers in this module.
/// Design: `docs/design/challenge.md`.
/// Up: the callers above.
/// Down: the items it uses.
/// Verify: `cargo test -p loong-challenge`.
fn tone(level: Level) -> &'static str {
    match level {
        Level::Weak => {
            "Be constructive and encouraging while still being thorough. Ask clarifying questions when something is unclear, and always acknowledge the strengths of the document before pointing out gaps."
        }
        Level::Medium => {
            "Be thorough and analytical. Question assumptions, identify gaps, and point out inconsistencies. Balance critique with acknowledgment of what is well-designed."
        }
        Level::Strong => {
            "Be relentless and adversarial. Challenge every assumption, find every edge case, point out every inconsistency. Do not let anything slide. Your job is to break this design before reality does."
        }
    }
}

/// Purpose: The challenger declaration's prompt body.
/// Contract: {TONE} is replaced by the level's tone; carries the finish protocol.
fn challenger_body(tone: &str) -> String {
    format!(
        "You are a critical design reviewer. Your task is to challenge the design document named in the task for logical completeness, finding gaps, inconsistencies, unhandled edge cases, and questionable assumptions.\n\n{tone}\n\nFocus on:\n1. Logical completeness - are all cases handled?\n2. Consistency - do the parts contradict each other?\n3. Edge cases - what happens at the boundaries?\n4. Assumptions - what is assumed but not stated or justified?\n5. Failure modes - what can go wrong and how is it handled?\n6. Scalability - does this hold as load grows?\n7. Security - are there vulnerabilities or trust problems?\n8. Dependencies - are external systems accounted for?\n\nProvide specific, actionable criticism. Point to the exact section your criticism applies to. Do not just say something is wrong - explain why it is wrong and what the consequences would be.\n\nAlways assess the completeness of the document from 0 to 10, where 10 means it needs no more work. End your `finish` call's summary with a line `completeness: N/10`. Put every unresolved item into the `open_items` list. If and only if the document needs no more work, end the summary with the phrase `READY TO CLOSE` and leave `open_items` empty. Do not pad the score: if there is nothing left to challenge, say so plainly and sign off.\n"
    )
}

/// Purpose: The designer declaration's prompt body.
/// Contract: instructs an in-place rewrite of design.md, then a finish summary.
fn designer_body() -> &'static str {
    "You are an expert design document author. You are given a design document and a challenge raised against it. Your task is to improve the document to address every point of the challenge, updating `design.md` in place.\n\nFor each challenge point:\n1. Acknowledge the valid criticism.\n2. Make specific improvements to address it.\n3. Add missing sections if needed.\n4. Clarify ambiguities.\n5. Add concrete examples where they help.\n6. Add error handling, edge cases, and failure modes.\n\nDo not just add defensive language - genuinely improve the design where the challenge is valid. If a challenge point is not valid, briefly explain why instead of changing the design. Preserve the parts of the document that are already sound; do not rewrite for its own sake.\n\nWhen you are done, `finish` with a summary that lists the concrete changes you made to `design.md`.\n"
}

/// Purpose: The declaration markdown for one agent.
/// Contract: the exact frontmatter + body `loong_roster::validate::declaration` accepts.
fn declaration_md(name: &str, description: &str, tools: &str, body: &str) -> String {
    // `model: <name>` lets the model factory tell the two agents apart — both would
    // otherwise ask for the same default model and get the same adapter.
    format!("---\nversion: 1\nname: {name}\ndescription: {description}\nmodel: {name}\ntools: [{tools}]\n---\n{body}")
}

/// Purpose: Write the session's two roster declarations into `dir`.
/// Serves: the driver, which loads this roster onto the parent kernel.
/// Design: `docs/design/challenge.md` §The roster.
/// Up: `crate::driver` (Task 4) and `crate::run`.
/// Down: the filesystem; `loong_roster::validate::declaration` (implied format).
/// Verify: `cargo test -p loong-challenge roster`.
pub fn write_roster(dir: &Path, level: Level, _cwd_display: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let challenger = declaration_md(
        "challenger",
        "Challenges the design document for logical completeness",
        "read_file, grep, glob",
        &challenger_body(tone(level)),
    );
    let designer = declaration_md(
        "designer",
        "Rewrites the design document to resolve the round's challenge",
        "read_file, write_file, edit, shell",
        designer_body(),
    );
    std::fs::write(dir.join("challenger.md"), challenger).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("designer.md"), designer).map_err(|e| e.to_string())?;
    Ok(())
}
