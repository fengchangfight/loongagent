//! Purpose: The round driver: spawn/collect the challenger and designer over one kernel.
//!
//! # Contract
//! - **Serves:** the round loop the design's Round-loop section describes.
//! - **Design:** `docs/design/challenge.md` §The round loop.
//! - **Upstream:** `web`.
//! - **Downstream:** `loong_kernel`, `store`, `roster`.
//! - **Verify:** `cargo test -p loong-challenge driver`
//!
//! The driver owns one parent kernel session per challenge session and turns
//! a human decision into the next half-round: spawn the challenger, collect
//! its artifact, persist it; on continue, spawn the designer, collect, diff
//! `design.md`. The program never judges the document — it only parses the
//! challenger's `completeness: N/10` score line and the `READY TO CLOSE`
//! sign-off phrase out of the artifact's summary.

use crate::store::Session;

/// Purpose: What the challenger handed back, parsed for the program.
/// Serves: the web layer's decision bar and the round loop.
/// Design: `docs/design/challenge.md` §The roster.
/// Up: `Driver::run_challenger`.
/// Down: `parse_challenger`.
/// Verify: `cargo test -p loong-challenge driver`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChallengerOutcome {
    /// The challenger's prose summary (the challenge text).
    pub summary: String,
    /// The unresolved items the challenger listed.
    pub open_items: Vec<String>,
    /// The parsed `completeness: N/10` score, if present.
    pub score: Option<u8>,
    /// Whether the summary ended with the `READY TO CLOSE` sign-off phrase.
    pub signed_off: bool,
}

/// Purpose: What the designer handed back.
/// Serves: the web layer's diff view.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: `Driver::run_designer`.
/// Down: `unified_diff`.
/// Verify: `cargo test -p loong-challenge driver`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesignerOutcome {
    /// The designer's summary of what it changed.
    pub summary: String,
    /// The unified diff applied to `design.md` this round (empty if none).
    pub diff: String,
}

/// Purpose: Parse the challenger's artifact summary and open items.
/// Serves: `Driver::run_challenger`.
/// Design: `docs/design/challenge.md` §The roster (the finish protocol).
/// Up: `Driver::run_challenger`.
/// Down: nothing.
/// Verify: `cargo test -p loong-challenge driver`.
pub fn parse_challenger(summary: &str, open_items: Vec<String>) -> ChallengerOutcome {
    let score = summary.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.strip_prefix("completeness:")?;
        let num = rest.trim().strip_suffix("/10").unwrap_or(rest.trim());
        num.trim().parse::<u8>().ok()
    });
    let signed_off = summary.contains("READY TO CLOSE");
    ChallengerOutcome {
        summary: summary.to_string(),
        open_items,
        score,
        signed_off,
    }
}

/// Purpose: A unified diff of two texts, or an empty string when identical.
/// Serves: `Driver::run_designer`.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: `Driver::run_designer`.
/// Down: nothing (hand-rolled; no external diff crate).
/// Verify: `cargo test -p loong-challenge driver`.
pub fn unified_diff(old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut out = String::from("--- a/design.md\n+++ b/design.md\n");
    // A minimal longest-common-subsequence diff, good enough for documents of
    // this size; each maximal run of changes becomes one hunk.
    let table = lcs_table(&old_lines, &new_lines);
    let mut hunks = Vec::new();
    collect_hunks(&table, &old_lines, &new_lines, 0, 0, &mut hunks);
    for hunk in hunks {
        out.push_str(&hunk);
    }
    out
}

/// Purpose: The LCS lengths table over two line slices; table[i][j] = LCS length of old[i..], new[j..].
/// Serves: its callers in this module.
/// Design: `docs/design/challenge.md`.
/// Up: the callers above.
/// Down: the items it uses.
/// Verify: `cargo test -p loong-challenge`.
fn lcs_table(old: &[&str], new: &[&str]) -> Vec<Vec<usize>> {
    let mut t = vec![vec![0; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            t[i][j] = if old[i] == new[j] {
                t[i + 1][j + 1] + 1
            } else {
                t[i + 1][j].max(t[i][j + 1])
            };
        }
    }
    t
}

/// Purpose: Walk the LCS table emitting one `@@` hunk per changed run; context ' ', removals '-', additions '+'.
/// Serves: its callers in this module.
/// Design: `docs/design/challenge.md`.
/// Up: the callers above.
/// Down: the items it uses.
/// Verify: `cargo test -p loong-challenge`.
fn collect_hunks(
    t: &[Vec<usize>],
    old: &[&str],
    new: &[&str],
    mut i: usize,
    mut j: usize,
    out: &mut Vec<String>,
) {
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            i += 1;
            j += 1;
        } else {
            // Start of a changed run: gather consecutive non-equal region.
            let mut removed = Vec::new();
            let mut added = Vec::new();
            loop {
                let more_old = i < old.len() && (j >= new.len() || old[i] != new[j]);
                let advanced = if more_old && (j >= new.len() || t[i + 1][j] >= t[i][j + 1]) {
                    removed.push(old[i]);
                    i += 1;
                    true
                } else if j < new.len() && (i >= old.len() || old[i] != new[j]) {
                    added.push(new[j]);
                    j += 1;
                    true
                } else {
                    false
                };
                if !advanced {
                    break;
                }
                if i < old.len() && j < new.len() && old[i] == new[j] {
                    break;
                }
            }
            let mut hunk = format!(
                "@@ -{} +{} @@\n",
                i - removed.len() + 1,
                j - added.len() + 1
            );
            for line in &removed {
                hunk.push_str(&format!("-{line}\n"));
            }
            for line in &added {
                hunk.push_str(&format!("+{line}\n"));
            }
            out.push(hunk);
        }
    }
    while i < old.len() {
        out.push(format!("@@ -{} +{} @@\n-{}\n", i + 1, j + 1, old[i]));
        i += 1;
    }
    while j < new.len() {
        out.push(format!("@@ -{} +{} @@\n+{}\n", i + 1, j + 1, new[j]));
        j += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Purpose: a summary with a score line yields its score.
    #[test]
    fn parses_score_line() {
        let o = parse_challenger("Some critique.\ncompleteness: 7/10\n", vec![]);
        assert_eq!(o.score, Some(7));
        assert!(!o.signed_off);
    }

    /// Purpose: the sign-off phrase sets signed_off only when present.
    #[test]
    fn sign_off_requires_the_phrase() {
        let signed = parse_challenger("All good.\nREADY TO CLOSE\ncompleteness: 10/10", vec![]);
        assert!(signed.signed_off);
        assert_eq!(signed.score, Some(10));

        // No phrase -> not signed off, even with empty open_items.
        let not = parse_challenger("completeness: 10/10", vec![]);
        assert!(!not.signed_off);

        // The phrase with open items still reports them.
        let with_items = parse_challenger("Almost.\nREADY TO CLOSE", vec!["leftover".to_string()]);
        assert!(with_items.signed_off);
        assert_eq!(with_items.open_items, vec!["leftover".to_string()]);
    }

    /// Purpose: a missing score line yields no score.
    #[test]
    fn missing_score_line_is_none() {
        let o = parse_challenger("no score here", vec![]);
        assert_eq!(o.score, None);
    }

    /// Purpose: identical texts produce an empty diff.
    #[test]
    fn identical_texts_have_empty_diff() {
        assert_eq!(unified_diff("a\nb\n", "a\nb\n"), "");
    }

    /// Purpose: a changed line appears as a - and + pair.
    #[test]
    fn changed_line_is_a_hunk() {
        let diff = unified_diff("one\ntwo\nthree\n", "one\nTWO\nthree\n");
        assert!(diff.contains("-two"), "{diff}");
        assert!(diff.contains("+TWO"), "{diff}");
        assert!(diff.starts_with("--- a/design.md"), "{diff}");
    }

    /// Purpose: an appended line is an addition.
    #[test]
    fn appended_line_is_an_addition() {
        let diff = unified_diff("one\n", "one\ntwo\n");
        assert!(diff.contains("+two"), "{diff}");
        let removal = diff
            .lines()
            .any(|l| l.starts_with('-') && !l.starts_with("---"));
        assert!(!removal, "no removal line expected: {diff}");
    }
}

/// Purpose: One challenge session's parent kernel, driven half-round at a time.
/// Serves: `web`'s start/decide routes.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: `web`.
/// Down: `loong_kernel::{Kernel, KernelConfig, ModelFactory}`, `crate::roster`, `crate::store`.
/// Verify: `cargo test -p loong-challenge driver`.
pub struct Driver {
    /// The session being driven (its directory is the kernel's workspace).
    session: Session,
    /// The parent kernel the two agents are spawned on.
    kernel: loong_kernel::Kernel,
}

/// Purpose: Build the parent kernel's config for a session.
/// Serves: `Driver::new`.
/// Design: `docs/design/challenge.md` §The round loop.
/// Up: `Driver::new`.
/// Down: `loong_kernel::KernelConfig`.
/// Verify: `cargo test -p loong-challenge driver`.
fn parent_config(session: &Session, roster: loong_roster::Roster) -> loong_kernel::KernelConfig {
    let mut config = loong_kernel::KernelConfig::new(session.dir.clone());
    config.roster = Some(roster);
    // The page is the only human, and it cannot answer a mid-turn approval; both
    // agents are shaped to need none (challenger reads, designer writes inside the
    // session directory, which the write lease covers).
    config.no_human = true;
    config
}

/// Purpose: Load the session's roster into a value.
/// Serves: `Driver::new`.
/// Design: `docs/design/challenge.md` §The roster.
/// Up: `Driver::new`.
/// Down: `crate::roster::write_roster`, `loong_roster::source`.
/// Verify: `cargo test -p loong-challenge driver`.
fn load_roster(
    session: &Session,
    level: crate::roster::Level,
) -> Result<loong_roster::Roster, String> {
    let roster_dir = session.dir.join("roster");
    crate::roster::write_roster(&roster_dir, level, &session.dir.display().to_string())?;
    let declarations =
        loong_roster::source::load_dir(&roster_dir, loong_roster::Source::Path(roster_dir.clone()))
            .map_err(|errors| {
                errors
                    .iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            })?;
    let sources = vec![loong_roster::Source::Path(roster_dir)];
    loong_roster::source::materialize(declarations, sources).map_err(|errors| {
        errors
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("; ")
    })
}

/// Purpose: The next round number: the count of `rounds/*-challenge.json` plus one.
/// Serves: its callers in this module.
/// Design: `docs/design/challenge.md`.
/// Up: the callers above.
/// Down: the items it uses.
/// Verify: `cargo test -p loong-challenge`.
fn next_round(session: &Session) -> u32 {
    let rounds = session.dir.join("rounds");
    let count = std::fs::read_dir(&rounds)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_str()
                        .map(|n| n.ends_with("-challenge.json"))
                        .unwrap_or(false)
                })
                .count() as u32
        })
        .unwrap_or(0);
    count + 1
}

/// Purpose: Append one event line to the session's `events.jsonl`.
/// Serves: `run_challenger` and `run_designer`.
/// Design: `docs/design/challenge.md` §Session layout (the log download).
/// Up: the run methods.
/// Down: the filesystem.
/// Verify: `cargo test -p loong-challenge driver`.
fn log_event(session: &Session, event: &serde_json::Value) -> Result<(), String> {
    use std::io::Write;
    let path = session.dir.join("events.jsonl");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let line = serde_json::to_string(event).map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| format!("cannot append {}: {e}", path.display()))
}

impl Driver {
    /// Purpose: Open the parent kernel for a session, with the session's roster.
    /// Serves: `web`.
    /// Design: `docs/design/challenge.md` §The round loop.
    /// Up: `web`.
    /// Down: `parent_config`, `load_roster`, `Kernel::create_with_models`.
    /// Verify: `cargo test -p loong-challenge driver`.
    ///
    /// `factory_override` lets a test inject scripted models for both agents;
    /// `None` builds the profile's models (wired in the web task).
    pub fn new(
        session: Session,
        level: crate::roster::Level,
        factory_override: Option<loong_kernel::turn::ModelFactory>,
    ) -> Result<Self, String> {
        let roster = load_roster(&session, level)?;
        let config = parent_config(&session, roster);
        let log = session.dir.join("kernel/parent.jsonl");
        std::fs::create_dir_all(log.parent().unwrap()).map_err(|e| e.to_string())?;
        let factory =
            factory_override.ok_or_else(|| "no model factory wired yet (Task 5)".to_string())?;
        // The parent itself never talks to a model — it only spawns and collects —
        // but `create_with_models` wants a model set; the factory supplies it.
        let parent_model = factory("default")?;
        let kernel = loong_kernel::Kernel::create_with_models(
            &log,
            config,
            vec![("default".to_string(), parent_model)],
        )
        .map_err(|e| e.to_string())?
        .with_model_factory(factory);
        Ok(Self { session, kernel })
    }

    /// Purpose: Run the challenger for the next round and persist its artifact.
    /// Serves: `web`'s start/continue.
    /// Design: `docs/design/challenge.md` §The round loop.
    /// Up: `web`.
    /// Down: `Kernel::spawn_child`, `Kernel::collect_child`, `parse_challenger`.
    /// Verify: `cargo test -p loong-challenge driver`.
    pub fn run_challenger(&mut self, follow_up: Option<&str>) -> Result<ChallengerOutcome, String> {
        let round = next_round(&self.session);
        let document = std::fs::read_to_string(self.session.dir.join("design.md"))
            .map_err(|e| format!("cannot read design.md: {e}"))?;
        let mut task = format!(
            "Round {round}. Challenge this design document for logical completeness.\n\n```markdown\n{document}\n```\n"
        );
        if let Some(follow) = follow_up {
            if !follow.trim().is_empty() {
                task.push_str(&format!("\nThe reviewer adds this follow-up: {follow}\n"));
            }
        }
        let handle = self
            .kernel
            .spawn_child("challenger", &task)
            .map_err(|e| e.to_string())?;
        let artifact = self
            .kernel
            .collect_child(&handle.session_id)
            .map_err(|e| e.to_string())?;
        let outcome = parse_challenger(&artifact.summary, artifact.open_items.clone());
        let path = self
            .session
            .dir
            .join(format!("rounds/{round}-challenge.json"));
        let body = serde_json::to_string_pretty(&serde_json::json!({
            "round": round,
            "summary": outcome.summary,
            "open_items": outcome.open_items,
            "score": outcome.score,
            "signed_off": outcome.signed_off,
        }))
        .map_err(|e| e.to_string())?;
        std::fs::write(&path, body).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        log_event(
            &self.session,
            &serde_json::json!({
                "kind": "challenge",
                "round": round,
                "score": outcome.score,
                "signed_off": outcome.signed_off,
                "open_items": outcome.open_items.len(),
            }),
        )?;
        Ok(outcome)
    }

    /// Purpose: Run the designer against a challenge text and persist the diff.
    /// Serves: `web`'s continue.
    /// Design: `docs/design/challenge.md` §The round loop.
    /// Up: `web`.
    /// Down: `Kernel::spawn_child`, `Kernel::collect_child`, `unified_diff`.
    /// Verify: `cargo test -p loong-challenge driver`.
    pub fn run_designer(&mut self, challenge_text: &str) -> Result<DesignerOutcome, String> {
        // The designer answers the challenge just persisted, so it carries that round's
        // number — `next_round` would already point past it.
        let round = next_round(&self.session).saturating_sub(1).max(1);
        let before = std::fs::read_to_string(self.session.dir.join("design.md"))
            .map_err(|e| format!("cannot read design.md: {e}"))?;
        let task = format!(
            "Round {round}. Improve `design.md` to resolve this challenge, editing it in place.\n\n{challenge_text}\n"
        );
        let handle = self
            .kernel
            .spawn_child("designer", &task)
            .map_err(|e| e.to_string())?;
        let artifact = self
            .kernel
            .collect_child(&handle.session_id)
            .map_err(|e| e.to_string())?;
        let after = std::fs::read_to_string(self.session.dir.join("design.md"))
            .map_err(|e| format!("cannot read design.md: {e}"))?;
        let diff = unified_diff(&before, &after);
        let path = self.session.dir.join(format!("rounds/{round}-design.diff"));
        std::fs::write(&path, &diff)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        log_event(
            &self.session,
            &serde_json::json!({
                "kind": "design",
                "round": round,
                "changed": !diff.is_empty(),
                "summary": artifact.summary,
            }),
        )?;
        Ok(DesignerOutcome {
            summary: artifact.summary,
            diff,
        })
    }
}
