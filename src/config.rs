//! Non-secret settings (`~/.config/lofty/config.json`).
//!
//! The API key is never here. A profile's key is the vault entry `<storage name>/api-key`; the
//! profile that adopted the pre-profiles sign-in reads the keychain item `api-key` in
//! `piekstra.lofty`; and `lofty mcp --key-from-env <VAR>` reads the variable it names.

use pk_cli_config::profile::Profiles;
use serde::{Deserialize, Serialize};

/// Official SDK API base (the `@loftyaicode/sdk` wire contract). Auth: `Authorization: Bearer lofty_live_…`.
pub const DEFAULT_BASE_URL: &str = "https://api.lofty.ai";

/// The internal platform API used by the website (Cognito/SigV4; some reads are
/// open). Reachable via `lofty api --internal`.
pub const INTERNAL_BASE_URL: &str = "https://api.lofty.ai/prod";

/// Keychain account the API key was stored under before profiles. The profile that
/// adopts it (`lofty profiles adopt <NAME>`) keeps reading it there.
pub const KEYCHAIN_ACCOUNT: &str = "api-key";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    /// Override the API base URL (default [`DEFAULT_BASE_URL`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,

    /// Account email of the pre-profiles sign-in (identity label only). Read for the
    /// profile that adopted that sign-in; every other profile keeps its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,

    /// The profiles, one Lofty account each; every account command names one. Written even
    /// when empty: a file without it was written by a `lofty` from before profiles, which is
    /// how the copy of an earlier config (`profile.rs`) and `profiles add` tell the two apart.
    #[serde(default)]
    pub profiles: Profiles,
}

impl Config {
    pub fn base_url(&self) -> String {
        self.base_url
            .clone()
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
    }
}

/// Config keys settable via `lofty config set <key> <value>`.
pub const KNOWN_KEYS: &[&str] = &["base_url", "username"];
