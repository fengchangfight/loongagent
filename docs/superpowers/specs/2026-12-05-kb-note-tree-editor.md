# KB note tree and in-page editor — design

Date: 2026-12-05. Status: Draft (pending approval). Authority: this spec owns the
file tree, the note editor and ZIP export; it amends
`2026-11-28-knowledge-base-design.md` §2 (the read-only promise), §3 (user flow),
§8 (web surface) and §13 (non-goals).

Code: `crates/kb/src/notes.rs`, `crates/kb/src/web.rs`, `crates/kb/assets/kb.html`,
`crates/kb/assets/vendor/`, `crates/kb/tests/notes.rs`, `crates/kb/Cargo.toml`.
Verify: `cargo test -p loong-kb notes`; `cargo test -p loong-kb --test web_smoke`.

## Problem

The KB can answer questions about the notes but cannot show or change them.
Browsing means `ls`/`find` in a terminal; editing means leaving the page for
`~/test/tmp/main.py`, a separate Python program that already serves a file tree
and a markdown editor over the same directory. Two programs over one directory
means two ports, two logins, and two answers to "where is that note".

The user writes notes in bursts: open the directory, find or create a note,
type, and often return to the chat with the same note in view. That loop is
what this spec is for, and what `main.py` already does well: an ordered tree
with per-node operations, a WYSIWYG editor that saves itself, search, and a
download of the whole set.

## Solution

`main.py` retires. Its tree, editor, search and ZIP export move into the KB
page, which becomes three columns — **tree | session list | chat** — plus an
editing panel that opens over the chat and can be docked to a one-line bar or
closed.

Two promises change, deliberately and only as far as needed:

- **The KB may now write markdown.** `2026-11-28-knowledge-base-design.md` §2
  and §13 said the KB never touches the user's files. Amended: the *index* is
  still derived and still never writes them; the *page* writes what the user
  typed or explicitly asked for, through `notes.rs` only. `.loongagent-kb/`
  stays off limits to every notes route.
- **The page gains one third-party bundle, checked in.** It stays a single
  self-contained binary with no build step and no CDN at runtime: the editor is
  vendored, not fetched.

## The editor: why vendoring is the single-binary answer

`main.py` looks like a single file but is not self-contained: it loads the
editor from `https://uicdn.toast.com/editor/latest/…`, so it needs the internet
to be usable and a moving `latest` may change behaviour under it. Checking the
bundle into the repository is strictly better on both counts and costs nothing
architecturally.

So `crates/kb/assets/vendor/` carries the prebuilt files, at a **pinned**
version — `@toast-ui/editor` **3.2.3**, MIT:

| File | Bytes |
|---|---|
| `toastui-editor-all.min.js` | 534 490 |
| `toastui-editor.min.css` | 165 438 |

≈ 684 KiB embedded via `include_str!`, served by the KB's own origin under
`/vendor/{file}` with `Content-Type` by extension and
`Cache-Control: public, max-age=31536000, immutable` (the name is pinned, so it
can never be stale). The release binary grows from 18.7 MB to about 19.4 MB.
The syntax-highlight plugin is deliberately absent: it needs Prism, a second
bundle, for colour in fenced code — not worth doubling the vendored bytes.
`vendor/ATTRIBUTION.txt` records the version, the licence, the upstream URL and
a SHA-256 per file, so what is in the tree can be re-verified without a network
call.

Toast UI is the right bundle rather than a generic rich-text widget because the
notes are **markdown on disk**: it reads markdown in, renders WYSIWYG, and
`getMarkdown()` hands markdown back. Quill, CKEditor and TipTap are HTML-native
and would need a lossy markdown ↔ HTML round trip on every save.

Three modes, the same three `main.py` offered: **源码 / 富文本 / 预览** (Toast UI's
`markdown` and `wysiwyg` edit types, plus a preview-only pane). `Ctrl+S` saves;
the panel title shows `● 未保存` → `✓ 已保存 14:32`.

**One palette, white.** Toast UI's colours (`#222`/`#333` text, `#fff`/`#f7f9fc`
surfaces) assume a white page. The KB page is dark, so painting the dark theme
under the editor made the three modes disagree: 富文本 was a white box in a dark
frame, and 预览 renders straight into the panel with no surface of its own, so it
showed dark text on the dark page. The rule is therefore: **the note panel is
light in full** — chrome, header, state line, conflict banner, dock bar and all
three editing surfaces — and the mode is written into
`#note-panel[data-mode]`, which is what gives the viewer its padding.
Nothing outside the panel changes colour; the chat stays dark.

**Round-trip guard.** A WYSIWYG editor normalises what it is given, so a note
that uses raw HTML, footnotes or exotic syntax can come back from
`getMarkdown()` subtly different even though the user typed nothing. Two rules
bound the damage:

- **No-op writes are not writes.** The panel keeps the markdown it loaded. On
  save, if the current markdown equals it, nothing is sent — opening a note in
  WYSIWYG and closing it cannot rewrite the file.
- **源码 is always one click away**, and the panel remembers the last mode per
  browser. A user who sees the editor "fix" their file switches mode and owns
  the text directly.

Paste or drop an image: uploaded to `<note's directory>/.attachment/`, and
`![](/…/.attachment/file.png)` inserted at the cursor — `main.py`'s behaviour.
An unnamed clipboard paste gets `uuid.uuid4().hex[:8]` plus the MIME type's
extension; a named dropped file keeps its sanitised name, with `-1`/`-2` on a
collision. Toast UI's `addImageBlobHook` omits `filename` for a clipboard blob
(including its generic `blob`/`image` names) instead of inventing `image.png`.
The preview serves that root-relative path directly, including nested notes.
Because main.py also wrote `/.attachment/name.png` while storing the bytes under
a nested note, that exact legacy URL falls back to a unique attachment with the
same filename anywhere under the root; duplicate matches and missing files stay
404. This is a catch-all route with an explicit `.attachment` allow-list: the
router does not match a dotted static segment, and other root files must not
become public. `GET /files/{*rel}` remains as a read-only compatibility route
for notes already written by this editor. Both are traversal-guarded and exclude
`.loongagent-kb/`.

## The tree

Left of the session list, collapsible with one button (a narrow window must be
able to give the width back to the chat). Content: directories and `*.md`
files, exactly what `main.py` showed — hidden entries and `.loongagent-kb/`,
`.git/`, `node_modules/`, `target/` skipped, same exclusions as the index walk
(`2026-11-28-knowledge-base-design.md` §5).

**Order is data, not a sort.** Each directory has an array of names in
`.loongagent-kb/order.json`:

```json
{ "": ["AI", "Programming-Language", "rust.md"],
  "AI": ["agent.md", "llm.md"] }
```

Names in the array appear in that order; names not in it follow, directories
first, then case-insensitive by name — `main.py`'s rule, so an untouched
directory looks the same in both programs. A name in the array with no file on
disk is pruned on read, so deleting a file does not need a second write.
Writing the array is the only thing the reorder operations touch: the parent's
list, never the tree. The list is materialised before it is edited, so "appended
last" means last on screen rather than last in a list that had no earlier
entries.

`main.py` stored the same shape in `.mdeditor_order.json` at the KB root. If
that file exists and `order.json` does not, it is imported once — the user's
hand-made order survives the migration.

Per-node operations, matching `main.py`:

| Control | Effect |
|---|---|
| ▲ / ▼ | swap with the sibling above/below, in the parent's order array |
| ↩ | move to the grandparent directory, appended last there |
| ✏ | rename in place (same directory); `.md` kept if the user drops it |
| × | delete after a confirmation — see "Delete asks once" |
| +📄 / +📁 (directories only) | new note / new directory inside it |
| drag a name onto a directory | move into that directory |

Toolbar: **+📄 / +📁 for the root**, expand all, collapse all, a filter box that
matches names client-side, a search box, and a download button. The root has no
row of its own, so its create buttons live in the toolbar; every other directory
carries its own. A directory row's download button means "just this subtree".

## Search

`main.py` searched by reading files on demand. The KB already holds an FTS5
index over every note (`2026-11-28` §5), so the tree's search is a query
against it — instant at the §12 ceiling where a file walk would not be.

One box, two behaviours, chosen by what it can answer:

- **While typing** — the box filters the tree by path (client-side, no request),
  which is how a known note is found.
- **On Enter** — `GET /api/search?q=` answers ranked hits
  `{path, heading_path, line, snippet}` from the same retriever the chat uses,
  rendered as a result list under the box. A click opens that note in the note
  panel, scrolled to `line`.

Ranked, not substring-only, and CJK works because the index already handles it
(`text_trigram`). A note saved a moment ago is searchable within the watcher's
500 ms; the result list says "index catching up" if the query raced a save.

## Opening a note

A click opens the **note panel**: a fixed panel over the chat area, not a
navigation. Nothing reloads, so a running answer keeps streaming into the chat
behind it and the session list keeps its scroll.

Three states, all reachable without losing text:

- **open** — the editor, covering the chat but not the tree or session list.
- **docked** — a one-line bar at the bottom: file name, save state, click to
  reopen. This is the "缩回" the user asked for; the chat is fully visible again.
- **closed** — gone. Closing flushes an unsaved edit first, then closes; it
  never discards silently.

`Esc` docks, `×` closes, and the panel remembers which note was open for the
next click (per browser, `localStorage`, path only).

## Saving

Autosave 1.5 s after typing stops, per file; `Ctrl+S` saves immediately.

A save is atomic: write a temp file in the same directory, then rename. A crash
or a full disk leaves the previous version intact, never half a note.

The index needs no code on this path: the watcher already sees the write and
re-indexes within 500 ms (`2026-11-28` §5, `2026-05-24` amendment), so the next
question — and the tree's search — see the new text. One less thing to get wrong.

**Conflicts.** The editor sends the `mtime` it loaded **as a decimal string**.
The filesystem token is nanoseconds since the Unix epoch, which is larger than
JavaScript's `Number.MAX_SAFE_INTEGER`; sending it as a JSON number silently
rounds it in the browser and makes the next save look like a conflict. Read,
save and `409` responses therefore all carry `"mtime":"…"`, and `PUT` accepts
that exact string (the legacy numeric form is accepted too). If the file on
disk has a different one — another tab, or an external editor — the server
answers `409` with the current content instead of overwriting, and the panel
offers **重新载入** (discard mine, show theirs) or **覆盖** (my text wins, resend
with `force`). This is the one failure the user named as "不敢用": last writer
silently winning.

## Delete asks once, and is permanent

`×` opens a confirmation naming what will go: for a file its name, for a
directory how many notes are inside (`删除 AI/ 及其中 12 个文件？`) — and the
button says 永久删除. Confirmed, the file or directory is removed from disk and
the watcher drops it from the index.

There is no trash: the user asked for a confirmation and nothing else. The
confirm text says "永久" rather than implying an undo that does not exist.

Empty name, a name that collides, `.`, `..` and paths that leave the directory
are all refused with a message in the panel.

## ZIP export

`GET /api/notes/zip` streams the whole KB as a ZIP; `?dir=` narrows it to one
subtree (the tree's per-directory button). The archive is built on the fly and
streamed, never buffered whole in memory — a few hundred MB of notes at the §12
ceiling must not become a few hundred MB of RAM.

Contents: every note and attachment under the requested directory, at the same
relative paths as on disk, so unzipping reproduces the tree. Excluded:
`.loongagent-kb/` (index, sessions, the order file — internal state, not the
user's notes), plus `.git/`, `node_modules/`, `target/` and hidden entries, the
same exclusions the index walk applies. Empty directories are not archived, since
a tree with no files carries nothing.

The dependency is the `zip` crate (deflate), which the workspace does not yet
carry. Filename: `<root's directory name>.zip`, or the subdirectory's name.

## Path safety

Every path argument is relative to the KB root and checked before use:

- absolute paths, `..` components, empty paths and symlinks resolving outside
  the root are refused — the login (§8.1) protects the network, not the
  filesystem from a typo;
- only `*.md` is writable or creatable; `.loongagent-kb/` is never a target of
  any route, read or write;
- request bodies cap at 2 MiB; a non-UTF-8 file is an error on read, never a
  lossy write.

## Routes

All behind the existing auth and `Origin` check (`2026-11-28` §8.1), same as
every other route.

| Route | Body | Answer |
|---|---|---|
| `GET /api/notes` | — | the ordered tree `{name,path,kind,children[]}` |
| `GET /api/note?path=` | — | `{path,content,mtime,mode}`; `mtime` is a decimal string |
| `PUT /api/note` | `{path,content,mtime,force?}`; string `mtime` | `{mtime}`; `409 {content,mtime}` on conflict |
| `POST /api/note/new` | `{dir,name}` | `{path}` — creates `name.md`, refuses an existing name |
| `POST /api/note/dir` | `{dir,name}` | `{path}` |
| `POST /api/note/rename` | `{path,to}` — the new name | `{path}` |
| `POST /api/note/order` | `{dir,name,action}` | `{order}` — `action` ∈ `up`,`down`,`dedent` |
| `POST /api/note/move` | `{path,to}` — the target directory | `{path}` |
| `POST /api/note/delete` | `{path}` | `{deleted}` — the confirmation happens in the page |
| `POST /api/note/image?dir=&filename=&content_type=` | raw bytes; omit `filename` for a paste | `{url}` |
| `GET /api/search?q=` | — | `{hits:[{path,heading_path,line,snippet}]}` |
| `GET /api/notes/zip?dir=` | — | streamed `application/zip` |
| `GET /files/{*rel}` | — | file bytes, read-only |
| `GET /vendor/{file}` | — | the vendored editor assets, immutable cache |

Errors are `{error}`, like the rest of the API; a refused path and a missing
file are both `400`/`404` with a sentence a person can act on, never a panic.

## Tests

`crates/kb/tests/notes.rs`, against a temp root:

- tree: order file decides order, unlisted names follow directory-first, a
  stale name is pruned, `.loongagent-kb/` and hidden entries never appear, the
  legacy `.mdeditor_order.json` is imported once and not re-imported after the
  user reorders;
- `up`/`down` swap only within the parent; `dedent` appends at the end of the
  grandparent's array; the file on disk does not move for `up`/`down`;
- `GET /api/note` round-trips content and mtime; a non-UTF-8 file is a clean
  error;
- `PUT` with a stale mtime is `409` and the file on disk keeps the other
  writer's text; with `force` it overwrites; a `PUT` carrying unchanged content
  answers without touching the file (the no-op guard, checked by mtime);
- create at the root (`dir` empty) and inside a directory; a collision refused;
- rename: one level, no path separators, `.md` appended once; a collision is
  refused; a rename keeps the note's place in the order array;
- `move` and `dedent` refusals: missing target, target is a file, target inside
  the file itself;
- delete: a file and a non-empty directory are both gone from the tree and from
  disk; the whole `.loongagent-kb/` and any path leaving the root are refused;
- image: an unnamed paste gets an eight-hex filename and a root-relative
  `.attachment/` URL which serves the bytes; a named upload keeps its name and
  a collision gets a suffix; the compatibility `/files/` URL also works;
  a root-looking legacy link finds exactly one nested image and refuses a
  duplicate, while a non-attachment path stays 404;
- search: a query finds a note by body text and by Chinese text, `line` points
  at the matched chunk, a hit in `.loongagent-kb/` is impossible, an empty query
  is refused;
- zip: the archive opens, contains the expected relative paths and excludes
  `.loongagent-kb/`; `?dir=` narrows to the subtree; a subdirectory download is
  named after it;
- safety: `..`, absolute, empty, symlink-out, non-`.md` write, and any path
  into `.loongagent-kb/` are refused, in both the query and the body forms;
- `web_smoke`: the page renders with the new column, the tree and panel markup
  and the vendored script tag exist in the served HTML, and `/vendor/…` serves
  the pinned bundle with an immutable cache header. The served inline script is
  parsed with Node.js (`KB_TEST_NODE` overrides the executable), so Rust syntax
  or another JavaScript syntax error fails before the browser has to report it.

Manual smoke: `loongagent kb` on the real notes directory, reorder a few
entries, reload the page and see the order kept, edit a note in WYSIWYG, watch
it save, ask a question that only the new paragraph answers and see it cited,
search a Chinese phrase and jump to it, download the ZIP and open it.

## Scope

In scope: the tree with `main.py`'s ordering and operations, the vendored
WYSIWYG editor with source/split/preview and autosave, conflict detection, delete
with confirmation, image upload, file serving, search over the existing index,
ZIP export, the route set above.

Out of scope:

- **A trash or undo for delete** — the user asked for a confirmation only.
- **Upload of arbitrary files** — images only, into `.attachment/`.
- **Multi-tab editing of one note** — handled by refusing the stale write, not
  by merging.
- **Any index or retrieval change** — the watcher already covers writes, and
  search reuses the existing retriever.

## Design doc amendments

- `2026-11-28-knowledge-base-design.md` §2: the read-only promise becomes
  "the index never writes the user's markdown; the page writes it on request".
  §3: the flow gains the write loop (tree → open → edit → autosave) and search.
  §8: the page is three columns plus the note panel, with the detail in this
  spec, and it embeds one vendored editor bundle instead of importing nothing.  §13: the non-goal "no note editing in the UI" is removed.
