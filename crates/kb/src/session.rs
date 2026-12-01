//! Purpose: The knowledge base's chat sessions, stored as JSONL beside the index.
//!
//! # Contract
//! - **Serves:** the web surface's session list and the chat turn's history.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §9.
//! - **Upstream:** `crate::web` (list/create/delete), `crate::chat` (append/history).
//! - **Downstream:** files under `<root>/.loongagent-kb/sessions/`.
//! - **Verify:** `cargo test -p loong-kb session`.
//!
//! Deliberately not a kernel session: one JSON object per line, no event tree,
//! no undo, no approvals. A corrupt line is skipped, not fatal — the session
//! still loads with what parses.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::index::KbError;

/// Purpose: One line in a session file: a user or assistant message.
///
/// # Contract
/// - **Serves:** history for the chat prompt and the web history endpoint.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §9.
/// - **Up:** `SessionStore::{append, history}`.
/// - **Down:** serde.
/// - **Verify:** `cargo test -p loong-kb session`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Record {
    /// A user question.
    User {
        /// The message text.
        content: String,
        /// Unix seconds when the message was recorded.
        ts: i64,
    },
    /// The assistant's answer, with the citations it made.
    Assistant {
        /// The answer text (citation markers validated and stripped as needed).
        content: String,
        /// Chunk ids the answer cited, in first-appearance order.
        citations: Vec<i64>,
        /// Every chunk id that was retrieved this turn, cited or not.
        retrieved: Vec<i64>,
        /// The rewritten self-contained question, when expansion rewrote one.
        rewritten: Option<String>,
        /// Unix seconds when the answer completed.
        ts: i64,
    },
}

/// Purpose: What the session list shows about one session.
///
/// # Contract
/// - **Serves:** `GET /api/sessions`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
/// - **Up:** `SessionStore::list`.
/// - **Down:** no calls; it is data.
/// - **Verify:** `cargo test -p loong-kb session`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SessionMeta {
    /// The file stem; also the id in URLs and WS paths.
    pub id: String,
    /// The first user message, truncated to 40 chars, or "new session".
    pub title: String,
    /// Unix seconds of the last record.
    pub updated_at: i64,
}

/// Purpose: The store over `.loongagent-kb/sessions/`.
///
/// # Contract
/// - **Serves:** web and chat.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §9.
/// - **Up:** `crate::web`.
/// - **Down:** the filesystem.
/// - **Verify:** `cargo test -p loong-kb session`.
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    /// Purpose: Open the store under the KB root, creating the directory.
    ///
    /// # Contract
    /// - **Serves:** `crate::web::serve`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §9.
    /// - **Up:** `crate::web::serve`.
    /// - **Down:** `std::fs::create_dir_all`.
    /// - **Verify:** `cargo test -p loong-kb session`.
    pub fn new(root: &Path) -> Result<Self, KbError> {
        let dir = root.join(".loongagent-kb").join("sessions");
        fs::create_dir_all(&dir)?;
        Ok(SessionStore { dir })
    }

    /// Purpose: Create an empty session and return its meta.
    ///
    /// # Contract
    /// - **Serves:** `POST /api/sessions`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §9.
    /// - **Up:** `crate::web`.
    /// - **Down:** `new_id`.
    /// - **Verify:** `cargo test -p loong-kb session`.
    pub fn create(&self) -> Result<SessionMeta, KbError> {
        let id = new_id(&self.dir);
        let path = self.dir.join(format!("{id}.jsonl"));
        fs::write(&path, "")?;
        let now = now_secs();
        Ok(SessionMeta {
            id,
            title: "new session".to_string(),
            updated_at: now,
        })
    }

    /// Purpose: List sessions, most recently active first.
    ///
    /// # Contract
    /// - **Serves:** `GET /api/sessions`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `crate::web`.
    /// - **Down:** `read_records`.
    /// - **Verify:** `cargo test -p loong-kb session`.
    pub fn list(&self) -> Result<Vec<SessionMeta>, KbError> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".jsonl") {
                continue;
            }
            let id = name.trim_end_matches(".jsonl").to_string();
            let records = read_records(&entry.path());
            let title = records
                .iter()
                .find_map(|r| match r {
                    Record::User { content, .. } => {
                        Some(content.chars().take(40).collect::<String>())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| "new session".to_string());
            let updated_at = records
                .iter()
                .map(|r| match r {
                    Record::User { ts, .. } | Record::Assistant { ts, .. } => *ts,
                })
                .max()
                .unwrap_or(0);
            out.push(SessionMeta {
                id,
                title,
                updated_at,
            });
        }
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        Ok(out)
    }

    /// Purpose: Append one record to a session's file.
    ///
    /// # Contract
    /// - **Serves:** `crate::chat::run_turn`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §9.
    /// - **Up:** `crate::chat`.
    /// - **Down:** file append.
    /// - **Verify:** `cargo test -p loong-kb session`.
    pub fn append(&self, id: &str, rec: &Record) -> Result<(), KbError> {
        let line = serde_json::to_string(rec).map_err(|e| KbError(e.to_string()))?;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(format!("{id}.jsonl")))?;
        use std::io::Write;
        writeln!(file, "{line}")?;
        Ok(())
    }

    /// Purpose: Read a session's records in order, skipping corrupt lines.
    ///
    /// # Contract
    /// - **Serves:** `crate::chat` (prompt history) and `GET /api/session/{id}/history`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §9.
    /// - **Up:** `crate::chat`, `crate::web`.
    /// - **Down:** `read_records`.
    /// - **Verify:** `cargo test -p loong-kb session`.
    pub fn history(&self, id: &str) -> Result<Vec<Record>, KbError> {
        Ok(read_records(&self.dir.join(format!("{id}.jsonl"))))
    }

    /// Purpose: Delete a session's file; a missing file is fine.
    ///
    /// # Contract
    /// - **Serves:** `DELETE /api/sessions/{id}`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §9.
    /// - **Up:** `crate::web`.
    /// - **Down:** `std::fs::remove_file`.
    /// - **Verify:** `cargo test -p loong-kb session`.
    pub fn delete(&self, id: &str) -> Result<(), KbError> {
        let path = self.dir.join(format!("{id}.jsonl"));
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

/// Purpose: Parse every good line in a session file; a missing file reads empty.
/// Contract: `SessionStore::{list, history}`; corrupt lines are skipped.
fn read_records(path: &Path) -> Vec<Record> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<Record>(line).ok())
        .collect()
}

/// Purpose: A unique, sortable-ish session id: unix-millis hex plus a counter.
///
/// # Contract
/// - **Serves:** `SessionStore::create`; collision-checked against existing files.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §9.
/// - **Up:** `SessionStore::create`.
/// - **Down:** the filesystem existence check.
/// - **Verify:** `cargo test -p loong-kb session`.
fn new_id(dir: &Path) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    loop {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let id = format!("{millis:012x}-{n:04x}");
        if !dir.join(format!("{id}.jsonl")).exists() {
            return id;
        }
    }
}

/// Purpose: Current time as unix seconds.
/// Contract: session records and metas.
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    /// Purpose: A fresh tempdir root per test.
    /// Contract: this module's fixture.
    fn root() -> PathBuf {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("loong-kb-sess-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("tempdir");
        dir
    }

    /// Purpose: A user record with a fixed timestamp.
    /// Contract: this module's fixtures.
    fn user(content: &str, ts: i64) -> Record {
        Record::User {
            content: content.to_string(),
            ts,
        }
    }

    /// Purpose: An assistant record with citations.
    /// Contract: this module's fixtures.
    fn assistant(content: &str, citations: Vec<i64>, ts: i64) -> Record {
        Record::Assistant {
            content: content.to_string(),
            retrieved: citations.clone(),
            citations,
            rewritten: None,
            ts,
        }
    }

    /// Purpose: Create, append, and read back gives the same records.
    #[test]
    fn append_and_history_roundtrip() {
        let root = root();
        let store = SessionStore::new(&root).expect("store");
        let meta = store.create().expect("create");
        store
            .append(&meta.id, &user("hello", 100))
            .expect("append user");
        store
            .append(&meta.id, &assistant("hi there [1]", vec![42], 101))
            .expect("append assistant");
        let history = store.history(&meta.id).expect("history");
        assert_eq!(history.len(), 2);
        assert_eq!(history[0], user("hello", 100));
        match &history[1] {
            Record::Assistant { citations, .. } => assert_eq!(citations, &vec![42]),
            other => panic!("expected assistant: {other:?}"),
        }
    }

    /// Purpose: The list orders by last activity and titles by first user message.
    #[test]
    fn list_orders_by_recency_with_titles() {
        let root = root();
        let store = SessionStore::new(&root).expect("store");
        let a = store.create().expect("a");
        let b = store.create().expect("b");
        store
            .append(&a.id, &user("first session question", 100))
            .expect("append");
        store
            .append(&b.id, &user("second session question", 200))
            .expect("append");
        let list = store.list().expect("list");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, b.id, "most recent first: {list:?}");
        assert_eq!(list[0].title, "second session question");
        assert_eq!(list[1].title, "first session question");
    }

    /// Purpose: Deleting removes the file; listing forgets the session.
    #[test]
    fn delete_removes_the_session() {
        let root = root();
        let store = SessionStore::new(&root).expect("store");
        let meta = store.create().expect("create");
        store.append(&meta.id, &user("x", 1)).expect("append");
        store.delete(&meta.id).expect("delete");
        assert!(store.list().expect("list").is_empty());
        // Deleting again is fine.
        store.delete(&meta.id).expect("delete again");
    }

    /// Purpose: A corrupt line is skipped; the rest of the session still loads.
    #[test]
    fn corrupt_lines_are_skipped() {
        let root = root();
        let store = SessionStore::new(&root).expect("store");
        let meta = store.create().expect("create");
        store
            .append(&meta.id, &user("good one", 100))
            .expect("append");
        let path = root
            .join(".loongagent-kb/sessions")
            .join(format!("{}.jsonl", meta.id));
        fs::write(
            &path,
            "{not json}\n{\"role\":\"user\",\"content\":\"good two\",\"ts\":101}\n",
        )
        .expect("rewrite");
        let history = store.history(&meta.id).expect("history");
        assert_eq!(history.len(), 1, "{history:?}");
        assert_eq!(history[0], user("good two", 101));
    }

    /// Purpose: An empty session titles itself "new session".
    #[test]
    fn empty_session_has_default_title() {
        let root = root();
        let store = SessionStore::new(&root).expect("store");
        store.create().expect("create");
        let list = store.list().expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "new session");
    }
}
