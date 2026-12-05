//! Purpose: The note tree, editor, delete, image and ZIP behaviour of `loong_kb::notes`.
//!
//! # Contract
//! - **Serves:** the proof that the KB page's write path is safe and reversible.
//! - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Tests.
//! - **Upstream:** nothing imports this file; it calls the crate directly.
//! - **Downstream:** `loong_kb::notes`; `flate2` to read the archive back.
//! - **Verify:** `cargo test -p loong-kb --test notes`.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use loong_kb::notes::{self, Kind, Saved, Target, WriteFail};

static N: AtomicU64 = AtomicU64::new(0);

/// Purpose: A fresh tempdir with a small tree, so every test starts from the same shape.
///
/// # Contract
/// - **Serves:** every test in this file.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Tests.
/// - **Up:** the tests.
/// - **Down:** `std::fs`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
fn root() -> PathBuf {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("loong-kb-notes-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("AI")).expect("mkdir");
    fs::create_dir_all(root.join(".loongagent-kb")).expect("mkdir state");
    fs::write(root.join("rust.md"), "# Rust\n\nsystems\n").expect("write");
    fs::write(root.join("AI/agent.md"), "# Agent\n\nloop\n").expect("write");
    fs::write(root.join("AI/llm.md"), "# LLM\n\nweights\n").expect("write");
    fs::write(root.join("AI/notes.txt"), "not markdown\n").expect("write");
    fs::write(root.join(".hidden.md"), "# hidden\n").expect("write");
    fs::write(root.join(".loongagent-kb/index.db"), "db\n").expect("write");
    root
}

/// Purpose: The names of one directory's children, in display order.
///
/// # Contract
/// - **Serves:** the tree tests.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §Tests.
/// - **Up:** the tree tests.
/// - **Down:** `Node`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
fn names(nodes: &[loong_kb::notes::Node]) -> Vec<String> {
    nodes.iter().map(|n| n.name.clone()).collect()
}

/// Purpose: Write an order file under the derived state directory.
///
/// # Contract
/// - **Serves:** the order tests.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §The tree.
/// - **Up:** the order tests.
/// - **Down:** `std::fs`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
fn write_order(root: &Path, json: &str) {
    fs::write(root.join(".loongagent-kb/order.json"), json).expect("order");
}

#[test]
/// Purpose: The tree shows directories and notes only, ordered by the order file then fallback.
fn tree_hides_state_and_honours_order() {
    let root = root();
    write_order(&root, r#"{ "": ["rust.md", "AI"] }"#);
    let tree = notes::tree(&root).expect("tree");
    assert_eq!(names(&tree), vec!["rust.md", "AI"]);
    assert_eq!(tree[0].kind, Kind::Note);
    assert_eq!(tree[1].path, "AI");
    // Recorded names first; the unlisted notes follow, case-insensitively.
    assert_eq!(names(&tree[1].children), vec!["agent.md", "llm.md"]);
    // Nothing from the hidden name, the non-markdown file, or the state directory.
    let flat = format!("{tree:?}");
    assert!(!flat.contains(".loongagent-kb"));
    assert!(!flat.contains("notes.txt"));
    assert!(!flat.contains(".hidden"));
}

#[test]
/// Purpose: Without an order file the fallback is directories first, then names.
fn tree_fallback_puts_directories_first() {
    let root = root();
    let tree = notes::tree(&root).expect("tree");
    assert_eq!(names(&tree), vec!["AI", "rust.md"]);
}

#[test]
/// Purpose: A recorded name with no file is pruned, so a delete needs no second write.
fn tree_prunes_stale_order_entries() {
    let root = root();
    write_order(&root, r#"{ "": ["gone.md", "rust.md"] }"#);
    let tree = notes::tree(&root).expect("tree");
    assert_eq!(names(&tree), vec!["rust.md", "AI"]);
}

#[test]
/// Purpose: `main.py`'s `.mdeditor_order.json` is imported when ours is absent — once.
fn legacy_order_is_imported_once() {
    let root = root();
    fs::write(
        root.join(".mdeditor_order.json"),
        r#"{ "": ["rust.md", "AI"] }"#,
    )
    .expect("legacy");
    let tree = notes::tree(&root).expect("tree");
    assert_eq!(names(&tree), vec!["rust.md", "AI"]);
    // Once ours exists, reordering writes ours and the legacy file stops mattering.
    notes::reorder(&root, "AI", "up").expect("reorder");
    let after = notes::tree(&root).expect("tree");
    assert_eq!(names(&after), vec!["AI", "rust.md"]);
}

#[test]
/// Purpose: Refused paths: absolute, `..`, empty, the state directory, non-markdown writes.
fn safe_path_refuses_the_dangerous_forms() {
    let root = root();
    for bad in [
        "",
        "/etc/passwd",
        "../escape.md",
        "a/../b.md",
        ".loongagent-kb/order.json",
    ] {
        assert!(
            notes::safe_path(&root, bad, Target::Read).is_err(),
            "{bad:?} should be refused"
        );
    }
    assert!(notes::safe_path(&root, "notes.txt", Target::Note).is_err());
    assert!(notes::safe_path(&root, "rust.md", Target::Note).is_ok());
}

#[test]
/// Purpose: A read returns the text and a version token; a non-UTF-8 file is a clean error.
fn read_round_trips_and_refuses_non_utf8() {
    let root = root();
    let note = notes::read(&root, "rust.md").expect("read");
    assert_eq!(note.content, "# Rust\n\nsystems\n");
    assert!(note.mtime > 0);
    fs::write(root.join("latin1.md"), [0xff, 0xfe, b'h', b'i']).expect("write");
    assert!(notes::read(&root, "latin1.md").is_err());
}

#[test]
/// Purpose: A stale version token is a conflict that carries the other writer's text.
fn write_with_stale_mtime_conflicts_then_force_wins() {
    let root = root();
    let note = notes::read(&root, "rust.md").expect("read");
    let (content, mtime) = match notes::write(&root, "rust.md", "mine\n", note.mtime - 1, false) {
        Err(WriteFail::Conflict { content, mtime }) => (content, mtime),
        other => panic!("expected a conflict, got {other:?}"),
    };
    assert_eq!(content, "# Rust\n\nsystems\n");
    assert_eq!(mtime, note.mtime);
    // The disk still holds the first writer's text.
    assert_eq!(
        fs::read_to_string(root.join("rust.md")).expect("read"),
        "# Rust\n\nsystems\n"
    );
    notes::write(&root, "rust.md", "mine\n", note.mtime - 1, true).expect("forced write");
    assert_eq!(
        fs::read_to_string(root.join("rust.md")).expect("read"),
        "mine\n"
    );
}

#[test]
/// Purpose: Unchanged text is never written, so opening a WYSIWYG editor cannot rewrite a file.
fn write_of_identical_text_does_not_touch_the_file() {
    let root = root();
    let note = notes::read(&root, "rust.md").expect("read");
    match notes::write(&root, "rust.md", &note.content, note.mtime, false).expect("no-op") {
        Saved::Unchanged(mtime) => assert_eq!(mtime, note.mtime),
        Saved::Written(_) => panic!("an identical save must not write"),
    }
}

#[test]
/// Purpose: Create, rename in place, move into a directory, and lift one level back out.
fn create_rename_move_dedent() {
    let root = root();
    let created = notes::create_note(&root, "AI", "new").expect("create");
    assert_eq!(created, "AI/new.md");
    assert_eq!(
        fs::read_to_string(root.join("AI/new.md")).expect("read"),
        ""
    );
    // A collision is refused, and the `.md` suffix is added exactly once.
    assert!(notes::create_note(&root, "AI", "new.md").is_err());
    assert!(notes::create_note(&root, "AI", "other.md").is_ok());

    let renamed = notes::rename(&root, "AI/new.md", "renamed").expect("rename");
    assert_eq!(renamed, "AI/renamed.md");
    assert!(!root.join("AI/new.md").exists());

    fs::create_dir_all(root.join("AI/deep")).expect("mkdir");
    let moved = notes::move_to(&root, "AI/renamed.md", "AI/deep").expect("move");
    assert_eq!(moved, "AI/deep/renamed.md");
    let back = notes::dedent(&root, "AI/deep/renamed.md").expect("dedent");
    assert_eq!(back, "AI/renamed.md");
    // The top level has no grandparent to lift into.
    assert!(notes::dedent(&root, "rust.md").is_err());
}

#[test]
/// Purpose: Rename keeps the entry's place in the order; a move appends it to the target.
fn rename_keeps_order_and_move_appends() {
    let root = root();
    write_order(&root, r#"{ "AI": ["llm.md", "agent.md"] }"#);
    notes::rename(&root, "AI/llm.md", "model").expect("rename");
    let tree = notes::tree(&root).expect("tree");
    let ai = tree.iter().find(|n| n.name == "AI").expect("AI");
    assert_eq!(names(&ai.children), vec!["model.md", "agent.md"]);

    fs::create_dir_all(root.join("Other")).expect("mkdir");
    notes::move_to(&root, "AI/agent.md", "Other").expect("move");
    let tree = notes::tree(&root).expect("tree");
    let other = tree.iter().find(|n| n.name == "Other").expect("Other");
    assert_eq!(names(&other.children), vec!["agent.md"]);
}

#[test]
/// Purpose: ▲▼ swap with the nearest sibling and stop at the edges without an error.
fn reorder_swaps_and_stops_at_the_edges() {
    let root = root();
    notes::reorder(&root, "AI/llm.md", "up").expect("up");
    let tree = notes::tree(&root).expect("tree");
    let ai = tree.iter().find(|n| n.name == "AI").expect("AI");
    assert_eq!(names(&ai.children), vec!["llm.md", "agent.md"]);
    notes::reorder(&root, "AI/llm.md", "up").expect("top edge");
    let tree = notes::tree(&root).expect("tree");
    let ai = tree.iter().find(|n| n.name == "AI").expect("AI");
    assert_eq!(names(&ai.children), vec!["llm.md", "agent.md"]);
    // Dedent appends at the end of the grandparent's list, not beside the old parent.
    notes::reorder(&root, "AI/llm.md", "dedent").expect("dedent");
    let tree = notes::tree(&root).expect("tree");
    assert_eq!(names(&tree), vec!["AI", "rust.md", "llm.md"]);
}

#[test]
/// Purpose: Deleting a file and a non-empty directory removes them from disk and the tree.
fn delete_removes_files_and_directories() {
    let root = root();
    notes::delete(&root, "rust.md").expect("delete file");
    assert!(!root.join("rust.md").exists());
    notes::delete(&root, "AI").expect("delete dir");
    assert!(!root.join("AI").exists());
    assert!(notes::delete(&root, "AI").is_err());
    assert!(notes::delete(&root, ".").is_err());
    let tree = notes::tree(&root).expect("tree");
    assert!(names(&tree).is_empty());
}

#[test]
/// Purpose: Pasting follows main.py: an unnamed blob gets an eight-hex name and a root URL.
fn pasted_image_gets_a_random_name_and_a_legacy_root_url() {
    let root = root();
    let url = notes::save_image(&root, "AI", b"png-bytes", None, "image/png").expect("image");
    let relative = url
        .strip_prefix("/AI/.attachment/")
        .expect("the same root-relative URL main.py returned");
    let stem = relative
        .strip_suffix(".png")
        .expect("the MIME type supplies the extension");
    assert_eq!(stem.len(), 8, "main.py used uuid.uuid4().hex[:8]");
    assert!(stem.chars().all(|c| c.is_ascii_hexdigit()), "{stem}");
    assert_eq!(
        fs::read(root.join("AI/.attachment").join(relative)).expect("image"),
        b"png-bytes"
    );

    let another = notes::save_image(&root, "AI", b"more", None, "image/png").expect("another");
    assert_ne!(
        url, another,
        "two unnamed clipboard images cannot overwrite one another"
    );
    assert!(another.starts_with("/AI/.attachment/"));
}

#[test]
/// Purpose: A named upload keeps its name and gets a suffix on collision, as main.py did.
fn named_image_upload_lands_in_attachment_with_a_suffix() {
    let root = root();
    let url = notes::save_image(&root, "AI", b"png-bytes", Some("my shot.png"), "image/png")
        .expect("image");
    assert_eq!(url, "/AI/.attachment/my shot.png");
    assert!(root.join("AI/.attachment/my shot.png").exists());
    let again =
        notes::save_image(&root, "AI", b"second", Some("my shot.png"), "image/png").expect("image");
    assert_eq!(again, "/AI/.attachment/my shot-1.png");
    // An unknown extension cannot become a path.
    let odd =
        notes::save_image(&root, "", b"x", Some("../../evil.sh"), "image/png").expect("image");
    assert_eq!(odd, "/.attachment/.._.._evil.png");
}

/// Purpose: Parse a ZIP this module built back into (name, bytes) pairs.
///
/// # Contract
/// - **Serves:** the ZIP tests; walks local headers until the central directory.
/// - **Design:** `docs/superpowers/specs/2026-12-05-kb-note-tree-editor.md` §ZIP export.
/// - **Up:** the ZIP tests.
/// - **Down:** `flate2::read::DeflateDecoder`.
/// - **Verify:** `cargo test -p loong-kb --test notes`.
fn unzip(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[i], b[i + 1]]) as usize;
    let u32_at =
        |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
    while at + 30 <= bytes.len() && u32_at(bytes, at) == 0x0403_4b50 {
        let method = u16_at(bytes, at + 8);
        let csize = u32_at(bytes, at + 18);
        let name_len = u16_at(bytes, at + 26);
        let extra_len = u16_at(bytes, at + 28);
        let name = String::from_utf8(bytes[at + 30..at + 30 + name_len].to_vec()).expect("name");
        let start = at + 30 + name_len + extra_len;
        let body = &bytes[start..start + csize];
        let mut reader = flate2::read::DeflateDecoder::new(body);
        let mut data = Vec::new();
        if method == 8 {
            reader.read_to_end(&mut data).expect("inflate");
        } else {
            data.extend_from_slice(body);
        }
        out.push((name, data));
        at = start + csize;
    }
    out
}

#[test]
/// Purpose: The archive holds the notes at their relative paths and inflates back to the same bytes.
fn zip_round_trips_and_excludes_state() {
    let root = root();
    let bytes = notes::zip(&root, None).expect("zip");
    let entries = unzip(&bytes);
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
    assert!(names.contains(&"rust.md"));
    assert!(names.contains(&"AI/agent.md"));
    assert!(!names.iter().any(|n| n.starts_with(".loongagent-kb/")));
    assert!(!names.contains(&".hidden.md"));
    let rust = entries.iter().find(|(n, _)| n == "rust.md").expect("rust");
    assert_eq!(rust.1, b"# Rust\n\nsystems\n");
    // The end record closes the file and reports the entry count.
    let tail = &bytes[bytes.len() - 22..];
    assert_eq!(
        u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]),
        0x0605_4b50
    );
    assert_eq!(
        u16::from_le_bytes([tail[10], tail[11]]) as usize,
        entries.len()
    );
}

#[test]
/// Purpose: `?dir=` narrows the archive to one subtree, at paths relative to the root.
fn zip_of_a_subdirectory_carries_only_that_subtree() {
    let root = root();
    let bytes = notes::zip(&root, Some("AI")).expect("zip");
    let names: Vec<String> = unzip(&bytes).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, vec!["AI/agent.md", "AI/llm.md"]);
    assert!(notes::zip(&root, Some("nope")).is_err());
}

#[test]
/// Purpose: An attachment is inside the archive even though its directory is hidden.
fn zip_includes_attachments() {
    let root = root();
    notes::save_image(&root, "AI", b"png-bytes", Some("pic.png"), "image/png").expect("image");
    let names: Vec<String> = unzip(&notes::zip(&root, None).expect("zip"))
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    assert!(names.contains(&"AI/.attachment/pic.png".to_string()));
}

#[test]
/// Purpose: The attachment directory is not a row in the tree, though a ZIP still carries it.
fn tree_does_not_show_the_attachment_directory() {
    let root = root();
    notes::save_image(&root, "AI", b"png-bytes", Some("pic.png"), "image/png").expect("image");
    let flat = format!("{:?}", notes::tree(&root).expect("tree"));
    assert!(
        !flat.contains(".attachment"),
        "the tree must not list attachments: {flat}"
    );
}
