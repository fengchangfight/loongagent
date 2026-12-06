//! Purpose: Every filesystem operation the KB page performs on the user's notes.
//!
//! # Contract
//! - **Serves:** `crate::web`'s note tree, editor, search jump, image upload and export routes.
//! - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md`.
//! - **Upstream:** `crate::web` (the `/api/note*`, `/api/notes*`, `/files/` handlers).
//! - **Downstream:** `std::fs`, `serde_json` for the order file, `flate2` and `crc32fast` for ZIP.
//! - **Verify:** `cargo test -p loong-kb notes`.
//!
//! This module is the only place in the crate that writes the user's markdown.
//! Every path from a request passes `safe_path` first: no absolute paths, no
//! `..`, nothing under `.loongagent-kb/`, and nothing whose symlink resolves
//! outside the root. A save is a temp file plus a rename, so a crash leaves the
//! previous version intact rather than half a note.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::index::{KbError, SKIP_DIRS};

/// The order file, inside the derived state directory.
const ORDER_FILE: &str = ".loongagent-kb/order.json";

/// `main.py`'s order file at the KB root; imported once, never written back.
const LEGACY_ORDER_FILE: &str = ".mdeditor_order.json";

/// Where a note's pasted images go, relative to the note's directory.
pub const ATTACHMENT_DIR: &str = ".attachment";

/// Purpose: What a path taken from a request is going to be used for.
///
/// # Contract
/// - **Serves:** `safe_path`, which applies the narrowest rule the caller needs.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Path safety.
/// - **Up:** every public function in this module.
/// - **Down:** no calls; callers pass it as a value.
/// - **Verify:** `cargo test -p loong-kb notes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Read anything the tree shows, attachments included.
    Read,
    /// Write or create a markdown note: `*.md`, never a hidden name.
    Note,
    /// Create a directory or rename to a plain name.
    Dir,
}

/// Purpose: Whether a tree row is a directory or a note.
///
/// # Contract
/// - **Serves:** `Node`, and the page's row rendering.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `tree`.
/// - **Down:** nothing; it is data, serialised as `"dir"`/`"note"`.
/// - **Verify:** `cargo test -p loong-kb notes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A directory; it can be descended into and holds children.
    Dir,
    /// A markdown note; a click opens it in the note panel.
    Note,
}

/// Purpose: One row of the note tree, with its children already ordered.
///
/// # Contract
/// - **Serves:** `GET /api/notes` and the page's tree renderer.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `tree`.
/// - **Down:** `Kind`; the order arrays it was sorted by.
/// - **Verify:** `cargo test -p loong-kb notes`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    /// The entry's own name, without its directory.
    pub name: String,
    /// Path relative to the KB root, with `/` separators.
    pub path: String,
    /// Directory or note.
    pub kind: Kind,
    /// Children, in display order; always empty for a note.
    pub children: Vec<Node>,
}

/// Purpose: One note's content and the facts needed to save it back safely.
///
/// # Contract
/// - **Serves:** `GET /api/note`, and the panel's conflict check.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
/// - **Up:** `read`.
/// - **Down:** nothing; it is data.
/// - **Verify:** `cargo test -p loong-kb notes`.
#[derive(Debug, Clone, Serialize)]
pub struct NoteFile {
    /// Path relative to the KB root.
    pub path: String,
    /// The file's text; a non-UTF-8 file is an error, never a lossy read.
    pub content: String,
    /// Modification time in nanoseconds since the epoch, the save's version token.
    pub mtime: i64,
    /// Permission bits, so the panel can show whether the file is writable.
    pub mode: u32,
}

/// Purpose: What a save did, either way with the file's current mtime.
///
/// # Contract
/// - **Serves:** `PUT /api/note`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
/// - **Up:** `write`.
/// - **Down:** nothing; it is data.
/// - **Verify:** `cargo test -p loong-kb notes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Saved {
    /// The file was rewritten; carries the new mtime.
    Written(i64),
    /// The text matched the file already, so nothing was written; carries the kept mtime.
    Unchanged(i64),
}

/// Purpose: Why a save did not happen.
///
/// # Contract
/// - **Serves:** `PUT /api/note`, which maps the two onto `409` and `400`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
/// - **Up:** `write`.
/// - **Down:** `KbError` for a refused path or an io failure.
/// - **Verify:** `cargo test -p loong-kb notes`.
#[derive(Debug)]
pub enum WriteFail {
    /// The file changed on disk since it was loaded; the current text is offered.
    Conflict {
        /// What is on disk now, so the panel can offer "reload".
        content: String,
        /// The disk mtime, so a reload starts from the right version.
        mtime: i64,
    },
    /// A refused path, a non-UTF-8 file, or an io failure, with a message.
    Refused(String),
}

impl From<KbError> for WriteFail {
    /// Purpose: A path or io refusal keeps its message.
    /// Contract: `?` inside `write` and its helpers.
    fn from(e: KbError) -> Self {
        WriteFail::Refused(e.0)
    }
}

impl From<std::io::Error> for WriteFail {
    /// Purpose: io failures become a refusal with the io message.
    /// Contract: `?` inside `write`.
    fn from(e: std::io::Error) -> Self {
        WriteFail::Refused(e.to_string())
    }
}

/// Purpose: The per-directory display order, as `main.py`'s order file held it.
///
/// # Contract
/// - **Serves:** `tree`, `reorder`, `create_note`, `create_dir`, `rename`, `move_to`, `dedent`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `load`, and the mutating functions above.
/// - **Down:** `serde_json`; the file at `.loongagent-kb/order.json`.
/// - **Verify:** `cargo test -p loong-kb notes`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Order(BTreeMap<String, Vec<String>>);

impl Order {
    /// Purpose: Read the order file, importing `main.py`'s once if ours is absent.
    ///
    /// A missing or malformed file is an empty order, never an error: the tree
    /// still renders, in the fallback order.
    ///
    /// # Contract
    /// - **Serves:** every function that needs the display order.
    /// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
    /// - **Up:** `tree`, `reorder`, `create_note`, `create_dir`, `rename`, `move_to`, `dedent`.
    /// - **Down:** `fs::read_to_string`, `serde_json::from_str`.
    /// - **Verify:** `cargo test -p loong-kb notes`.
    pub fn load(root: &Path) -> Self {
        let ours = root.join(ORDER_FILE);
        let raw = if ours.is_file() {
            fs::read_to_string(&ours).ok()
        } else {
            fs::read_to_string(root.join(LEGACY_ORDER_FILE)).ok()
        };
        // The legacy file stores the same shape, so one parse covers both.
        raw.and_then(|t| serde_json::from_str::<BTreeMap<String, Vec<String>>>(&t).ok())
            .map(Order)
            .unwrap_or_default()
    }

    /// Purpose: Write the order file atomically, creating its directory.
    ///
    /// # Contract
    /// - **Serves:** `reorder` and the four operations that change a name or a place.
    /// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
    /// - **Up:** `save_new`, `reorder`, `rename`, `move_to`, `dedent`, `create_note`, `create_dir`.
    /// - **Down:** `fs::write`, `fs::rename`, `serde_json::to_string_pretty`.
    /// - **Verify:** `cargo test -p loong-kb notes`.
    pub fn save(&self, root: &Path) -> Result<(), KbError> {
        let target = root.join(ORDER_FILE);
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(&self.0).map_err(|e| KbError(e.to_string()))?;
        let tmp = target.with_extension("json.tmp");
        fs::write(&tmp, text.as_bytes())?;
        fs::rename(&tmp, &target)?;
        Ok(())
    }

    /// Purpose: The names recorded for one directory, in their saved order.
    /// Contract: `names` and every operation that edits one directory's list.
    fn get(&self, dir: &str) -> Vec<String> {
        self.0.get(dir).cloned().unwrap_or_default()
    }

    /// Purpose: Record one directory's full order.
    /// Contract: the operations that materialise a list.
    fn set(&mut self, dir: &str, names: Vec<String>) {
        if names.is_empty() {
            self.0.remove(dir);
        } else {
            self.0.insert(dir.to_string(), names);
        }
    }

    /// Purpose: Append a name to a directory's *effective* order, so it lands last on screen.
    ///
    /// The saved list is materialised first: appending to an empty array would
    /// put the new entry above names that merely fall back to the default order.
    /// Contract: `create_note`, `create_dir`, `move_to`.
    fn push_last(&mut self, root: &Path, dir: &str, name: &str) -> Result<(), KbError> {
        let mut names = effective_names(root, dir, self)?;
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
        self.set(dir, names);
        Ok(())
    }

    /// Purpose: Replace one name in a directory's effective order, keeping its place.
    ///
    /// The list is materialised first, so a name that was never saved keeps the
    /// position it had on screen instead of jumping to the end.
    ///
    /// # Contract
    /// - **Serves:** `rename`, whose whole point is that the row does not move.
    /// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
    /// - **Up:** `rename`.
    /// - **Down:** `effective_names`, `set`.
    /// - **Verify:** `cargo test -p loong-kb notes`.
    fn replace_name(
        &mut self,
        root: &Path,
        dir: &str,
        old: &str,
        new: &str,
    ) -> Result<(), KbError> {
        let mut names = effective_names(root, dir, self)?;
        if let Some(i) = names.iter().position(|n| n == old) {
            names[i] = new.to_string();
            self.set(dir, names);
        }
        Ok(())
    }

    /// Purpose: Drop a name from a directory's list.
    /// Contract: `rename`, `move_to`, `dedent`.
    fn drop_name(&mut self, dir: &str, name: &str) {
        let mut names = self.get(dir);
        names.retain(|n| n != name);
        self.set(dir, names);
    }
}

/// Purpose: One directory's effective display order, as plain names.
///
/// # Contract
/// - **Serves:** `Order::push_last`, `Order::replace_name`, `reorder`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** the three callers above.
/// - **Down:** `listing`.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn effective_names(root: &Path, dir_rel: &str, order: &Order) -> Result<Vec<String>, KbError> {
    Ok(listing(root, dir_rel, order)?
        .into_iter()
        .map(|(name, _)| name)
        .collect())
}

/// Purpose: Validate a request path and resolve it under the root.
///
/// # Contract
/// - **Serves:** every public function here; a request path never reaches `fs` unchecked.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Path safety.
/// - **Up:** `read`, `write`, `create_note`, `create_dir`, `rename`, `move_to`, `dedent`,
///   `delete`, `save_image`, `zip`, `crate::web::serve_file`.
/// - **Down:** `std::path::Component`, `contained`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn safe_path(root: &Path, rel: &str, target: Target) -> Result<PathBuf, KbError> {
    let bad = |why: &str| KbError(format!("refused path {rel:?}: {why}"));
    let rel = rel.trim();
    if rel.is_empty() {
        return Err(bad("empty"));
    }
    // A Windows-style absolute path or a backslash would slip past `Path`
    // parsing on unix, so both are refused by name.
    if rel.starts_with('/') || rel.contains('\\') {
        return Err(bad("must be relative and use /"));
    }
    let parsed = Path::new(rel);
    if parsed.is_absolute() {
        return Err(bad("must be relative"));
    }
    let parts: Vec<&str> = rel.split('/').collect();
    for part in &parts {
        if part.is_empty() || *part == "." {
            return Err(bad("empty or . component"));
        }
        if *part == ".." {
            return Err(bad(".. is not allowed"));
        }
        if *part == ".loongagent-kb" {
            return Err(bad("the KB's own state is not editable"));
        }
    }
    if let Some(Component::Prefix(_)) = parsed.components().next() {
        return Err(bad("drive prefix"));
    }
    let last = parts[parts.len() - 1];
    match target {
        Target::Read => {}
        Target::Note => {
            if last.starts_with('.') {
                return Err(bad("a note's name cannot be hidden"));
            }
            if !last.ends_with(".md") || last.len() <= 3 {
                return Err(bad("only *.md can be written"));
            }
        }
        Target::Dir => {
            if last.starts_with('.') {
                return Err(bad("a name cannot be hidden"));
            }
        }
    }
    let full = root.join(parsed);
    contained(root, &full)?;
    Ok(full)
}

/// Purpose: Refuse a path whose nearest existing ancestor resolves outside the root.
///
/// Symlinks are followed on purpose: a link inside the root that points out is
/// exactly the attack this check exists to catch.
///
/// # Contract
/// - **Serves:** `safe_path`, the one gate every request path passes.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Path safety.
/// - **Up:** `safe_path`.
/// - **Down:** `Path::canonicalize`, `Path::exists`.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn contained(root: &Path, full: &Path) -> Result<(), KbError> {
    let canon_root = root
        .canonicalize()
        .map_err(|e| KbError(format!("KB root {} is unusable: {e}", root.display())))?;
    let mut probe = full.to_path_buf();
    loop {
        if probe.exists() {
            let real = probe
                .canonicalize()
                .map_err(|e| KbError(format!("{} is unusable: {e}", probe.display())))?;
            if !real.starts_with(&canon_root) {
                return Err(KbError(format!(
                    "refused path {}: it resolves outside the KB root",
                    full.display()
                )));
            }
            return Ok(());
        }
        match probe.parent() {
            Some(parent) => probe = parent.to_path_buf(),
            None => {
                return Err(KbError(
                    "refused path: it has no existing ancestor".to_string(),
                ))
            }
        }
    }
}

/// Purpose: The mtime of a file in nanoseconds, our version token.
/// Contract: `read` and `write`; a failed stat is 0, which no fresh write produces.
fn mtime_ns(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// Purpose: Whether a directory entry is one the tree shows.
/// Contract: `build` and `collect_files`; one rule, so ZIP and tree agree.
fn visible(name: &str, is_dir: bool) -> bool {
    if name.starts_with('.') {
        return false;
    }
    !(is_dir && SKIP_DIRS.contains(&name))
}

/// Purpose: One directory's visible entries, in display order.
///
/// Recorded names come first in their saved order; the rest follow,
/// directories before notes, then case-insensitively by name — `main.py`'s rule,
/// so a directory nobody has reordered looks the same in both programs.
///
/// # Contract
/// - **Serves:** `build` (the tree) and `reorder` (materialising a list).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `tree`, `reorder`.
/// - **Down:** `fs::read_dir`, `visible`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn listing(root: &Path, dir_rel: &str, order: &Order) -> Result<Vec<(String, bool)>, KbError> {
    let dir = if dir_rel.is_empty() {
        root.to_path_buf()
    } else {
        safe_path(root, dir_rel, Target::Read)?
    };
    let mut found: Vec<(String, bool)> = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.path().is_dir();
        if !visible(&name, is_dir) {
            continue;
        }
        if !is_dir && !name.ends_with(".md") {
            continue;
        }
        found.push((name, is_dir));
    }
    found.sort_by(|a, b| (b.1, a.0.to_lowercase()).cmp(&(a.1, b.0.to_lowercase())));
    let recorded = order.get(dir_rel);
    let mut out: Vec<(String, bool)> = Vec::with_capacity(found.len());
    for name in &recorded {
        if let Some(i) = found.iter().position(|(n, _)| n == name) {
            out.push(found.remove(i));
        }
    }
    out.extend(found);
    Ok(out)
}

/// Purpose: The whole tree under the root, ordered and ready to render.
///
/// # Contract
/// - **Serves:** `GET /api/notes`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `crate::web::list_notes`.
/// - **Down:** `listing`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn tree(root: &Path) -> Result<Vec<Node>, KbError> {
    let order = Order::load(root);
    build(root, "", &order)
}

/// Purpose: Build one directory's nodes, recursing into subdirectories.
///
/// # Contract
/// - **Serves:** `tree`, and itself for each subdirectory.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `tree`.
/// - **Down:** `listing`, itself.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn build(root: &Path, dir_rel: &str, order: &Order) -> Result<Vec<Node>, KbError> {
    let mut nodes = Vec::new();
    for (name, is_dir) in listing(root, dir_rel, order)? {
        let path = if dir_rel.is_empty() {
            name.clone()
        } else {
            format!("{dir_rel}/{name}")
        };
        if is_dir {
            let children = build(root, &path, order)?;
            nodes.push(Node {
                name,
                path,
                kind: Kind::Dir,
                children,
            });
        } else {
            nodes.push(Node {
                name,
                path,
                kind: Kind::Note,
                children: Vec::new(),
            });
        }
    }
    Ok(nodes)
}

/// Purpose: Read one note, refusing anything that is not valid UTF-8.
///
/// # Contract
/// - **Serves:** `GET /api/note`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
/// - **Up:** `crate::web::read_note`.
/// - **Down:** `safe_path`, `fs::read`, `String::from_utf8`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn read(root: &Path, rel: &str) -> Result<NoteFile, KbError> {
    let path = safe_path(root, rel, Target::Read)?;
    let bytes = fs::read(&path)?;
    let meta = fs::metadata(&path)?;
    let content = String::from_utf8(bytes)
        .map_err(|_| KbError(format!("{rel} is not UTF-8, so it cannot be edited here")))?;
    #[cfg(unix)]
    let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions());
    #[cfg(not(unix))]
    let mode = 0o644u32;
    Ok(NoteFile {
        path: rel.trim().to_string(),
        content,
        mtime: mtime_ns(&meta),
        mode,
    })
}

/// Purpose: Save a note, with a version check and no write when nothing changed.
///
/// The order of checks is the point: a stale `expect` is a conflict even when the
/// text happens to match, and an unchanged text is never written, so opening a
/// WYSIWYG editor and closing it cannot rewrite the file.
///
/// # Contract
/// - **Serves:** `PUT /api/note`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Saving.
/// - **Up:** `crate::web::save_note`.
/// - **Down:** `safe_path`, `fs::write`, `fs::rename`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn write(
    root: &Path,
    rel: &str,
    content: &str,
    expect: i64,
    force: bool,
) -> Result<Saved, WriteFail> {
    let path = safe_path(root, rel, Target::Note)?;
    let on_disk = fs::read(&path)?;
    let meta = fs::metadata(&path)?;
    let mtime = mtime_ns(&meta);
    let current = String::from_utf8(on_disk.clone())
        .map_err(|_| WriteFail::Refused(format!("{rel} is not UTF-8")))?;
    if !force && expect != 0 && expect != mtime {
        return Err(WriteFail::Conflict {
            content: current,
            mtime,
        });
    }
    if current == content {
        return Ok(Saved::Unchanged(mtime));
    }
    let tmp = temp_path(&path);
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(WriteFail::Refused(e.to_string()));
    }
    let meta = fs::metadata(&path)?;
    Ok(Saved::Written(mtime_ns(&meta)))
}

/// Purpose: A temp path beside the target, so the final `rename` stays on one filesystem.
/// Contract: `write` and `save_image`.
fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = format!(".{name}.tmp-{}", std::process::id());
    path.with_file_name(tmp)
}

/// Purpose: Refuse a name that is not a single, plain path component.
///
/// # Contract
/// - **Serves:** `note_name`, `create_dir`, `rename`, `save_image`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Path safety.
/// - **Up:** `note_name`, `create_dir`, `rename`, `save_image`.
/// - **Down:** `str::trim`, `str::contains`.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn plain_name(name: &str) -> Result<String, KbError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(KbError("a name cannot be empty".to_string()));
    }
    if name.contains('/') || name.contains('\\') {
        return Err(KbError(format!("{name:?} cannot contain a separator")));
    }
    if name == "." || name == ".." {
        return Err(KbError(format!("{name:?} is not a name")));
    }
    if name.starts_with('.') {
        return Err(KbError(format!("{name:?} cannot be hidden")));
    }
    Ok(name.to_string())
}

/// Purpose: The note name for a user-typed title, adding `.md` exactly once.
/// Contract: `create_note`, `rename`.
fn note_name(name: &str) -> Result<String, KbError> {
    let name = plain_name(name)?;
    Ok(if name.ends_with(".md") {
        name
    } else {
        format!("{name}.md")
    })
}

/// Purpose: Create an empty note in a directory and place it last there.
///
/// # Contract
/// - **Serves:** `POST /api/note/new`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `crate::web::new_note`.
/// - **Down:** `safe_path`, `note_name`, `Order::push`, `Order::save`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn create_note(root: &Path, dir_rel: &str, name: &str) -> Result<String, KbError> {
    let name = note_name(name)?;
    let dir_rel = dir_rel.trim();
    let rel = if dir_rel.is_empty() {
        name.clone()
    } else {
        format!("{dir_rel}/{name}")
    };
    let path = safe_path(root, &rel, Target::Note)?;
    if path.exists() {
        return Err(KbError(format!("{rel} already exists")));
    }
    if let Some(dir) = path.parent() {
        if !dir.is_dir() {
            return Err(KbError(format!("{dir_rel:?} is not a directory")));
        }
    }
    let mut order = Order::load(root);
    order.push_last(root, dir_rel, &name)?;
    fs::write(&path, b"")?;
    order.save(root)?;
    Ok(rel)
}

/// Purpose: Create a directory and place it last in its parent.
///
/// # Contract
/// - **Serves:** `POST /api/note/dir`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `crate::web::new_dir`.
/// - **Down:** `safe_path`, `plain_name`, `Order::push`, `Order::save`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn create_dir(root: &Path, dir_rel: &str, name: &str) -> Result<String, KbError> {
    let name = plain_name(name)?;
    let dir_rel = dir_rel.trim();
    let rel = if dir_rel.is_empty() {
        name.clone()
    } else {
        format!("{dir_rel}/{name}")
    };
    let path = safe_path(root, &rel, Target::Dir)?;
    if path.exists() {
        return Err(KbError(format!("{rel} already exists")));
    }
    let mut order = Order::load(root);
    order.push_last(root, dir_rel, &name)?;
    fs::create_dir(&path)?;
    order.save(root)?;
    Ok(rel)
}

/// Purpose: The directory part of a relative path, `""` for a top-level entry.
/// Contract: `rename`, `move_to`, `dedent`, `delete`.
fn parent_of(rel: &str) -> &str {
    match rel.rfind('/') {
        Some(i) => &rel[..i],
        None => "",
    }
}

/// Purpose: The last component of a relative path.
/// Contract: `rename`, `move_to`, `dedent`.
fn name_of(rel: &str) -> &str {
    match rel.rfind('/') {
        Some(i) => &rel[i + 1..],
        None => rel,
    }
}

/// Purpose: Rename an entry in place, keeping its position in the order.
///
/// # Contract
/// - **Serves:** `POST /api/note/rename`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `crate::web::rename_note`.
/// - **Down:** `safe_path`, `note_name`, `Order::save`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn rename(root: &Path, rel: &str, new_name: &str) -> Result<String, KbError> {
    let source = safe_path(root, rel, Target::Read)?;
    let parent = parent_of(rel.trim()).to_string();
    let is_dir = source.is_dir();
    let new_name = if is_dir {
        plain_name(new_name)?
    } else {
        note_name(new_name)?
    };
    let old_name = name_of(rel.trim()).to_string();
    if old_name == new_name {
        return Ok(rel.trim().to_string());
    }
    let new_rel = if parent.is_empty() {
        new_name.clone()
    } else {
        format!("{parent}/{new_name}")
    };
    let target = safe_path(root, &new_rel, Target::Read)?;
    if target.exists() {
        return Err(KbError(format!("{new_rel} already exists")));
    }
    let mut order = Order::load(root);
    order.replace_name(root, &parent, &old_name, &new_name)?;
    fs::rename(&source, &target)?;
    order.save(root)?;
    Ok(new_rel)
}

/// Purpose: Move a note or directory into another directory, appended last there.
///
/// # Contract
/// - **Serves:** `POST /api/note/move` and `POST /api/note/order` with `dedent`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `crate::web::{move_note, reorder}`, `dedent`.
/// - **Down:** `safe_path`, `fs::rename`, `Order::save`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn move_to(root: &Path, rel: &str, dir_rel: &str) -> Result<String, KbError> {
    let rel = rel.trim();
    let dir_rel = dir_rel.trim();
    let source = safe_path(root, rel, Target::Read)?;
    let target_dir = if dir_rel.is_empty() {
        root.to_path_buf()
    } else {
        safe_path(root, dir_rel, Target::Read)?
    };
    if !target_dir.is_dir() {
        return Err(KbError(format!("{dir_rel:?} is not a directory")));
    }
    if source.is_dir() && (target_dir == source || target_dir.starts_with(&source)) {
        return Err(KbError(
            "a directory cannot be moved into itself".to_string(),
        ));
    }
    let name = name_of(rel).to_string();
    let new_rel = if dir_rel.is_empty() {
        name.clone()
    } else {
        format!("{dir_rel}/{name}")
    };
    if new_rel == rel {
        return Ok(new_rel);
    }
    let target = target_dir.join(&name);
    if target.exists() {
        return Err(KbError(format!("{new_rel} already exists")));
    }
    let mut order = Order::load(root);
    order.push_last(root, dir_rel, &name)?;
    fs::rename(&source, &target)?;
    order.drop_name(parent_of(rel), &name);
    order.save(root)?;
    Ok(new_rel)
}

/// Purpose: Lift an entry one level, into its grandparent directory.
///
/// # Contract
/// - **Serves:** `POST /api/note/order` with `dedent` (`main.py`'s ↩ button).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `crate::web::reorder`.
/// - **Down:** `move_to`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn dedent(root: &Path, rel: &str) -> Result<String, KbError> {
    let rel = rel.trim();
    let parent = parent_of(rel);
    if parent.is_empty() {
        return Err(KbError(format!("{rel} is already at the top level")));
    }
    move_to(root, rel, parent_of(parent))
}

/// Purpose: Move an entry up or down among its siblings.
///
/// The sibling list is materialised first, so an entry that has never been
/// reordered still moves past a neighbour instead of jumping to an edge.
///
/// # Contract
/// - **Serves:** `POST /api/note/order` with `up`/`down` (`main.py`'s ▲▼).
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** `crate::web::reorder`.
/// - **Down:** `listing`, `Order::save`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn reorder(root: &Path, rel: &str, action: &str) -> Result<(), KbError> {
    let rel = rel.trim();
    let parent = parent_of(rel).to_string();
    let name = name_of(rel).to_string();
    if action == "dedent" {
        dedent(root, rel)?;
        return Ok(());
    }
    let mut order = Order::load(root);
    let mut names = effective_names(root, &parent, &order)?;
    let at = names
        .iter()
        .position(|n| *n == name)
        .ok_or_else(|| KbError(format!("{rel} is not in {parent:?}")))?;
    let to = match action {
        "up" if at > 0 => at - 1,
        "down" if at + 1 < names.len() => at + 1,
        "up" | "down" => return Ok(()),
        other => return Err(KbError(format!("unknown order action {other:?}"))),
    };
    names.swap(at, to);
    order.set(&parent, names);
    order.save(root)?;
    Ok(())
}

/// Purpose: Delete a note, or a directory with everything under it.
///
/// There is no trash: the page asks for confirmation, and this removes the
/// entry from disk.
///
/// # Contract
/// - **Serves:** `POST /api/note/delete`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Delete.
/// - **Up:** `crate::web::delete_note`.
/// - **Down:** `safe_path`, `fs::remove_file`, `fs::remove_dir_all`, `Order::save`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn delete(root: &Path, rel: &str) -> Result<(), KbError> {
    let rel = rel.trim();
    let path = safe_path(root, rel, Target::Read)?;
    if path == root {
        return Err(KbError("the KB root cannot be deleted".to_string()));
    }
    if path.is_dir() {
        fs::remove_dir_all(&path)?;
    } else if path.exists() {
        fs::remove_file(&path)?;
    } else {
        return Err(KbError(format!("{rel} does not exist")));
    }
    let mut order = Order::load(root);
    let parent = parent_of(rel).to_string();
    if order.0.contains_key(&parent) {
        order.drop_name(&parent, name_of(rel));
        order.save(root)?;
    }
    Ok(())
}

/// Purpose: Store an image beside its note and return the root-relative URL main.py inserted.
///
/// An unnamed clipboard blob gets `uuid.uuid4().hex[:8]`-style randomness from
/// the MIME type's extension; a dropped or selected named file keeps its name.
///
/// # Contract
/// - **Serves:** `POST /api/note/image`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The editor.
/// - **Up:** `crate::web::note_image`.
/// - **Down:** `safe_path`, `fs::write`, `random_attachment_stem`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn save_image(
    root: &Path,
    dir_rel: &str,
    bytes: &[u8],
    filename: Option<&str>,
    content_type: &str,
) -> Result<String, KbError> {
    let dir_rel = dir_rel.trim();
    let name = match filename.map(str::trim).filter(|name| !name.is_empty()) {
        Some(original) => safe_image_name(original),
        None => format!(
            "{}.{}",
            random_attachment_stem(),
            image_extension(content_type)
        ),
    };
    let dir = if dir_rel.is_empty() {
        root.join(ATTACHMENT_DIR)
    } else {
        let base = safe_path(root, dir_rel, Target::Read)?;
        base.join(ATTACHMENT_DIR)
    };
    fs::create_dir_all(&dir)?;
    let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, "png"));
    let mut name = format!("{stem}.{ext}");
    let mut n = 1;
    while dir.join(&name).exists() {
        name = format!("{stem}-{n}.{ext}");
        n += 1;
    }
    fs::write(dir.join(&name), bytes)?;
    let rel = if dir_rel.is_empty() {
        format!("{ATTACHMENT_DIR}/{name}")
    } else {
        format!("{dir_rel}/{ATTACHMENT_DIR}/{name}")
    };
    // Not `/files/…`: main.py returned the actual path relative to the root,
    // which is also what existing notes and exported Markdown contain.
    Ok(format!("/{rel}"))
}

/// Purpose: Make one safe filename using main.py's character replacement and extension rules.
///
/// No directory component survives, and a missing or unknown extension becomes
/// `.png`, so a pasted blob always lands in `.attachment/` under a name this
/// server chose.
///
/// # Contract
/// - **Serves:** `save_image`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The editor.
/// - **Up:** `save_image`.
/// - **Down:** `random_attachment_stem`.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn safe_image_name(original: &str) -> String {
    let name: String = original
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = if name.is_empty() {
        random_attachment_stem()
    } else {
        name
    };
    let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, "png"));
    let ext = match ext.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "avif" | "bmp" => {
            ext.to_ascii_lowercase()
        }
        _ => "png".to_string(),
    };
    let stem = if stem.is_empty() { "image" } else { stem };
    format!("{stem}.{ext}")
}

/// Purpose: Match main.py's extension fallback for an unnamed clipboard blob.
/// Contract: `save_image`; only a known image extension is emitted.
fn image_extension(content_type: &str) -> &'static str {
    match content_type.split(';').next().unwrap_or("").trim() {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/avif" => "avif",
        "image/bmp" => "bmp",
        _ => "png",
    }
}

/// Purpose: Produce the eight lowercase hexadecimal characters main.py took from UUID4.
///
/// OS entropy first, with a process-random fallback, so an unnamed paste never
/// collides with an earlier one.
///
/// # Contract
/// - **Serves:** `safe_image_name`, when the request named no file.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The editor.
/// - **Up:** `safe_image_name`.
/// - **Down:** `/dev/urandom`, `RandomState::build_hasher`.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn random_attachment_stem() -> String {
    let mut bytes = [0u8; 4];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes))
        .is_err()
    {
        use std::hash::{BuildHasher, Hasher};
        bytes = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish()
            .to_le_bytes()[..4]
            .try_into()
            .expect("four bytes");
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Purpose: The files a ZIP of `dir_rel` should carry, as paths relative to the root.
///
/// The same visibility rule the tree uses, plus attachments: a note that shows a
/// picture must not arrive as a broken link.
///
/// # Contract
/// - **Serves:** `zip`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
/// - **Up:** `zip`.
/// - **Down:** `safe_path`, `visible`, `fs::read_dir`.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn collect_files(root: &Path, dir_rel: &str) -> Result<Vec<PathBuf>, KbError> {
    let start = if dir_rel.is_empty() {
        root.to_path_buf()
    } else {
        safe_path(root, dir_rel, Target::Read)?
    };
    let mut out = Vec::new();
    let mut stack = vec![(start, false)];
    while let Some((dir, in_attachment)) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                // `.attachment/` is hidden from the tree, but its images belong
                // to the notes, so a ZIP carries them.
                if visible(&name, true) || name == ATTACHMENT_DIR {
                    stack.push((path, name == ATTACHMENT_DIR));
                }
            } else if in_attachment {
                // Images are part of the notes: a note that shows a picture must
                // not arrive as a broken link.
                if !name.starts_with('.') {
                    out.push(path);
                }
            } else if visible(&name, false) && name.ends_with(".md") {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}
/// Purpose: Build a ZIP of the KB, or of one subtree, as the bytes to download.
///
/// # Contract
/// - **Serves:** `GET /api/notes/zip`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
/// - **Up:** `crate::web::notes_zip`.
/// - **Down:** `collect_files`, `flate2::write::DeflateEncoder`, `crc32fast`.
/// - **Verify:** `cargo test -p loong-kb notes`.
pub fn zip(root: &Path, dir_rel: Option<&str>) -> Result<Vec<u8>, KbError> {
    let base = dir_rel.unwrap_or("").trim();
    let files = collect_files(root, base)?;
    let mut entries: Vec<ZipEntry> = Vec::new();
    let mut total = 0usize;
    for path in files {
        let rel = path
            .strip_prefix(root)
            .map_err(|_| KbError("a file left the KB root".to_string()))?;
        let name = rel.to_string_lossy().replace('\\', "/");
        let bytes = fs::read(&path)?;
        total += bytes.len();
        if total > MAX_ZIP_BYTES {
            return Err(KbError(format!(
                "the archive would exceed {} MiB; download a subdirectory instead",
                MAX_ZIP_BYTES / (1024 * 1024)
            )));
        }
        let mtime_ms = mtime_ns(&fs::metadata(&path)?) / 1_000_000;
        entries.push(ZipEntry::new(name, &bytes, mtime_ms));
    }
    Ok(assemble(&entries))
}

/// Purpose: The largest archive this server will build, so one click cannot exhaust memory.
/// Contract: `zip`; a subdirectory download is the way past it.
const MAX_ZIP_BYTES: usize = 256 * 1024 * 1024;

/// Purpose: One file's compressed body plus what its two headers need to repeat.
///
/// # Contract
/// - **Serves:** `zip`, `assemble`, `push_central`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
/// - **Up:** `zip`.
/// - **Down:** `flate2` (deflate), `crc32fast` (CRC-32).
/// - **Verify:** `cargo test -p loong-kb notes`.
struct ZipEntry {
    /// Path inside the archive, `/`-separated.
    name: String,
    /// CRC-32 of the uncompressed bytes.
    crc: u32,
    /// Deflated bytes.
    body: Vec<u8>,
    /// Uncompressed length, needed in both headers.
    size: u32,
    /// DOS date and time fields.
    time: u16,
    /// DOS date field.
    date: u16,
}

impl ZipEntry {
    /// Purpose: Deflate one file and record the facts both headers repeat.
    ///
    /// # Contract
    /// - **Serves:** `zip`.
    /// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
    /// - **Up:** `zip`.
    /// - **Down:** `flate2::write::DeflateEncoder`, `crc32fast::hash`, `dos_datetime`.
    /// - **Verify:** `cargo test -p loong-kb notes`.
    fn new(name: String, bytes: &[u8], mtime_ms: i64) -> Self {
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        // Writing into a Vec cannot fail; a failure here would be a bug, not input.
        let _ = encoder.write_all(bytes);
        let body = encoder.finish().unwrap_or_default();
        let (time, date) = dos_datetime(mtime_ms);
        ZipEntry {
            name,
            crc: crc32fast::hash(bytes),
            body,
            size: bytes.len() as u32,
            time,
            date,
        }
    }
}

/// Purpose: Put a local header, the deflated body, then the central directory, then the end record.
///
/// One pass over the entries, so a file is never held in memory twice.
///
/// # Contract
/// - **Serves:** `zip`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
/// - **Up:** `zip`.
/// - **Down:** `push_local`, `push_central`, `push_eocd`.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn assemble(entries: &[ZipEntry]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for entry in entries {
        let offset = out.len() as u32;
        push_local(&mut out, entry);
        out.extend_from_slice(&entry.body);
        push_central(&mut central, entry, offset);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    push_eocd(&mut out, entries.len() as u16, cd_size, cd_offset);
    out
}

/// Purpose: Write one local file header (30 bytes) plus its name.
///
/// # Contract
/// - **Serves:** `assemble`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
/// - **Up:** `assemble`.
/// - **Down:** nothing; it copies the entry's fields and name into `out`.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn push_local(out: &mut Vec<u8>, entry: &ZipEntry) {
    let name = entry.name.as_bytes();
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
    out.extend_from_slice(&FLAG_UTF8.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes()); // deflate
    out.extend_from_slice(&entry.time.to_le_bytes());
    out.extend_from_slice(&entry.date.to_le_bytes());
    out.extend_from_slice(&entry.crc.to_le_bytes());
    out.extend_from_slice(&(entry.body.len() as u32).to_le_bytes());
    out.extend_from_slice(&entry.size.to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra field length
    out.extend_from_slice(name);
}

/// Purpose: Write one central directory record, which repeats the header and adds the offset.
///
/// A missing field here makes an archive that lists nothing, so the order of the
/// fields matters more than their values.
///
/// # Contract
/// - **Serves:** `assemble`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
/// - **Up:** `assemble`.
/// - **Down:** nothing; it copies the entry's fields, the offset and the name into `out`.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn push_central(out: &mut Vec<u8>, entry: &ZipEntry, offset: u32) {
    let name = entry.name.as_bytes();
    out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version made by
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&FLAG_UTF8.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&entry.time.to_le_bytes());
    out.extend_from_slice(&entry.date.to_le_bytes());
    out.extend_from_slice(&entry.crc.to_le_bytes());
    out.extend_from_slice(&(entry.body.len() as u32).to_le_bytes());
    out.extend_from_slice(&entry.size.to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra
    out.extend_from_slice(&0u16.to_le_bytes()); // comment
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
    out.extend_from_slice(&0u32.to_le_bytes()); // external attributes
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(name);
}

/// Purpose: Write the end-of-central-directory record that closes the archive.
/// Contract: `assemble`; the readers use its counts and offsets, so it must be last.
fn push_eocd(out: &mut Vec<u8>, count: u16, cd_size: u32, cd_offset: u32) {
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // this disk
    out.extend_from_slice(&0u16.to_le_bytes()); // disk with the directory
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment length
}

/// Purpose: The general-purpose flag bit that says names are UTF-8.
/// Contract: both header writers; a Chinese filename must survive the round trip.
const FLAG_UTF8: u16 = 0x0800;

/// Purpose: Convert a millisecond timestamp into the DOS date and time fields.
///
/// ZIP predates the Unix epoch: the date field counts from 1980, and a zeroed
/// date is invalid, so a pre-1980 or unknown mtime becomes 1980-01-01 00:00.
///
/// # Contract
/// - **Serves:** `ZipEntry::new`.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
/// - **Up:** `ZipEntry::new`.
/// - **Down:** integer arithmetic only; no date crate.
/// - **Verify:** `cargo test -p loong-kb notes`.
fn dos_datetime(mtime_ms: i64) -> (u16, u16) {
    let secs = mtime_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    if year < 1980 {
        return (0, (1 << 5) | 1); // 1980-01-01 00:00
    }
    let year = year.min(2107) as u16;
    let hour = (rem / 3600) as u16;
    let minute = ((rem % 3600) / 60) as u16;
    let second = (rem % 60) as u16;
    let time = (hour << 11) | (minute << 5) | (second / 2);
    let date = ((year - 1980) << 9) | ((month as u16) << 5) | day as u16;
    (time, date)
}

/// Purpose: Turn days since 1970-01-01 into a civil (year, month, day).
/// Contract: `dos_datetime`; Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}
