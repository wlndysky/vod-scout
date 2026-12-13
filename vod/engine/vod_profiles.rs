//! AI service connection metadata. Services and their keys live in the work database
//! (`vod-store`, keys sealed with DPAPI); [`VodProviderPrefs`] only carries what earlier versions
//! saved in the preferences until it is moved into the database at start.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFormat {
    #[default]
    OpenAiChatCompletions,
    OpenAiResponses,
    AnthropicMessages,
    GoogleGenerativeAi,
    AmazonBedrock,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAuth {
    #[default]
    ApiKey,
    BearerToken,
    AwsSigV4,
}

/// Services saved in the preferences by earlier versions (keys in text files next to them). Moved
/// into the work database when the app starts (`vod_provider::migrate_legacy`), then empty.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VodProviderPrefs {
    pub profiles: Vec<LegacyProfile>,
    pub active_profile_id: Option<String>,
}

impl VodProviderPrefs {
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty() && self.active_profile_id.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LegacyProfile {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub revision: u64,
    #[serde(default)]
    pub format: ProviderFormat,
    #[serde(default)]
    pub auth: ProviderAuth,
    #[serde(default)]
    pub region: String,
}

/// One AI service as saved in the work database, without its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VodProviderProfile {
    pub id: i64,
    pub name: String,
    pub base_url: String,
    pub model: String,
    /// Goes up whenever where requests go changes (address, model, protocol, sign-in, key).
    pub revision: i64,
    pub format: ProviderFormat,
    pub auth: ProviderAuth,
    pub region: String,
    /// A key is saved (it may still fail to unseal for another Windows user).
    pub has_key: bool,
    /// The service AI analysis uses.
    pub active: bool,
    /// The user confirmed sending recording text to the service as it is now.
    pub confirmed: bool,
    pub incarnation: String,
}

/// Exactly the non-secret destination shown in the transcript consent dialog.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderDestination {
    pub profile_id: i64,
    pub profile_name: String,
    pub endpoint: String,
    pub model: String,
    pub revision: i64,
    pub format: ProviderFormat,
    pub auth: ProviderAuth,
    pub region: String,
    #[serde(default)]
    pub incarnation: String,
}
