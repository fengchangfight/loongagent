//! Purpose: Compose the two roster prompts — the parent's one-line catalogue and the child's whole system prompt.
//!
//! # Contract
//! - **Serves:** `Kernel::seat_system_prompt` (the catalogue) and `Kernel::spawn_child` (the child's prompt).
//! - **Design:** `docs/design/multi-agent.md` §3-§4.
//! - **Upstream:** `crates/kernel/src/turn/build.rs`, `crates/kernel/src/turn/agent.rs`.
//! - **Downstream:** `loong-roster`'s `Roster` and `Declaration`.
//! - **Verify:** `cargo test -p loong-kernel turn::roster_prompt`
//!
//! Two prompts, two disclosure rules (ADR-0006):
//!
//! - **The parent sees one line per agent** — name, description, and whether it writes.
//!   The body and the tool list stay out, because a catalogue of twenty agents that
//!   quoted twenty bodies would spend the parent's context on work it will not do.
//! - **The child sees its own declaration in full**, plus its caps as **numbers**. A cap
//!   the model can count against paces itself; the same cap kept secret is a wall it
//!   walks into.
//!
//! Both are pure functions over a value, so the "no roster, no change" test can compare
//! bytes rather than trust a flag.

use loong_roster::{Declaration, Roster};

/// Purpose: The parent's catalogue: one line per agent, and no body.
/// Serves: `Kernel::seat_system_prompt`, which appends it after the skills catalogue.
/// Design: `docs/design/multi-agent.md` §3.
/// Up: a materialized roster.
/// Down: the parent's pinned system prompt.
/// Verify: `cargo test -p loong-kernel turn::roster_prompt`.
pub fn catalogue(roster: &Roster) -> String {
    let mut out = String::from(
        "\n\nAgents you may delegate to are listed below as `/name — description (reads|writes)`. \
         An agent that writes takes the workspace write lease, so only one writes at a time. \
         Call `spawn` with a name and a task to start one, `collect` to wait for its artifact, \
         and `message` to add to the task of one that is still running. You cannot spawn an \
         agent that is not listed.\n\n",
    );
    for declaration in &roster.declarations {
        let access = if Roster::writes(declaration) {
            "writes"
        } else {
            "reads"
        };
        out.push_str(&format!(
            "- `{}` — {} ({access})\n",
            declaration.name, declaration.description
        ));
    }
    out
}

/// Purpose: One child's whole system prompt, from its declaration and the task it was given.
/// Serves: `Kernel::spawn_child`, which seats it as the child's first message.
/// Design: `docs/design/multi-agent.md` §4.
/// Up: a validated declaration and the parent's task text.
/// Down: the child's `Ledger` and `messages`.
/// Verify: `cargo test -p loong-kernel turn::roster_prompt`.
pub fn compose(declaration: &Declaration, task: &str) -> String {
    let knowledge = if declaration.knowledge.is_empty() {
        "the whole workspace".to_string()
    } else {
        declaration
            .knowledge
            .iter()
            .map(|p| format!("`{}`", p.display()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let tools = if declaration.tools.is_empty() {
        "none".to_string()
    } else {
        declaration
            .tools
            .iter()
            .map(|t| format!("`{t}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "You are `{name}`, a sub-agent in a loongagent session working in a user's workspace. \
         You were created with a task by the session's main agent, and your job is that task — \
         not the conversation it came from.\n\n\
         {description}\n\n\
         {body}\n\n\
         You may read: {knowledge}.\n\
         You may use these tools: {tools}.\n\
         You cannot spawn other agents, and no person is watching this session: a call that \
         would need approval is refused and recorded, so choose a path that needs none.\n\n\
         {caps}\n\n\
         Your task:\n\n{task}\n\n\
         End by calling `finish` with a summary of what you did, the files you wrote, and \
         anything you could not finish. If you do not call it, your last message becomes the \
         summary and the artifact is marked as derived.",
        name = declaration.name,
        description = declaration.description,
        body = declaration.body.trim(),
        caps = caps(declaration),
    )
}

/// Purpose: The caps as countable numbers, or one sentence saying there are none.
/// Serves: `compose`, so a child paces itself instead of meeting a silent wall.
/// Design: `docs/design/multi-agent.md` §4.
/// Up: a declaration's `limits`.
/// Down: the child's system prompt.
/// Verify: `cargo test -p loong-kernel turn::roster_prompt`.
fn caps(declaration: &Declaration) -> String {
    let mut parts = Vec::new();
    if let Some(tokens) = declaration.limits.tokens {
        parts.push(format!("{tokens} tokens"));
    }
    if let Some(steps) = declaration.limits.steps {
        parts.push(format!("{steps} steps"));
    }
    if let Some(messages) = declaration.limits.messages {
        parts.push(format!("{messages} messages from other agents"));
    }
    if parts.is_empty() {
        "You have no fixed budget: stop when the task is done.".to_string()
    } else {
        format!(
            "Caps you cannot exceed: {}. When one is reached your turn stops, so leave the \
             artifact in a state that is worth reading.",
            parts.join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loong_roster::{validate, Source};

    /// Purpose: A validator-refused declaration panics in a test, so a broken fixture is loud.
    /// Contract: `roster_prompt` test fixtures.
    fn declaration(text: &str) -> Declaration {
        validate::declaration(text, "<test>").unwrap_or_else(|e| {
            panic!(
                "fixture refused: {}",
                e.iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join(" | ")
            )
        })
    }

    /// Purpose: One reader and one writer, the pair the catalogue's access column is about.
    /// Contract: `roster_prompt` test fixtures.
    fn roster() -> Roster {
        let reader = declaration(
            "---\nversion: 1\nname: critic\ndescription: Finds what does not hold up\ntools: [read_file]\nmay_message: [writer, main]\n---\nCriticise the document named in the task.\n",
        );
        let writer = declaration(
            "---\nversion: 1\nname: writer\ndescription: Rewrites what does not hold up\ntools: [read_file, edit]\nmay_message: [critic, main]\n---\nRewrite the document.\n",
        );
        loong_roster::source::materialize(vec![reader, writer], vec![Source::Inline])
            .expect("the pair is symmetric")
    }

    /// Purpose: Pins that the parent's catalogue is one line per agent, carrying the access column and no body.
    #[test]
    fn the_catalogue_is_one_line_per_agent() {
        let text = catalogue(&roster());
        assert!(
            text.contains("`critic` — Finds what does not hold up (reads)"),
            "{text}"
        );
        assert!(
            text.contains("`writer` — Rewrites what does not hold up (writes)"),
            "{text}"
        );
        assert!(text.contains("spawn"), "the verb is named: {text}");
        // The disclosure rule: a body would spend the parent's context on work it will
        // not do, so it must not be here.
        assert!(
            !text.contains("Criticise the document"),
            "no body in the catalogue: {text}"
        );
        assert!(
            !text.contains("read_file"),
            "no tool list in the catalogue: {text}"
        );
    }

    /// Purpose: Pins that a child's prompt carries its identity, task, limits and rules, and no room to delegate.
    #[test]
    fn a_child_prompt_carries_its_declaration_and_its_task() {
        let child = declaration(
            "---\nversion: 1\nname: critic\ndescription: Finds what does not hold up\ntools: [read_file, grep]\nknowledge: [docs/]\nlimits: { tokens: 40000, steps: 20 }\nmay_message: [main]\n---\nCriticise the document named in the task.\n",
        );
        let text = compose(&child, "review docs/design/multi-agent.md");

        assert!(text.contains("`critic`"), "{text}");
        assert!(text.contains("Finds what does not hold up"), "{text}");
        assert!(
            text.contains("Criticise the document named in the task."),
            "{text}"
        );
        assert!(
            text.contains("`docs/`"),
            "the knowledge root is named: {text}"
        );
        assert!(
            text.contains("`read_file`"),
            "the allowed tools are named: {text}"
        );
        assert!(
            text.contains("40000 tokens") && text.contains("20 steps"),
            "{text}"
        );
        assert!(text.contains("review docs/design/multi-agent.md"), "{text}");
        assert!(text.contains("`finish`"), "{text}");
        assert!(
            text.contains("cannot spawn") && text.contains("refused"),
            "a child must know it cannot delegate and cannot ask: {text}"
        );
        // A cap it was not given must not be invented.
        assert!(
            !text.contains("messages"),
            "no message cap was declared: {text}"
        );
    }

    /// Purpose: Pins that an uncapped declaration says so, rather than quoting zero caps.
    #[test]
    fn an_uncapped_declaration_says_there_is_no_budget() {
        let child =
            declaration("---\nversion: 1\nname: critic\ndescription: d\ntools: []\n---\nbody\n");
        let text = compose(&child, "t");
        assert!(text.contains("no fixed budget"), "{text}");
        assert!(text.contains("You may read: the whole workspace"), "{text}");
        assert!(text.contains("You may use these tools: none"), "{text}");
    }
}
