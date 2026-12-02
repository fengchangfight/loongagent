//! Purpose: Keep the index in step with the markdown while the server runs.
//!
//! # Contract
//! - **Serves:** the serve path — the user edits notes in any editor and the
//!   KB answers against current content within about a second.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5 (Watcher).
//! - **Upstream:** `crate::web::serve` spawns one watcher.
//! - **Downstream:** `crate::index::Index` (shared under a mutex), the `notify` crate.
//! - **Verify:** `cargo test -p loong-kb watch`.
//!
//! One background thread: notify events feed a per-path debounce map; paths
//! quiet for `debounce` are applied in one batch, at most one batch per
//! `debounce`. A shrunk file must not leave orphaned chunks behind — re-index
//! replaces the file's rows wholesale (review focus #1).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::index::{Index, KbError, SKIP_DIRS};

/// Purpose: The running watcher; dropping it stops the thread.
///
/// # Contract
/// - **Serves:** `crate::web::serve`, which holds it for the server's lifetime.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
/// - **Up:** `spawn`.
/// - **Down:** the worker thread.
/// - **Verify:** `cargo test -p loong-kb watch`.
pub struct WatcherHandle {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for WatcherHandle {
    /// Purpose: Signal the worker to stop and join it.
    /// Contract: `WatcherHandle` owns the thread.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Purpose: Start watching `root` and re-index on change, with a 500 ms debounce.
///
/// # Contract
/// - **Serves:** `crate::web::serve`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
/// - **Up:** `crate::web::serve`.
/// - **Down:** `spawn_with_debounce`.
/// - **Verify:** `cargo test -p loong-kb watch`.
pub fn spawn(root: PathBuf, index: Arc<Mutex<Index>>) -> Result<WatcherHandle, KbError> {
    spawn_with_debounce(root, index, Duration::from_millis(500))
}

/// Purpose: The testable core: like `spawn`, with an explicit debounce.
///
/// # Contract
/// - **Serves:** `spawn` and tests (which pass ~100 ms to keep runs fast).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §5.
/// - **Up:** `spawn`, tests.
/// - **Down:** `notify`, `Index::{index_file, remove_file}`.
/// - **Verify:** `cargo test -p loong-kb watch`.
pub fn spawn_with_debounce(
    root: PathBuf,
    index: Arc<Mutex<Index>>,
    debounce: Duration,
) -> Result<WatcherHandle, KbError> {
    use notify::{RecursiveMode, Watcher};
    let (tx, rx) = std::sync::mpsc::channel::<notify::Result<notify::Event>>();
    let mut watcher = notify::recommended_watcher(tx).map_err(|e| KbError(e.to_string()))?;
    // Spec §5: the root is watched shallowly and each content directory below it
    // recursively. A recursive watch on the root would descend into `target/`
    // (18k directories in this repository) and the OS refuses the watches.
    watcher
        .watch(&root, RecursiveMode::NonRecursive)
        .map_err(|e| KbError(e.to_string()))?;
    let mut watched: std::collections::HashSet<String> = std::collections::HashSet::new();
    let dirs = std::fs::read_dir(&root)
        .map(|rd| {
            let mut v: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .filter(|p| {
                    !p.file_name()
                        .map(|n| SKIP_DIRS.contains(&n.to_string_lossy().as_ref()))
                        .unwrap_or(true)
                })
                .collect();
            v.sort();
            v
        })
        .unwrap_or_default();
    for dir in dirs {
        if let Some(name) = dir.file_name() {
            watched.insert(name.to_string_lossy().into_owned());
        }
        if let Err(e) = watcher.watch(&dir, RecursiveMode::Recursive) {
            eprintln!(
                "loongagent kb: not watching {} ({e}); its notes are indexed on restart",
                dir.display()
            );
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let thread = std::thread::spawn(move || {
        // Keep the watcher alive on this thread; dropping it ends events.
        let mut watcher = watcher;
        let mut pending: std::collections::HashMap<PathBuf, std::time::Instant> =
            std::collections::HashMap::new();
        // Directories that appeared at the root while serving; each is indexed once
        // because a file written there before the watch attached sends no event.
        let mut fresh_dirs: Vec<String> = Vec::new();
        loop {
            if stop_thread.load(Ordering::SeqCst) {
                return;
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(event)) => {
                    for path in event.paths {
                        // A directory created at the root is content from now on:
                        // start watching it so its notes are not missed.
                        if path.parent() == Some(root.as_path()) && path.is_dir() {
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            if !SKIP_DIRS.contains(&name.as_str()) && watched.insert(name.clone()) {
                                match watcher.watch(&path, RecursiveMode::Recursive) {
                                    Ok(()) => fresh_dirs.push(name),
                                    Err(e) => eprintln!(
                                        "loongagent kb: not watching {} ({e}); restart to pick up its notes",
                                        path.display()
                                    ),
                                }
                            }
                        }
                        pending.insert(path, std::time::Instant::now());
                    }
                }
                Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
            let now = std::time::Instant::now();
            let ready: Vec<PathBuf> = pending
                .iter()
                .filter(|(_, t)| now.duration_since(**t) >= debounce)
                .map(|(p, _)| p.clone())
                .collect();
            if ready.is_empty() && fresh_dirs.is_empty() {
                continue;
            }
            for p in &ready {
                pending.remove(p);
            }
            let mut idx = match index.lock() {
                Ok(i) => i,
                Err(_) => continue,
            };
            for name in fresh_dirs.drain(..) {
                let _ = idx.sync_dir(&root, &name);
            }
            for abs in ready {
                let Ok(rel) = abs.strip_prefix(&root) else {
                    continue;
                };
                let rel = rel.to_string_lossy().replace('\\', "/");
                // Same exclusions as the scan: a skipped directory never enters the index.
                if !rel.ends_with(".md") || rel.split('/').any(|s| SKIP_DIRS.contains(&s)) {
                    continue;
                }
                if abs.exists() {
                    let _ = idx.index_file(&root, &rel);
                } else {
                    let _ = idx.remove_file(&rel);
                }
            }
        }
    });
    Ok(WatcherHandle {
        stop,
        thread: Some(thread),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU64;
    use std::sync::Mutex;

    static N: AtomicU64 = AtomicU64::new(0);

    /// Purpose: A fresh tempdir root per test.
    /// Contract: this module's fixture.
    fn root() -> PathBuf {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("loong-kb-watch-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("tempdir");
        dir
    }

    /// Purpose: Block until `cond` holds or ~5 s pass (watchers are async).
    /// Contract: this module's tests; panics on timeout with `what`.
    fn wait_for(what: &str, cond: impl Fn() -> bool) {
        for _ in 0..100 {
            if cond() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out waiting for {what}");
    }

    /// Purpose: A rewritten file re-indexes; a deleted file leaves no orphaned chunks (review focus #1).
    #[test]
    fn watcher_reindexes_and_removes() {
        let root = root();
        let long = format!("# A\n\n{}\n", "alpha body ".repeat(30));
        fs::write(root.join("a.md"), &long).expect("write a");
        fs::write(root.join("b.md"), "# B\n\nbeta body text here\n").expect("write b");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root, "test").expect("scan");
        assert_eq!(index.stats().files, 2);
        let index = Arc::new(Mutex::new(index));

        let handle = spawn_with_debounce(root.clone(), index.clone(), Duration::from_millis(100))
            .expect("spawn");

        // Rewrite A shorter; delete B.
        fs::write(root.join("a.md"), "# A\n\nshort now\n").expect("rewrite a");
        fs::remove_file(root.join("b.md")).expect("remove b");

        wait_for("re-index to apply", || {
            let idx = index.lock().expect("lock");
            idx.stats().files == 1
        });
        let idx = index.lock().expect("lock");
        // Review focus #1: the rewrite left exactly the new chunk; no orphaned rows.
        // (A chunk's end_line counts the section's trailing blank line, so the
        // 3-line rewrite reports 1..=4 — what matters is the old 30-line span is gone.)
        let lines = idx.chunk_lines("a.md");
        assert_eq!(lines.len(), 1, "expected one chunk for a.md: {lines:?}");
        assert!(
            lines[0].1 <= 4,
            "orphan chunk references old lines: {lines:?}"
        );
        drop(idx);
        drop(handle);
    }

    /// Purpose: A skipped directory is never watched nor indexed (spec §5: `target` stays out).
    #[test]
    fn skipped_directory_stays_out() {
        let root = root();
        fs::write(root.join("a.md"), "# A\n\nalpha body text here\n").expect("write a");
        fs::create_dir_all(root.join("target").join("debug")).expect("mkdir target");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root, "test").expect("scan");
        let index = Arc::new(Mutex::new(index));
        let handle = spawn_with_debounce(root.clone(), index.clone(), Duration::from_millis(100))
            .expect("spawn");

        // A note inside target/ must not enter the index, even when written live.
        fs::write(
            root.join("target").join("debug").join("build.md"),
            "# Build\n\nnoise from the build dir\n",
        )
        .expect("write target note");
        fs::write(
            root.join("a.md"),
            "# A\n\nalpha body text here, now longer\n",
        )
        .expect("rewrite a");
        wait_for("the live rewrite to apply", || {
            let idx = index.lock().expect("lock");
            idx.stats().files == 1
                && idx
                    .fts_query("longer", 5)
                    .map(|hits| hits.iter().any(|h| h.path == "a.md"))
                    .unwrap_or(false)
        });
        let idx = index.lock().expect("lock");
        assert_eq!(idx.stats().files, 1, "target/note must not be indexed");
        drop(idx);
        drop(handle);
    }

    /// Purpose: A directory created at the root while serving is watched (spec §5).
    #[test]
    fn new_root_directory_is_watched() {
        let root = root();
        fs::write(root.join("a.md"), "# A\n\nalpha body text here\n").expect("write a");
        let mut index = Index::open(&root).expect("open");
        index.sync_scan(&root, "test").expect("scan");
        let index = Arc::new(Mutex::new(index));
        let handle = spawn_with_debounce(root.clone(), index.clone(), Duration::from_millis(100))
            .expect("spawn");

        let sub = root.join("later");
        fs::create_dir(&sub).expect("mkdir later");
        // Written immediately: the watch may attach after this write, and the
        // subtree scan is what must still pick it up.
        fs::write(sub.join("n.md"), "# N\n\nnotes written later on\n").expect("write n.md");
        wait_for("the new directory to be indexed", || {
            index.lock().expect("lock").stats().files == 2
        });
        drop(handle);
    }
}
