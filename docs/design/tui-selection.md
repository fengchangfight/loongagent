# Mouse selection in the TUI

- **Up:** [surfaces.md](surfaces.md)
- **Authority:** [ADR-0009](../decisions/0009-surfaces.md)
- **Code:** `crates/tui-app/src/lib.rs`, `crates/tui-app/src/surface.rs`
- **Verify:** `cargo test -p loong-tui-app` · `./scripts/check.sh`

The full-screen surface captures the mouse so the wheel can scroll the conversation.
Capturing it is also what stops the terminal from doing its own drag-select, so the screen
does the selection itself: a left-drag over the conversation highlights cells, and releasing
the button copies the selected text. `/mouse` still hands the mouse back for a terminal-native
selection, at the cost of the wheel; Shift-drag is the terminal's own escape hatch and never
reaches the screen.

## 1. What a drag selects

- A left press on a conversation row starts the selection; dragging extends it; release
  copies. A press and release on one cell is a click: it clears the old selection and copies
  nothing. A right-click with a selection copies it again and puts the highlight away; with
  no selection it does nothing.
- The selection is over **display cells**, not bytes or characters. A CJK glyph is two
  columns, and a drag that lands in either half includes the whole glyph.
- Dragging above or below the page clamps to the first or last row; dragging past the right
  edge clamps to the page's width. The status bar, prompt, approval panel and menus are not
  selectable — only the conversation page is.
- The page's last column is the exception: while the scroll bar is drawn there it is a
  control, not text. A left press on it takes the thumb and drags the page, and starts no
  selection; the rest of the row is still selectable, so the one column costs no wrap width.
- The wheel still scrolls during a drag and does not clear the selection. The pointer's
  next drag event, or its release, selects against the page now on screen; the original
  anchor stays on its transcript row. This lets a selection continue across screens even
  when the pointer does not move between the last wheel notch and the release. Scrolling
  does not enter prompt history or change the prompt's separate selection.
- Output that arrives after a selection is complete does not change the selected text: the
  selection is anchored to transcript rows, not to screen cells.

## 2. Where a cell maps

The page is a window over `lines`, or over an open fold, or over the live answer. Each draw
records, for every conversation row on screen, its index in that body and its plain text. A
mouse event looks up the row under the pointer and snaps to the glyph in that cell; the logo
and banner rows above the body are not selectable.

The page **wraps**: a line wider than the page is drawn on as many rows as it needs, breaking
between words when it can and inside one when it must, and never inside a CJK glyph. So a
conversation row on screen is a fragment of a transcript line, and the row count the scroll
moves through is that of the fragments, not of the lines. The scrollbar and the `[first/total]`
on the status bar count the same fragments.

## 3. Copy

On release the selected text — rows joined with `\n`, with no padding — takes the same road
as `/copy`, and every road at once: the window system's clipboard when there is a display,
OSC 52 for a terminal that honours it, and a session-named file that always works. The page
selection reads the full body at the page's width, so rows that have scrolled out of view
are copied too; the prompt keeps using its own input rows. The first clipboard road is what
makes copy work on GNOME Terminal, which silently discards OSC 52; the second is what reaches
a remote session; the file is the honest fallback. The highlight stays after the
release as the feedback that something was copied; a right-click copies the same text again
and drops it, the "done" a terminal gives. Nothing is added to the transcript, because a row
saying "copied" is one more line to scroll past. An empty selection copies nothing.

A newline means the record has one. The rows the page wrapped join without one, so copying a
wrapped paragraph gives back the paragraph as it was written rather than the shape of the
window: a paste elsewhere does not inherit the terminal's width. The same holds for the
prompt, which wraps its own text.

## 4. What it does not do

No double-click word or line selection, no keyboard-extended selection, and no automatic
wheel while the pointer is held outside the window. The terminal's own selection remains
available through `/mouse` or Shift-drag.
