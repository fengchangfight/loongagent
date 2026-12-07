//! Purpose: Turn one declaration's text into a `Declaration`, and refuse a roster whose facts do not hold together.
//!
//! # Contract
//! - **Serves:** `source`, and through it the kernel's roster.
//! - **Design:** `docs/design/multi-agent.md` §1.
//! - **Upstream:** `loong-roster`'s callers, through `source`.
//! - **Downstream:** `frontmatter` for the raw values.
//! - **Verify:** `cargo test -p loong-roster`
//!
//! Two levels, and the difference matters. A **structural** problem — unknown field,
//! missing description, bad name, zero cap — fails the whole roster, because those are
//! interlocking facts about a set. Whether `docs/design/` exists is a fact about *this*
//! machine at *this* moment, and is left to the kernel at spawn so that one missing
//! directory cannot disable a shared roster.

use crate::frontmatter::{self, Value};
use crate::{Declaration, Error, Limits, Roster, FORMAT_VERSION, PARENT};
use std::path::PathBuf;

/// Purpose: The keys a declaration may write; anything else is refused by name.
/// Serves: `declaration`, so an unknown key fails loudly instead of being ignored.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: nothing — it mirrors the format table.
/// Down: `declaration`.
/// Verify: `cargo test -p loong-roster`.
const KEYS: &[&str] = &[
    "version",
    "name",
    "description",
    "tools",
    "knowledge",
    "model",
    "limits",
    "may_message",
];

/// Purpose: Parse and validate one declaration, reporting every problem rather than the first.
/// Serves: `source::load_dir` and the inline and generated sources.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: a declaration's text and its origin label.
/// Down: a validated `Declaration`.
/// Verify: `cargo test -p loong-roster`.
pub fn declaration(text: &str, origin: &str) -> Result<Declaration, Vec<Error>> {
    let (yaml, body) = frontmatter::split(text).map_err(|e| vec![relabel(e, origin)])?;
    let pairs = frontmatter::parse(&yaml).map_err(|e| vec![relabel(e, origin)])?;

    let mut errors = Vec::new();
    for (key, _) in &pairs {
        if !KEYS.contains(&key.as_str()) {
            errors.push(Error::new(
                origin,
                Some(key),
                format!("unknown field; the fields are {}", KEYS.join(", ")),
            ));
        }
    }

    let version = match integer(origin, "version", get(&pairs, "version")) {
        Ok(Some(v)) => v as u32,
        Ok(None) => {
            errors.push(Error::new(origin, Some("version"), "required"));
            0
        }
        Err(e) => {
            errors.push(e);
            0
        }
    };
    if version != 0 && version != FORMAT_VERSION {
        errors.push(Error::new(
            origin,
            Some("version"),
            format!("this build reads version {FORMAT_VERSION}, not {version}"),
        ));
    }

    let name = text_field(origin, "name", get(&pairs, "name"), &mut errors);
    if !name.is_empty() {
        if name == PARENT {
            errors.push(Error::new(
                origin,
                Some("name"),
                "`main` is not a member: every session already has it, and it is the only agent that spawns",
            ));
        } else if let Some(bad) = name
            .chars()
            .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-'))
        {
            errors.push(Error::new(
                origin,
                Some("name"),
                format!("`{bad}` is not allowed; use lowercase letters, digits and `-`"),
            ));
        }
    }

    let description = text_field(
        origin,
        "description",
        get(&pairs, "description"),
        &mut errors,
    );

    let tools = match get(&pairs, "tools") {
        Some(Value::List(items)) => {
            for item in items {
                if item.is_empty() {
                    errors.push(Error::new(origin, Some("tools"), "an empty tool name"));
                }
            }
            items.clone()
        }
        Some(_) => {
            errors.push(Error::new(
                origin,
                Some("tools"),
                "required, as a list such as [read_file, grep]",
            ));
            Vec::new()
        }
        None => {
            errors.push(Error::new(origin, Some("tools"), "required"));
            Vec::new()
        }
    };

    let knowledge = list_field(origin, "knowledge", get(&pairs, "knowledge"), &mut errors)
        .into_iter()
        .map(PathBuf::from)
        .collect();

    let model = match get(&pairs, "model") {
        Some(Value::Scalar(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::Scalar(_)) => {
            errors.push(Error::new(
                origin,
                Some("model"),
                "empty; omit the field instead",
            ));
            None
        }
        Some(_) => {
            errors.push(Error::new(
                origin,
                Some("model"),
                "a single name, not a list",
            ));
            None
        }
        None => None,
    };

    let limits = limits(origin, get(&pairs, "limits"), &mut errors);

    let mut may_message = list_field(
        origin,
        "may_message",
        get(&pairs, "may_message"),
        &mut errors,
    );
    for peer in &may_message {
        if peer.is_empty() {
            errors.push(Error::new(origin, Some("may_message"), "an empty name"));
        } else if *peer == name {
            errors.push(Error::new(
                origin,
                Some("may_message"),
                format!("`{name}` may not message itself"),
            ));
        }
    }
    if !may_message.iter().any(|p| p == PARENT) {
        may_message.push(PARENT.to_string());
    }
    may_message.sort();
    may_message.dedup();

    if body.is_empty() {
        errors.push(Error::new(
            origin,
            Some("body"),
            "required: say what this agent does and what done looks like",
        ));
    }

    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(Declaration {
        version,
        name,
        description,
        tools,
        knowledge,
        model,
        limits,
        may_message,
        body,
    })
}

/// Purpose: Normalize and check a set of declarations: unique names, declared peers, symmetric edges.
/// Serves: `source::materialize`, which fingerprints only what this accepted.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: declarations that each passed `declaration`.
/// Down: the kernel's roster.
/// Verify: `cargo test -p loong-roster`.
pub fn roster(roster: &mut Roster) -> Result<(), Vec<Error>> {
    let mut errors = Vec::new();
    roster.declarations.sort_by(|a, b| a.name.cmp(&b.name));

    for (index, declaration) in roster.declarations.iter().enumerate() {
        if roster.declarations[..index]
            .iter()
            .any(|other| other.name == declaration.name)
        {
            errors.push(Error::new(
                "<roster>",
                Some(&declaration.name),
                "declared twice; a spawn would have two agents to choose between",
            ));
        }
    }

    let names: Vec<String> = roster.declarations.iter().map(|d| d.name.clone()).collect();
    let mut missing = Vec::new();
    for declaration in &roster.declarations {
        for peer in &declaration.may_message {
            if peer == PARENT {
                continue;
            }
            if !names.contains(peer) {
                missing.push(Error::new(
                    "<roster>",
                    Some(&declaration.name),
                    format!("may_message names `{peer}`, which is not declared"),
                ));
                continue;
            }
            if !roster
                .get(peer)
                .map(|other| other.may_message.contains(&declaration.name))
                .unwrap_or(false)
            {
                errors.push(Error::new(
                    "<roster>",
                    Some(&declaration.name),
                    format!("may_message `{peer}`, but `{peer}` may not message `{}`; an edge is mutual, and a one-way edge is a broadcast", declaration.name),
                ));
            }
        }
    }
    errors.extend(missing);

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Purpose: One frontmatter value by key, or `None` when it was not written.
/// Contract: `docs/design/multi-agent.md` §1.
fn get<'a>(pairs: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Purpose: A required non-empty string field, recorded as an error when missing or mistyped.
/// Serves: `declaration`, for `name` and `description`.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: one frontmatter value.
/// Down: the `Declaration` field, or one more `Error`.
/// Verify: `cargo test -p loong-roster`.
fn text_field(origin: &str, key: &str, value: Option<&Value>, errors: &mut Vec<Error>) -> String {
    match value {
        Some(Value::Scalar(s)) if !s.trim().is_empty() => s.clone(),
        Some(Value::Scalar(_)) => {
            errors.push(Error::new(origin, Some(key), "empty"));
            String::new()
        }
        Some(_) => {
            errors.push(Error::new(origin, Some(key), "a single value, not a list"));
            String::new()
        }
        None => {
            errors.push(Error::new(origin, Some(key), "required"));
            String::new()
        }
    }
}

/// Purpose: An optional list of strings, recorded as an error when mistyped.
/// Serves: `declaration`, for `tools`, `knowledge` and `may_message`.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: one frontmatter value.
/// Down: the `Declaration` field, or one more `Error`.
/// Verify: `cargo test -p loong-roster`.
fn list_field(
    origin: &str,
    key: &str,
    value: Option<&Value>,
    errors: &mut Vec<Error>,
) -> Vec<String> {
    match value {
        None => Vec::new(),
        Some(Value::List(items)) => items.clone(),
        Some(_) => {
            errors.push(Error::new(origin, Some(key), "a list such as [a, b]"));
            Vec::new()
        }
    }
}

/// Purpose: A whole number, or `None` when absent, recorded as an error when it is not one.
/// Contract: `docs/design/multi-agent.md` §1.
fn integer(origin: &str, key: &str, value: Option<&Value>) -> Result<Option<u64>, Error> {
    match value {
        None => Ok(None),
        Some(Value::Scalar(s)) => s
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|_| Error::new(origin, Some(key), format!("`{s}` is not a whole number"))),
        Some(_) => Err(Error::new(origin, Some(key), "a single whole number")),
    }
}

/// Purpose: The `limits` map, refusing an unknown cap and a cap of zero.
/// Serves: `declaration`, and through it the child's budget and step cap.
/// Design: `docs/design/multi-agent.md` §1 and §4.
/// Up: the `limits` value, when it was written.
/// Down: `Declaration::limits`, mapped onto the child's `KernelConfig`.
/// Verify: `cargo test -p loong-roster`.
fn limits(origin: &str, value: Option<&Value>, errors: &mut Vec<Error>) -> Limits {
    let mut limits = Limits::default();
    let Some(Value::Map(entries)) = value else {
        if value.is_some() {
            errors.push(Error::new(
                origin,
                Some("limits"),
                "a map such as { tokens: 40000, steps: 20 }",
            ));
        }
        return limits;
    };
    for (key, raw) in entries {
        let parsed = raw.trim().parse::<u64>().map_err(|_| {
            Error::new(
                origin,
                Some("limits"),
                format!("{key}: `{raw}` is not a whole number"),
            )
        });
        match parsed {
            Err(e) => errors.push(e),
            Ok(0) => errors.push(Error::new(
                origin,
                Some("limits"),
                format!("{key}: 0 would forbid the agent from running at all"),
            )),
            Ok(n) => match key.as_str() {
                "tokens" => limits.tokens = Some(n),
                "steps" => limits.steps = Some(n as usize),
                "messages" => limits.messages = Some(n as usize),
                other => errors.push(Error::new(
                    origin,
                    Some("limits"),
                    format!("unknown cap `{other}`; the caps are tokens, steps, messages"),
                )),
            },
        }
    }
    limits
}

/// Purpose: Re-label a `frontmatter` error with the file it came from.
/// Contract: `docs/design/multi-agent.md` §1.
fn relabel(error: Error, origin: &str) -> Error {
    Error {
        source: origin.to_string(),
        field: error.field,
        message: error.message,
    }
}
