//! Purpose: The contract behind the "add a model" panel, in one place because two
//! surfaces draw that panel and there must be one way to edit models, not two.
//!
//! # Contract
//! - **Serves:** `loongagent web`'s `model.*` requests and `loongagent kb`'s `/api/model/*`
//!   endpoints — the same panel, the same answers, one implementation.
//! - **Design:** `docs/design/web-surface.md` §6 (the semantics);
//!   `docs/superpowers/specs/2026-11-28-knowledge-base-design.md` §8 and §10 (why the KB
//!   page reuses it).
//! - **Upstream:** the CLI's `LocalModelSetup` (`crates/cli/src/web.rs`) is the one
//!   implementation; each surface holds it behind an `Arc`.
//! - **Downstream:** nothing of ours — the trait is JSON in, JSON out, so a surface never
//!   learns how a model is probed or where the file is written.
//! - **Verify:** `cargo test -p loong-config` · `cargo test -p loong-web` ·
//!   `cargo test -p loong-kb --test web_smoke`.

use serde_json::Value;

/// Purpose: What the "add a model" panel needs: what is configured now, what a provider asks
/// for, what it offers, and the one act of adopting a selection.
///
/// The panel is the `local add` wizard without a terminal (web-surface.md §6). The
/// probing, the key file and the `[[models]]` blocks stay where they already live, in
/// the CLI, so this trait is the whole of what a surface knows about models: four
/// answers, carried as JSON, and no opinion about where they come from.
///
/// It lives here, below both surfaces, because `loongagent web` and `loongagent kb` are
/// one binary with two pages: the pages may differ, the editing may not
/// (knowledge-base-design.md §8).
///
/// # Contract
/// - **Serves:** a page can go from "no models at all" to a working one without leaving it,
///   and can turn one off again later (web-surface.md §6, config-routing.md §6).
/// - **Design:** `docs/design/web-surface.md` §6.
/// - **Up:** `serve_web_with_models` and `loong_kb::Surface` hold one behind an `Arc`.
/// - **Down:** `app::dispatch_surface`'s `model.*` arms, `crate::web::model_*` handlers.
/// - **Verify:** `cargo test -p loong-config` · `cargo test -p loong-kb --test web_smoke`.
pub trait ModelSetup: Send + Sync {
    /// Purpose: The models the profile declares now, for the page's empty-state warning and
    /// for the panel's list of what can be turned off.
    ///
    /// Serves: `model.configured`, which the page asks at boot before any session exists and
    /// again after every write.
    /// Design: `docs/design/web-surface.md` §6.
    /// Up: `dispatch_surface`.
    /// Down: whatever the implementation reads, usually the resolved profile.
    /// Verify: `cargo test -p loong-web` (`model_`).
    fn configured(&self) -> Value {
        serde_json::json!({"models": []})
    }

    /// Purpose: The providers the panel may offer, and whether each one needs a key.
    ///
    /// Serves: `model.providers`, which fills the panel's provider list.
    /// Design: `docs/design/web-surface.md` §6.
    /// Up: `dispatch_surface`.
    /// Down: the implementation's provider catalogue.
    /// Verify: `cargo test -p loong-web` (`model_`).
    fn providers(&self) -> Value {
        serde_json::json!({"providers": []})
    }

    /// Purpose: Write a new model order where it belongs, and say whether it went anywhere.
    ///
    /// Serves: `model.reorder`, the ctrl+left / ctrl+right keys (web-surface.md §4).
    /// Design: `docs/design/web-surface.md` §4 and `docs/design/config-routing.md` §3.
    /// Up: `dispatch_surface`.
    /// Down: the implementation's config writer.
    /// Verify: `cargo test -p loong-web` (`reorder_`).
    /// `Ok(true)` means the order is now on disk and the next child will read it;
    /// `Ok(false)` means this surface has no file to rewrite, so the arrangement lives on the
    /// bar for this session only — the same split the TUI makes between a local profile and a
    /// managed one.
    fn save_order(&self, _names: &[String]) -> Result<bool, String> {
        Ok(false)
    }

    /// Purpose: List what one provider offers and which of it is already configured, without
    /// writing anything.
    ///
    /// Serves: `model.probe`, the panel's second step: the rows it draws as tick boxes.
    /// Design: `docs/design/web-surface.md` §6 and `docs/design/config-routing.md` §6.
    /// Up: `dispatch_surface`.
    /// Down: the implementation's probe and its read of the config.
    /// Verify: `cargo test -p loong-web` (`model_`).
    /// Nothing is written, and that is the point: pasting a key is a statement about the
    /// credentials, not about wanting every model the provider has ever published. An empty
    /// `key` means the secret is already on file.
    fn probe(&self, _provider: &str, _key: &str) -> Result<Value, String> {
        Err("this surface cannot list models".to_string())
    }

    /// Purpose: Write a provider's selection — the models ticked in the panel — and say which
    /// ones are now configured.
    ///
    /// Serves: `model.add`, the button's one action.
    /// Design: `docs/design/web-surface.md` §6 and `docs/design/config-routing.md` §6.
    /// Up: `dispatch_surface`.
    /// Down: the implementation's probe and config write.
    /// Verify: `cargo test -p loong-web` (`model_`).
    /// The list is written as given: the models in it are the models that end up on, and a
    /// model missing from it is a model that goes off. An empty `key` means the secret is on
    /// file, so nothing is probed before writing.
    fn adopt(
        &self,
        _provider: &str,
        _key: &str,
        _models: &[(String, Option<u64>)],
    ) -> Result<Value, String> {
        Err("this surface cannot add a model".to_string())
    }
}
