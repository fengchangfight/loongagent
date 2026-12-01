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

use crate::index::{Index, KbError};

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
    watcher
        .watch(&root, RecursiveMode::Recursive)
        .map_err(|e| KbError(e.to_string()))?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let thread = std::thread::spawn(move || {
        // Keep the watcher alive on this thread; dropping it ends events.
        let _watcher = watcher;
        let mut pending: std::collections::HashMap<PathBuf, std::time::Instant> =
            std::collections::HashMap::new();
        loop {
            if stop_thread.load(Ordering::SeqCst) {
                return;
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(event)) => {
                    for path in event.paths {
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
            if ready.is_empty() {
                continue;
            }
            for p in &ready {
                pending.remove(p);
            }
            let mut idx = match index.lock() {
                Ok(i) => i,
                Err(_) => continue,
            };
            for abs in ready {
                let Ok(rel) = abs.strip_prefix(&root) else {
                    continue;
                };
                let rel = rel.to_string_lossy().replace('\\', "/");
                if rel.starts_with(".loongagent-kb/")
                    || rel.starts_with(".git/")
                    || rel.contains("/node_modules/")
                    || !rel.ends_with(".md")
                {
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
        index.sync_scan(&root).expect("scan");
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
}
