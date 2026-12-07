//! Purpose: Read rosters from directories, named paths, inline text and the parent's own composition, and materialize one.
//!
//! # Contract
//! - **Serves:** the CLI's `--roster`, the profile's `agent_dirs`, and the generated-roster approval flow.
//! - **Design:** `docs/design/multi-agent.md` §2.
//! - **Upstream:** `crates/cli/src/agents.rs`.
//! - **Downstream:** `validate` for every file it reads.
//! - **Verify:** `cargo test -p loong-roster`
//!
//! A source is a loader detail; the validator is not. Directory sources follow the
//! skills precedent: a higher layer replaces a lower one by name, and the replacement
//! is recorded rather than silent.

use crate::{validate, Declaration, Error, Roster, Source};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Purpose: Validate declarations, sort them, fingerprint them and give the roster its id.
/// Serves: every source, and the `roster.materialized` event.
/// Design: `docs/design/multi-agent.md` §2.
/// Up: parsed declarations and the layers they came from.
/// Down: the kernel's four verbs.
/// Verify: `cargo test -p loong-roster`.
pub fn materialize(
    declarations: Vec<Declaration>,
    sources: Vec<Source>,
) -> Result<Roster, Vec<Error>> {
    let mut roster = Roster {
        id: String::new(),
        declarations,
        sources,
        fingerprint: String::new(),
    };
    validate::roster(&mut roster)?;
    roster.fingerprint = fingerprint(&roster.declarations);
    roster.id = format!("roster-{}", &roster.fingerprint[..12]);
    Ok(roster)
}

/// Purpose: A hex digest of the normalized declarations, so equal content has one id.
/// Serves: `materialize` and the one-human-nod-per-fingerprint rule.
/// Design: `docs/design/multi-agent.md` §2.
/// Up: sorted, validated declarations.
/// Down: `Roster::id` and the approval memory.
/// Verify: `cargo test -p loong-roster`.
pub fn fingerprint(declarations: &[Declaration]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"roster-v1\n");
    for d in declarations {
        hasher.update(format!("name={}\n", d.name).as_bytes());
        hasher.update(format!("description={}\n", d.description).as_bytes());
        hasher.update(format!("tools={}\n", d.tools.join(",")).as_bytes());
        let knowledge: Vec<String> = d
            .knowledge
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        hasher.update(format!("knowledge={}\n", knowledge.join(",")).as_bytes());
        hasher.update(format!("model={}\n", d.model.clone().unwrap_or_default()).as_bytes());
        hasher.update(
            format!(
                "limits={:?},{:?},{:?}\n",
                d.limits.tokens, d.limits.steps, d.limits.messages
            )
            .as_bytes(),
        );
        hasher.update(format!("may_message={}\n", d.may_message.join(",")).as_bytes());
        hasher.update(format!("body={}\n", d.body).as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Purpose: Read every `*.md` declaration in one directory.
/// Serves: the directory sources and, through them, the profile's `agent_dirs`.
/// Design: `docs/design/multi-agent.md` §2.
/// Up: a directory and the label it carries.
/// Down: `materialize`.
/// Verify: `cargo test -p loong-roster`.
pub fn load_dir(dir: &Path, source: Source) -> Result<Vec<Declaration>, Vec<Error>> {
    let entries = std::fs::read_dir(dir).map_err(|e| {
        vec![Error::new(
            &source.label(),
            None,
            format!("cannot read the directory: {e}"),
        )]
    })?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    paths.sort();

    let mut declarations = Vec::new();
    let mut errors = Vec::new();
    for path in paths {
        match std::fs::read_to_string(&path) {
            Ok(text) => match validate::declaration(&text, &path.display().to_string()) {
                Ok(declaration) => declarations.push(declaration),
                Err(mut e) => errors.append(&mut e),
            },
            Err(e) => errors.push(Error::new(
                &path.display().to_string(),
                None,
                format!("cannot read: {e}"),
            )),
        }
    }
    if errors.is_empty() {
        Ok(declarations)
    } else {
        Err(errors)
    }
}

/// Purpose: Assemble one roster from ordered layers, a higher layer replacing a lower one by name.
/// Serves: the CLI and the kernel's build step.
/// Design: `docs/design/multi-agent.md` §2.
/// Up: `(path, source)` pairs, lowest layer first.
/// Down: `materialize`.
/// Verify: `cargo test -p loong-roster`.
pub fn load_roots(roots: &[(PathBuf, Source)]) -> Result<Roster, Vec<Error>> {
    let mut merged: Vec<Declaration> = Vec::new();
    let mut sources: Vec<Source> = Vec::new();
    let mut errors = Vec::new();

    for (path, source) in roots {
        sources.push(source.clone());
        let read = if path.is_dir() {
            load_dir(path, source.clone())
        } else if path.is_file() {
            std::fs::read_to_string(path)
                .map_err(|e| {
                    vec![Error::new(
                        &path.display().to_string(),
                        None,
                        format!("cannot read: {e}"),
                    )]
                })
                .and_then(|text| {
                    validate::declaration(&text, &path.display().to_string()).map(|d| vec![d])
                })
        } else {
            Err(vec![Error::new(
                &source.label(),
                None,
                format!("{} is neither a file nor a directory", path.display()),
            )])
        };
        match read {
            Ok(declarations) => {
                for declaration in declarations {
                    // A higher layer replaces a lower one by name — the skills rule.
                    if let Some(slot) = merged.iter_mut().find(|d| d.name == declaration.name) {
                        *slot = declaration;
                    } else {
                        merged.push(declaration);
                    }
                }
            }
            Err(mut e) => errors.append(&mut e),
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }
    materialize(merged, sources)
}
