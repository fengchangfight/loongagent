//! Purpose: Split a declaration into frontmatter and body, and parse the small YAML subset the format allows.
//!
//! # Contract
//! - **Serves:** `validate::declaration`, which reads the keys it returns.
//! - **Design:** `docs/design/multi-agent.md` §1.
//! - **Upstream:** `loong-roster`'s callers, through `validate`.
//! - **Downstream:** `validate::declaration` only.
//! - **Verify:** `cargo test -p loong-roster`
//!
//! The subset is deliberately small: scalars, inline lists `[a, b]` and one inline map
//! `{ k: v }` for `limits`. It is not a YAML parser and must not become one — a reader
//! that can express more than the format needs grows keys nobody validates.

use crate::Error;

/// Purpose: One frontmatter value: a scalar, an inline list, or an inline map.
/// Serves: `validate::declaration`.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: `parse`.
/// Down: `validate::declaration`.
/// Verify: `cargo test -p loong-roster`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// One string, quotes removed if it was quoted.
    Scalar(String),
    /// An inline list, in written order.
    List(Vec<String>),
    /// An inline map, for the one nested field the format has (`limits`).
    Map(Vec<(String, String)>),
}

impl Value {
    /// Purpose: The value as a scalar, or `None` if it is a list or a map.
    /// Serves: `validate::declaration`, which wants a string for `name` and a list for `tools`.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `parse`.
    /// Down: `validate::declaration`.
    /// Verify: `cargo test -p loong-roster`.
    pub fn scalar(&self) -> Option<&str> {
        match self {
            Value::Scalar(s) => Some(s.as_str()),
            Value::List(_) | Value::Map(_) => None,
        }
    }

    /// Purpose: The value as a list, or `None` if it is a scalar or a map.
    /// Serves: `validate::declaration` for `tools`, `knowledge` and `may_message`.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `parse`.
    /// Down: `validate::declaration`.
    /// Verify: `cargo test -p loong-roster`.
    pub fn list(&self) -> Option<&[String]> {
        match self {
            Value::List(items) => Some(items),
            Value::Scalar(_) | Value::Map(_) => None,
        }
    }

    /// Purpose: The value as a map, or `None` if it is a scalar or a list.
    /// Serves: `validate::declaration` for `limits`.
    /// Design: `docs/design/multi-agent.md` §1.
    /// Up: `parse`.
    /// Down: `validate::declaration`.
    /// Verify: `cargo test -p loong-roster`.
    pub fn map(&self) -> Option<&[(String, String)]> {
        match self {
            Value::Map(entries) => Some(entries),
            Value::Scalar(_) | Value::List(_) => None,
        }
    }
}

/// Purpose: Split `---`-delimited frontmatter from the prose body.
/// Serves: `validate::declaration`.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: a declaration's text.
/// Down: `parse` for the frontmatter, `Declaration::body` for the body.
/// Verify: `cargo test -p loong-roster`.
pub fn split(text: &str) -> Result<(String, String), Error> {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default().trim_end();
    if first != "---" {
        return Err(Error::new(
            "<inline>",
            None,
            "a declaration must open with a `---` frontmatter line",
        ));
    }
    let mut yaml = Vec::new();
    let mut closed = false;
    for line in lines.by_ref() {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        yaml.push(line);
    }
    if !closed {
        return Err(Error::new(
            "<inline>",
            None,
            "the frontmatter is never closed: no second `---` line",
        ));
    }
    let body: String = lines.collect::<Vec<_>>().join("\n");
    Ok((yaml.join("\n"), body.trim().to_string()))
}

/// Purpose: Parse the accepted subset into ordered key/value pairs, refusing a duplicate key.
/// Serves: `validate::declaration`, which must reject an unknown key by name.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: `split`.
/// Down: `validate::declaration`.
/// Verify: `cargo test -p loong-roster`.
pub fn parse(yaml: &str) -> Result<Vec<(String, Value)>, Error> {
    let mut out: Vec<(String, Value)> = Vec::new();
    for (index, raw) in yaml.lines().enumerate() {
        let line = raw.trim_end();
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(Error::new(
                "<inline>",
                None,
                format!(
                    "line {}: an indented line is not part of this format; put the value on one line",
                    index + 2
                ),
            ));
        }
        let (key, value) = line.split_once(':').ok_or_else(|| {
            Error::new(
                "<inline>",
                None,
                format!("line {}: expected `key: value`, found `{line}`", index + 2),
            )
        })?;
        let key = key.trim().to_string();
        if key.is_empty() {
            return Err(Error::new(
                "<inline>",
                None,
                format!("line {}: empty key", index + 2),
            ));
        }
        if out.iter().any(|(k, _)| *k == key) {
            return Err(Error::new(
                "<inline>",
                Some(&key),
                "written twice; a second value would silently win",
            ));
        }
        out.push((key, value_of(value.trim())));
    }
    Ok(out)
}

/// Purpose: Read one value as a scalar, a list or a map, unquoting where it is quoted.
/// Serves: `parse`, which has already split the key off.
/// Design: `docs/design/multi-agent.md` §1.
/// Up: one `key: value` line's value, trimmed.
/// Down: `Value`, consumed by `validate::declaration`.
/// Verify: `cargo test -p loong-roster`.
fn value_of(raw: &str) -> Value {
    if let Some(inner) = raw.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        return Value::List(split_items(inner));
    }
    if let Some(inner) = raw.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
        let mut entries = Vec::new();
        for item in split_items(inner) {
            if let Some((k, v)) = item.split_once(':') {
                entries.push((k.trim().to_string(), unquote(v.trim())));
            }
        }
        return Value::Map(entries);
    }
    Value::Scalar(unquote(raw))
}

/// Purpose: Split a comma-separated list body, dropping the blanks a trailing comma leaves.
/// Contract: `docs/design/multi-agent.md` §1.
fn split_items(inner: &str) -> Vec<String> {
    if inner.trim().is_empty() {
        return Vec::new();
    }
    inner.split(',').map(|item| unquote(item.trim())).collect()
}

/// Purpose: Strip one matched pair of quotes, and leave anything else alone.
/// Contract: `docs/design/multi-agent.md` §1.
fn unquote(raw: &str) -> String {
    let trimmed = raw.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = trimmed
            .strip_prefix(quote)
            .and_then(|r| r.strip_suffix(quote))
        {
            return inner.to_string();
        }
    }
    trimmed.to_string()
}
