//! Purpose: The models a KB server may answer with, and which one is selected.
//!
//! # Contract
//! - **Serves:** the model bar in the page and every chat turn — chat needs a
//!   model, and a KB started at a repository root has several to choose from.
//! - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8
//!   (model selection) and §10 (where the list comes from).
//! - **Upstream:** `crate::web::AppState`; the CLI fills it in `crate::serve`.
//! - **Downstream:** `loong_providers::Model`, no I/O.
//! - **Verify:** `cargo test -p loong-kb models`.
//!
//! The selection is **server-wide** (spec §8): one KB process, one selected
//! model, every tab sees the same one. That is why the selected index lives in
//! a single `Mutex<ModelSet>` rather than per session or per connection.

use std::sync::{Arc, Mutex};

use loong_providers::Model;

/// Purpose: One selectable model: the name the page shows and the adapter.
///
/// # Contract
/// - **Serves:** `ModelSet`.
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
/// - **Up:** `ModelSet::new`.
/// - **Down:** `loong_providers::Model`.
/// - **Verify:** `cargo test -p loong-kb models`.
pub struct ModelSlot {
    /// The profile's `[[models]] name` — what the page's bar displays.
    pub name: String,
    /// The built adapter. Behind its own lock so a turn holds only *this* model,
    /// never the set: `GET /api/models` must answer while an answer streams.
    pub model: Arc<Mutex<Box<dyn Model>>>,
}

/// Purpose: The whole list plus which entry is selected; empty means search-only.
///
/// # Contract
/// - **Serves:** `crate::web` (list, select, per-turn model) and `crate::serve` (startup choice).
/// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 and §10.
/// - **Up:** `crate::serve`, tests.
/// - **Down:** `ModelSlot`, `loong_providers::Model`.
/// - **Verify:** `cargo test -p loong-kb models`.
pub struct ModelSet {
    /// In profile order, so the bar's order is the user's config order.
    slots: Vec<ModelSlot>,
    /// Index into `slots`; meaningless (0) when `slots` is empty.
    selected: usize,
}

impl ModelSet {
    /// Purpose: A set with `selected` by name, else the first entry.
    ///
    /// # Contract
    /// - **Serves:** `crate::serve`, which passes `--model` (or `[router] default`).
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10
    ///   (named model wins, then the first entry).
    /// - **Up:** `crate::serve`.
    /// - **Down:** `select`.
    /// - **Verify:** `cargo test -p loong-kb models`.
    pub fn new(slots: Vec<ModelSlot>, selected: Option<&str>) -> Self {
        let mut set = Self { slots, selected: 0 };
        // An unknown name is not an error here: the profile decides what exists,
        // and startup falls back to the first entry rather than refusing to serve.
        if let Some(name) = selected {
            let _ = set.select(name);
        }
        set
    }

    /// Purpose: True when the profile defined no model — the §10 search-only mode.
    ///
    /// # Contract
    /// - **Serves:** `crate::web`'s status and banner logic.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §10.
    /// - **Up:** `crate::web::status`, `list_models`, `crate::serve`.
    /// - **Down:** membership of `slots`; no calls.
    /// - **Verify:** `cargo test -p loong-kb models`.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Purpose: The names in profile order, for `GET /api/models`.
    ///
    /// # Contract
    /// - **Serves:** `crate::web::list_models` and the startup log line.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `crate::web::list_models`, `crate::serve`.
    /// - **Down:** clones `ModelSlot::name`; no calls.
    /// - **Verify:** `cargo test -p loong-kb models`.
    pub fn names(&self) -> Vec<String> {
        self.slots.iter().map(|s| s.name.clone()).collect()
    }

    /// Purpose: The selected model's name, or `None` when nothing is configured.
    ///
    /// # Contract
    /// - **Serves:** `GET /api/status`, `GET /api/models` and the answer frame.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8.
    /// - **Up:** `crate::web::status`, `list_models`, `select_model`, `crate::serve`.
    /// - **Down:** `slots`; no calls.
    /// - **Verify:** `cargo test -p loong-kb models`.
    pub fn selected_name(&self) -> Option<&str> {
        self.slots.get(self.selected).map(|s| s.name.as_str())
    }

    /// Purpose: Select `name`; an unknown name changes nothing and returns its own error.
    ///
    /// # Contract
    /// - **Serves:** `POST /api/models/select` and `new`.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8
    ///   (unknown name is an error and changes nothing).
    /// - **Up:** `crate::web::select_model`.
    /// - **Down:** no calls; index bookkeeping.
    /// - **Verify:** `cargo test -p loong-kb models`.
    pub fn select(&mut self, name: &str) -> Result<(), String> {
        match self.slots.iter().position(|s| s.name == name) {
            Some(i) => {
                self.selected = i;
                Ok(())
            }
            None => Err(format!("no model named {name:?}")),
        }
    }

    /// Purpose: The selected adapter for one turn, cloned out; `None` = search-only.
    ///
    /// # Contract
    /// - **Serves:** `crate::web::chat_loop`, which locks the returned handle alone.
    /// - **Design:** `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8
    ///   and §10 — the set lock is released before the model runs, so the model
    ///   bar keeps answering while an answer streams.
    /// - **Up:** `crate::web::chat_loop`.
    /// - **Down:** the caller's `Model::complete`.
    /// - **Verify:** `cargo test -p loong-kb models`.
    pub fn selected_model(&self) -> Option<Arc<Mutex<Box<dyn Model>>>> {
        self.slots.get(self.selected).map(|s| s.model.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use loong_providers::ScriptedModel;

    /// Purpose: A set of `n` named scripted models, selection on the first.
    /// Contract: these tests only; no I/O.
    fn set(names: &[&str], selected: Option<&str>) -> ModelSet {
        let slots = names
            .iter()
            .map(|n| ModelSlot {
                name: (*n).to_string(),
                model: Arc::new(Mutex::new(
                    Box::new(ScriptedModel::saying("ok")) as Box<dyn Model>
                )),
            })
            .collect();
        ModelSet::new(slots, selected)
    }

    /// Purpose: `--model NAME` picks that entry; without it the first entry wins.
    #[test]
    fn named_selection_wins_then_first() {
        let s = set(&["k3", "deepseek-flash"], Some("deepseek-flash"));
        assert_eq!(s.selected_name(), Some("deepseek-flash"));
        let s = set(&["k3", "deepseek-flash"], None);
        assert_eq!(s.selected_name(), Some("k3"));
    }

    /// Purpose: An unknown name changes nothing (spec §8).
    #[test]
    fn unknown_name_leaves_selection_alone() {
        let mut s = set(&["k3", "deepseek-flash"], Some("k3"));
        assert!(s.select("nope").is_err());
        assert_eq!(s.selected_name(), Some("k3"));
    }

    /// Purpose: An unknown startup name falls back to the first entry, not an error.
    #[test]
    fn unknown_startup_name_falls_back() {
        let s = set(&["k3"], Some("stale-name-from-an-old-flag"));
        assert_eq!(s.selected_name(), Some("k3"));
    }

    /// Purpose: No configured model means search-only and no adapter (spec §10).
    #[test]
    fn empty_set_is_search_only() {
        let s = set(&[], None);
        assert!(s.is_empty());
        assert_eq!(s.selected_name(), None);
        assert!(s.selected_model().is_none());
        assert!(s.names().is_empty());
    }

    /// Purpose: The names list keeps profile order for the bar.
    #[test]
    fn names_keep_profile_order() {
        let s = set(&["k3", "LongCat-2.5", "qwen3.7-flash"], None);
        assert_eq!(s.names(), vec!["k3", "LongCat-2.5", "qwen3.7-flash"]);
    }

    /// Purpose: A turn gets the adapter of the *selected* slot, not always the first.
    ///
    /// This is the routing fact behind "the model bar actually changes the answer":
    /// `selected_model` hands back the slot the bar points at.
    #[test]
    fn selected_model_follows_the_selection() {
        let mut s = set(&["k3", "deepseek-flash"], None);
        let first = Arc::as_ptr(&s.selected_model().expect("selected"));
        let second = Arc::as_ptr(&s.slots[1].model);
        assert_ne!(first, second, "distinct adapters");
        assert_eq!(first, Arc::as_ptr(&s.selected_model().expect("selected")));

        s.select("deepseek-flash").expect("select");
        assert_eq!(
            Arc::as_ptr(&s.selected_model().expect("selected")),
            second,
            "the second slot is what a turn would now use"
        );
    }
}
