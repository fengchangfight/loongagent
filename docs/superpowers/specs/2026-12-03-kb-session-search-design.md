# KB session search (sidebar filter) — design

Date: 2026-12-03. Status: Draft (pending approval). Authority: this spec owns the
sidebar's keyword filter over session contents; it amends
`2026-11-28-knowledge-base-design.md` §8 (Session list) and reads what §9 stores.

Code: `crates/kb/src/session.rs`, `crates/kb/src/web.rs`, `crates/kb/assets/kb.html`.
Verify: `cargo test -p loong-kb session`; `cargo test -p loong-kb --test web_smoke`.

## Problem

The session list is titled by the first user message (spec §9). After a few dozen
sessions that title is the only handle the page offers, so a conversation about a
topic its first line did not mention cannot be found again: the words are in the
transcript, but nothing on the list shows them.

## Decisions (confirmed with the user)

- **Filter by transcript, not only by title.** Matching reads every `content` in
  the session — user questions and assistant answers. Title-only filtering was
  the cheap option and was rejected: the title is a 40-char truncation of the
  first message, so it hides the very thing a keyword search is for.
- **Say why a session matched.** A hit renders a one-line snippet of the matching
  text under the title. A filtered list that shows only titles makes the user
  guess why a row is there, and a wrong guess reads as a bug.
- **The filter runs on the server.** The page holds titles only; shipping whole
  transcripts to the browser would grow with every answer. The filter is a query
  parameter on the endpoint the page already calls, not a new route.
- **Matching is case-insensitive, and all terms must appear.** The query is
  split on whitespace; every term has to occur somewhere in the session, and
  different terms may come from different messages. Chinese has no case, so
  folding is a no-op there and the test is a plain substring one.
- **An empty query is today's list, byte for byte.** `snippet` is omitted when
  absent, so a client that never filters sees exactly what it sees now.
- **Ordering is untouched:** last activity first, so filtering never reshuffles.
- **No index and no cache.** One linear pass over the session files per query,
  debounced 150 ms in the page. These are small JSONL files and one person's
  history is hundreds of them at most (spec §12's scale); an FTS table for
  sessions would duplicate the index to answer a question the filesystem answers
  in milliseconds. This is a deliberate limit, not an oversight: at thousands of
  sessions, this scan is the thing to replace.

## Contract changes

### `session.rs`

- `SessionMeta` gains `snippet: Option<String>` — about 80 characters of the
  matching line, prefixed `Q:` when it came from a question and `A:` when it
  came from an answer. It is `#[serde(skip_serializing_if = "Option::is_none")]`,
  so `list()` serialises as before.
- `pub fn search(&self, query: &str) -> Result<Vec<SessionMeta>, KbError>` — a
  blank query falls back to `list()`; otherwise only matching sessions are
  returned, each with a snippet.
- `list` and `search` share one reader, `fn collect(&self)` returning each
  session's meta beside its parsed records, so every file is read once and the
  two lists can never disagree about titles or ordering.

### `web.rs`

- `GET /api/sessions?q=…`: `list_sessions` reads an optional `q`. Absent or
  blank → `list()`; otherwise → `search()`. A filter narrows the same resource,
  so it is a parameter rather than a second endpoint.

### `kb.html`

- `#sidebar` gains a fixed head: `<input id="sess-q" type="search">` labelled
  "filter by content…", and the rows move into a `#sess-list` child, so redrawing
  the list no longer wipes the box the user is typing in.
- `loadSessions()` appends `?q=` when the box has text, and renders `s.snippet`
  as a `.snip` line under the title.
- Typing debounces 150 ms. The filter lives in the page (`sessQ`), not in the
  redrawn DOM, so it survives `openSession`, `delete` and `new session`.
- Escape inside the box clears the filter (and stops there, so it does not also
  close a panel). Starting a new session clears it too: a session with no
  records matches nothing, so the session just created would otherwise vanish
  from the list the user is looking at.
- When a filter matches nothing the column says so, rather than showing an empty
  column that reads as a broken list.

## Failure modes

- A corrupt line is already skipped when records are read (spec §9), so search
  inherits that: one bad line cannot hide a whole session.
- A term longer than any message simply matches nothing; no truncation, no error.
- A blank or whitespace-only query is the unfiltered list — the box can be
  cleared without a special case.

## Non-goals

- No highlighting inside the snippet, no match count, no ranking by relevance.
- No search over retrieved chunk text or citation paths; only what the transcript
  says.
- No CLI or HTTP-only access beyond the parameter above.

## Verification

- `cargo test -p loong-kb session` — a hit on answer text only, AND across terms,
  case folding, recency order kept, snippet content, blank query = full list.
- `cargo test -p loong-kb --test web_smoke` — `?q=` narrows the list and carries
  the snippet, no `q` leaves the payload unchanged, and the page ships the box.
