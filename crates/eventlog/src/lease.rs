//! Purpose: One writer per workspace, as a lease file the whole machine can see.
//!
//! # Contract
//! - **Serves:** `Kernel::spawn_child`, which serializes write-capable children on it.
//! - **Design:** `docs/design/multi-agent.md` §5.
//! - **Upstream:** `crates/kernel/src/turn/agent.rs`.
//! - **Downstream:** the same primitive `lock_writer` uses for one writer per log: an
//!   advisory lock an operating system drops when the process dies.
//! - **Verify:** `cargo test -p loong-eventlog lease`
//!
//! Why a file and not a counter: a counter inside one process cannot stop a second
//! `loongagent`, a TUI session or a server from writing the same tree at the same time.
//! The lease can, and it costs one `flock`-shaped call.
//!
//! Its honest limit is stated where it is used: it binds the **file tools**. A `shell`
//! command that writes never asks for the lease. Inside one session the kernel's write
//! slot is the unconditional layer; this lease is what makes *other* processes queue too.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Purpose: Where the lease lives inside a workspace.
/// Serves: `WorkspaceLease::acquire`, `try_acquire` and `acquire_blocking`.
/// Design: `docs/design/multi-agent.md` §5.
/// Up: a workspace root.
/// Down: the `.loongagent/` directory the rest of the tooling already uses.
/// Verify: `cargo test -p loong-eventlog lease`.
const LEASE_DIR: &str = ".loongagent";
/// Purpose: The lease file's name inside `LEASE_DIR`.
/// Serves: the three entry points, and an operator who wants to see who holds it.
/// Design: `docs/design/multi-agent.md` §5.
/// Up: `lease_path`.
/// Down: nothing; a string.
/// Verify: `cargo test -p loong-eventlog lease`.
const LEASE_FILE: &str = "write.lease";

/// Purpose: Why a write lease could not be taken.
/// Serves: the tool result a refused child reads, and the parent's decision to retry.
/// Design: `docs/design/multi-agent.md` §5.
/// Up: the three entry points.
/// Down: the caller's message, which names the holder when it can.
/// Verify: `cargo test -p loong-eventlog lease`.
#[derive(Debug)]
pub enum LeaseError {
    /// Another holder has it. `holder` is whatever the holder wrote, when readable.
    Held {
        /// Who holds it, as the holder described itself.
        holder: Option<String>,
    },
    /// The file could not be created or locked for a reason that is not contention.
    Io(std::io::Error),
}

impl std::fmt::Display for LeaseError {
    /// Purpose: Render a refusal as the sentence a child or a person reads.
    /// Serves: the tool result of a refused write, and the parent reading it.
    /// Design: `docs/design/multi-agent.md` §5.
    /// Up: `LeaseError`.
    /// Down: the message in `tool.result`.
    /// Verify: `cargo test -p loong-eventlog lease`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LeaseError::Held { holder: Some(who) } => write!(
                f,
                "the workspace write lease is held by {who}; only one agent writes at a time"
            ),
            LeaseError::Held { holder: None } => {
                write!(
                    f,
                    "the workspace write lease is held; only one agent writes at a time"
                )
            }
            LeaseError::Io(e) => write!(f, "the workspace write lease could not be taken: {e}"),
        }
    }
}

/// Purpose: A held workspace write lease, released when dropped.
/// Serves: the write-capable child's thread, which holds it for as long as it may write.
/// Design: `docs/design/multi-agent.md` §5.
/// Up: `WorkspaceLease::try_acquire` or `acquire_blocking`.
/// Down: `Drop`, which closes the file and so releases the operating system's lock.
/// Verify: `cargo test -p loong-eventlog lease`.
#[derive(Debug)]
pub struct WorkspaceLease {
    /// The handle whose open lock *is* the lease; closing it releases the lease.
    file: File,
    /// The path, for the error a second writer gets.
    path: PathBuf,
}

impl WorkspaceLease {
    /// Purpose: Take the lease now, or say who has it.
    /// Serves: a write-capable spawn that must not wait behind another agent.
    /// Design: `docs/design/multi-agent.md` §5.
    /// Up: a workspace root.
    /// Down: `WorkspaceLease::hold`, and through it the lease file.
    /// Verify: `cargo test -p loong-eventlog lease`.
    pub fn try_acquire(cwd: &Path) -> Result<Self, LeaseError> {
        Self::hold(cwd, Duration::ZERO)
    }

    /// Purpose: Wait up to `wait` for the lease, then give up naming the holder.
    /// Serves: a second write-capable child, which queues rather than failing outright.
    /// Design: `docs/design/multi-agent.md` §5.
    /// Up: a workspace root and a patience.
    /// Down: `WorkspaceLease::hold`.
    /// Verify: `cargo test -p loong-eventlog lease`.
    pub fn acquire_blocking(cwd: &Path, wait: Duration) -> Result<Self, LeaseError> {
        Self::hold(cwd, wait)
    }

    /// Purpose: Where this lease lives, for a message that points at the file.
    /// Serves: the refusal text and an operator looking for it.
    /// Design: `docs/design/multi-agent.md` §5.
    /// Up: a held lease.
    /// Down: nothing.
    /// Verify: `cargo test -p loong-eventlog lease`.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Purpose: The one place the lock is taken, retried and annotated.
    /// Serves: `try_acquire` and `acquire_blocking`.
    /// Design: `docs/design/multi-agent.md` §5.
    /// Up: a workspace root and how long to wait.
    /// Down: `File::try_lock`, `read_holder` and `write_holder`.
    /// Verify: `cargo test -p loong-eventlog lease`.
    fn hold(cwd: &Path, wait: Duration) -> Result<Self, LeaseError> {
        let path = lease_path(cwd);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(LeaseError::Io)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(LeaseError::Io)?;

        let deadline = Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(LeaseError::Held {
                            holder: read_holder(&path),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(LeaseError::Io(e)),
            }
        }
        write_holder(&path);
        Ok(Self { file, path })
    }
}

impl Drop for WorkspaceLease {
    /// Purpose: Release the lease by closing the locked handle; the operating system does the rest.
    /// Contract: `docs/design/multi-agent.md` §5.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Purpose: The lease file's path inside a workspace.
/// Serves: the three entry points and the holder note.
/// Design: `docs/design/multi-agent.md` §5.
/// Up: a workspace root.
/// Down: `LeaseError`'s message and `read_holder`.
/// Verify: `cargo test -p loong-eventlog lease`.
pub fn lease_path(cwd: &Path) -> PathBuf {
    cwd.join(LEASE_DIR).join(LEASE_FILE)
}

/// Purpose: Read who claims the lease, for a refusal that names somebody.
/// Serves: `LeaseError::Held`, so "somebody is writing" becomes "this process is".
/// Design: `docs/design/multi-agent.md` §5.
/// Up: the lease path.
/// Down: `WorkspaceLease::hold`'s error.
/// Verify: `cargo test -p loong-eventlog lease`.
fn read_holder(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let holder = text.trim();
    if holder.is_empty() {
        None
    } else {
        Some(holder.to_string())
    }
}

/// Purpose: Record this process as the holder, so a refused sibling can say who.
/// Serves: the error a refused child reads.
/// Design: `docs/design/multi-agent.md` §5.
/// Up: `WorkspaceLease::hold`, after the lock is taken.
/// Down: `read_holder`.
/// Verify: `cargo test -p loong-eventlog lease`.
fn write_holder(path: &Path) {
    // A failure here cannot break the lease — the lock is what excludes, the note is
    // only what names the holder — so it is deliberately not fatal.
    let note = format!("pid {}", std::process::id());
    let _ = std::fs::write(path, note);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Purpose: A workspace directory whose lease is a private file, removed when the test ends.
    /// Serves: every lease test, so one test's holder cannot leak into another's.
    /// Design: `docs/design/multi-agent.md` §5.
    /// Up: the tests in this module.
    /// Down: `Temp::new` and `Temp::drop`; the tests' `.0` path.
    /// Verify: `cargo test -p loong-eventlog lease`.
    struct Temp(PathBuf);

    impl Temp {
        /// Purpose: Create a fresh directory for one lease test.
        /// Contract: `lease` test fixtures.
        fn new() -> Self {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "loong-lease-{}-{}",
                std::process::id(),
                N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }
    }

    impl Drop for Temp {
        /// Purpose: Remove the test's workspace, passing or failing.
        /// Contract: `lease` test fixtures.
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Purpose: Pins that the second writer is refused and told who holds the lease.
    #[test]
    fn a_second_writer_is_refused_and_told_who_holds_it() {
        let t = Temp::new();
        let first = WorkspaceLease::try_acquire(&t.0).expect("the first writer gets it");
        let err = WorkspaceLease::try_acquire(&t.0).expect_err("the second is refused");
        let text = err.to_string();
        assert!(text.contains("held"), "{text}");
        assert!(
            text.contains(&format!("pid {}", std::process::id())),
            "the holder is named: {text}"
        );
        drop(first);
    }

    /// Purpose: Pins that dropping a lease frees it for the next writer.
    #[test]
    fn a_dropped_lease_is_acquirable() {
        let t = Temp::new();
        let first = WorkspaceLease::try_acquire(&t.0).expect("first");
        drop(first);
        let second = WorkspaceLease::try_acquire(&t.0).expect("the lease is free again");
        drop(second);
    }

    /// Purpose: Pins that a stale note left by a dead process does not block a new writer.
    #[test]
    fn a_lease_file_left_by_a_dead_process_is_acquirable() {
        let t = Temp::new();
        let path = lease_path(&t.0);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "pid 999999").unwrap();
        // Nothing holds the operating-system lock behind that note, so the lease is free.
        let lease = WorkspaceLease::try_acquire(&t.0).expect("a stale note is not a lease");
        assert_eq!(lease.path(), path.as_path());
        drop(lease);
    }

    /// Purpose: Pins that waiting gives up with `Held` rather than blocking forever.
    #[test]
    fn waiting_gives_up_and_names_the_holder() {
        let t = Temp::new();
        let held = WorkspaceLease::try_acquire(&t.0).expect("first");
        let started = Instant::now();
        let err = WorkspaceLease::acquire_blocking(&t.0, Duration::from_millis(50))
            .expect_err("the wait cannot outlast the holder");
        assert!(matches!(err, LeaseError::Held { .. }), "{err:?}");
        assert!(
            started.elapsed() >= Duration::from_millis(40),
            "it waited rather than failing at once"
        );
        drop(held);
    }

    /// Purpose: Pins that two threads never hold the lease at once — the invariant, counted.
    #[test]
    fn two_threads_never_hold_it_at_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let t = Temp::new();
        let cwd = Arc::new(t.0.clone());
        let inside = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let mut threads = Vec::new();
        for _ in 0..2 {
            let cwd = Arc::clone(&cwd);
            let inside = Arc::clone(&inside);
            let peak = Arc::clone(&peak);
            threads.push(std::thread::spawn(move || {
                for _ in 0..20 {
                    if let Ok(lease) = WorkspaceLease::try_acquire(&cwd) {
                        let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(1));
                        inside.fetch_sub(1, Ordering::SeqCst);
                        drop(lease);
                    }
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(peak.load(Ordering::SeqCst), 1, "one writer, ever");
    }
}
