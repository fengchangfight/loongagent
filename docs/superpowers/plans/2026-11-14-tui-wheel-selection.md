# TUI wheel selection implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Keep a TUI drag selection alive while the wheel moves the transcript, and copy the full range across screens.

**Architecture:** Preserve the existing `Selection` absolute body-row coordinates. The visible `PageMap` remains the source for pointer mapping and highlighting; text extraction reconstructs the full body with the same `App::body_rows` at the page's width. The prompt stays independent, and Shift-native selection and `/mouse off` remain unchanged.

**Tech Stack:** Rust, ratatui/crossterm, the existing `loong-tui-app` unit tests and clipboard `Action`.

**Spec:** `docs/design/tui-selection.md` §§1–3.

## Global Constraints

- Change only `crates/tui-app/src/lib.rs`, `crates/tui-app/src/tests.rs`, `docs/design/tui-selection.md`, and generated test counts if required.
- Keep every item contract and document header valid; do not touch `docs/human-written/`.
- Follow test-driven development: reproduce the failure before changing production code.

## Review Focus

- Wheel during an active drag must scroll without clearing the selection; test in Task 1.
- Rows scrolled out of view must still be copied; cross-screen exact-text test in Task 1.
- Input selection must not turn into transcript selection while scrolling; extend Task 1's assertions.
- Wheel scrolling must not start prompt history navigation; retain the existing wheel test.
- Soft wraps, CJK columns, and bar hits must keep their existing tests passing.

### Task 1: Cross-screen mouse selection

**Files:**
- Modify: `crates/tui-app/src/lib.rs` (`handle_mouse`, `selection_text`, selection comments)
- Modify: `crates/tui-app/src/tests.rs` (wheel and drag tests)
- Modify: `docs/design/tui-selection.md` §§1–3

**Interfaces:**
- Consumes: existing `Selection { anchor, head, dragging, area }`, `PageMap`, `App::body_rows(width)`, and `Action::Copy(String)`.
- Produces: `selection_text` reads all transcript rows at the last page width, not only `PageMap::body`; no public interface changes.

- [ ] **Step 1: Write failing tests** for `a_drag_can_scroll_and_copy_text_outside_the_viewport` and update `the_wheel_scrolls_the_conversation` to require selection retention and no history navigation.
- [ ] **Step 2: Verify red** with `cargo test -p loong-tui-app a_drag_can_scroll_and_copy_text_outside_the_viewport -- --exact` and the wheel test.
- [ ] **Step 3: Implement minimally:** remove the drag guard and selection clearing on wheel; extract transcript text from full-width-consistent body rows while keeping input handling unchanged. Update the design contract.
- [ ] **Step 4: Verify green** with `cargo test -p loong-tui-app` and `cargo clippy -p loong-tui-app --all-targets -- -D warnings`.
- [ ] **Step 5: Run repository checks** with `./scripts/check.sh`; report the tests and any unrelated pre-existing failures separately.
