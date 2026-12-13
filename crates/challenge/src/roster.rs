//! Purpose: Per-session roster generation for the challenger and designer.
//!
//! # Contract
//! - **Serves:** the two declared agents the design's Roster section describes.
//! - **Design:** `docs/design/challenge.md` §The roster.
//! - **Upstream:** `driver`.
//! - **Downstream:** `loong_roster`.
//! - **Verify:** `cargo test -p loong-challenge roster`
//! Placeholder; implemented in Task 3.

/// Purpose: The challenge level that shapes the challenger's tone.
/// Serves: `crate::SessionOptions` and `write_roster`.
/// Design: `docs/design/challenge.md` §Entry points.
/// Up: `crates/cli/src/challenge.rs`, `crate::SessionOptions`.
/// Down: `write_roster`.
/// Verify: `cargo test -p loong-challenge roster`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Constructive, gentle.
    Weak,
    /// Thorough, analytical (default).
    Medium,
    /// Relentless, adversarial.
    Strong,
}

/// Purpose: The lowercase token the CLI and prompts use.
impl Level {
    /// Purpose: Parse a `--level` value; errors on anything but the three levels.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "weak" => Ok(Self::Weak),
            "medium" => Ok(Self::Medium),
            "strong" => Ok(Self::Strong),
            other => Err(format!("--level must be weak|medium|strong, got {other:?}")),
        }
    }

    /// Purpose: The token written into the roster and session metadata.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Weak => "weak",
            Self::Medium => "medium",
            Self::Strong => "strong",
        }
    }
}
