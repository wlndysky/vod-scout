//! Explicit, draft-only model discovery. No profile or credential is ever persisted here.
use super::{
    Connection, ProviderDestination, ProviderFormat, ResolvedProvider, Secret, Store, Value, adapters, client, profile, response_json, secret,
    validate_base_url,
};
use std::time::Duration;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::mpsc,
    time::Instant,
};

const BINDING: &str = "Saved AI credentials do not match the draft connection; enter credentials again";
const INVALID: &str = "AI provider returned an invalid model list";
const LIMIT: &str = "AI model discovery exceeded its safety limit; enter a model ID manually";
const BEDROCK: &str = "Model discovery is unavailable for Bedrock runtime connections; enter a model ID manually";
const MAX_PAGES: usize = 16;
const MAX_MODELS: usize = 4096;
// Catalog entries carry descriptions/capabilities; keep their bounded pages separate from inference.
const MAX_DISCOVERY_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredModel {
    /// The exact request model ID, never the human-readable display name.
    pub id: String,
    /// Optional upstream display metadata, falling back to the exact ID.
    pub name: String,
}

pub struct ModelDiscoveryTask {
    receiver: mpsc::Receiver<Result<Vec<DiscoveredModel>, String>>,
}
impl ModelDiscoveryTask {
    pub fn poll(&mut self) -> Option<Result<Vec<DiscoveredModel>, String>> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("AI model discovery stopped unexpectedly".into())),
        }
    }
}

/// Only call after an explicit user action showing the draft destination. No model ID required.
/// A supplied credential is ephemeral; an omitted credential must match the saved destination.
pub fn start_model_discovery(db: &Store, saved_id: Option<i64>, connection: Connection<'_>) -> Result<ModelDiscoveryTask, String> {
    // Resolve and own the exact key/destination before leaving the UI thread.
    let provider = draft_provider(db, saved_id, connection)?;
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("vod-model-discovery".into())
        .spawn(move || {
            let _ = sender.send(discover(&provider));
        })
        .map_err(|_| "Cannot start AI model discovery")?;
    Ok(ModelDiscoveryTask { receiver })
}
fn draft_provider(db: &Store, saved_id: Option<i64>, connection: Connection<'_>) -> Result<ResolvedProvider, String> {
    // the connection is checked in `draft_key`
    let (format, auth, region) = (connection.format, connection.auth, connection.region);
    // Converse runtime has no model catalog operation. Never reroute keys to a control-plane host.
    if format == ProviderFormat::AmazonBedrock {
        return Err(BEDROCK.into());
    }
    let (base, key) = draft_key(db, saved_id, connection)?;
    Ok(ResolvedProvider {
        destination: ProviderDestination {
            profile_id: 0,
            profile_name: String::new(),
            endpoint: format!("{base}/models"),
            model: String::new(),
            revision: 0,
            format,
            auth,
            region: region.into(),
            incarnation: String::new(),
        },
        key,
        client: client()?,
    })
}
/// The validated base URL of an unsaved draft and the key it may use: the one typed into the draft,
/// else the saved profile's, but only while the draft still points where that profile does.
pub(super) fn draft_key(db: &Store, saved_id: Option<i64>, connection: Connection<'_>) -> Result<(String, Secret), String> {
    let Connection { base_url, format, auth, region, credential } = connection;
    let base = validate_base_url(base_url)?;
    adapters::validate_settings(format, auth, region)?;
    let key = match credential {
        Some(credential) => adapters::encode_credential(auth, credential)?,
        None => {
            let saved = saved_id.and_then(|id| profile(db, id).ok()).ok_or(BINDING)?;
            if validate_base_url(&saved.base_url).as_deref() != Ok(base.as_str()) || saved.format != format || saved.auth != auth || saved.region != region {
                return Err(BINDING.into());
            }
            let key = secret(db, saved.id)?.ok_or("AI provider API key is required")?;
            adapters::validate_stored(auth, &key.0)?;
            key
        }
    };
    Ok((base, key))
}
fn field_text<'a>(value: &'a Value, key: &str, max: usize) -> Result<&'a str, String> {
    let text = value.get(key).and_then(Value::as_str).ok_or(INVALID)?;
    if text.is_empty() || text != text.trim() || text.len() > max || text.chars().any(char::is_control) {
        return Err(INVALID.into());
    }
    Ok(text)
}
fn optional_name(value: &Value, field: &str, id: &str) -> String {
    value.get(field).and_then(Value::as_str).filter(|s| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)).unwrap_or(id).to_string()
}
fn page(format: ProviderFormat, value: &Value, models: &mut BTreeMap<String, DiscoveredModel>) -> Result<Option<String>, String> {
    if !value.is_object() || value.get("error").is_some() {
        return Err(INVALID.into());
    }
    let array: &[Value] = match format {
        // ProtoJSON omits empty repeated fields; null also represents an unset field.
        ProviderFormat::GoogleGenerativeAi => match value.get("models") {
            None | Some(Value::Null) => &[],
            Some(Value::Array(models)) => models,
            _ => return Err(INVALID.into()),
        },
        _ => value.get("data").and_then(Value::as_array).ok_or(INVALID)?,
    };
    if array.len() > MAX_MODELS {
        return Err(LIMIT.into());
    }
    for item in array {
        let (id, name) = if format == ProviderFormat::GoogleGenerativeAi {
            if !item["supportedGenerationMethods"].as_array().is_some_and(|methods| methods.iter().any(|m| m == "generateContent")) {
                continue;
            }
            let resource = field_text(item, "name", 2055)?;
            let id = resource.strip_prefix("models/").filter(|id| !id.is_empty()).ok_or(INVALID)?;
            (id, optional_name(item, "displayName", id))
        } else {
            let id = field_text(item, "id", 2048)?;
            (id, optional_name(item, if format == ProviderFormat::AnthropicMessages { "display_name" } else { "name" }, id))
        };
        models.entry(id.into()).or_insert_with(|| DiscoveredModel { id: id.into(), name });
        if models.len() > MAX_MODELS {
            return Err(LIMIT.into());
        }
    }
    match format {
        ProviderFormat::GoogleGenerativeAi => match value.get("nextPageToken") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(token)) if token.is_empty() => Ok(None),
            Some(_) => Ok(Some(field_text(value, "nextPageToken", 4096)?.into())),
        },
        ProviderFormat::AnthropicMessages => match value.get("has_more") {
            None | Some(Value::Bool(false)) => Ok(None),
            Some(Value::Bool(true)) => Ok(Some(field_text(value, "last_id", 2048)?.into())),
            _ => Err(INVALID.into()),
        },
        // The documented OpenAI/DeepSeek list is a single page. No invented relay pagination.
        _ => {
            if value.get("has_more").and_then(Value::as_bool) == Some(true) {
                return Err(LIMIT.into());
            }
            Ok(None)
        }
    }
}
fn discover(provider: &ResolvedProvider) -> Result<Vec<DiscoveredModel>, String> {
    let start = Instant::now();
    let mut models = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut cursor: Option<String> = None;
    // Auth headers are generated using the same adapter as inference, never URLs/query keys.
    let headers = adapters::headers(provider, &[])?;
    for index in 0..MAX_PAGES {
        let remaining = Duration::from_secs(30).checked_sub(start.elapsed()).filter(|t| !t.is_zero()).ok_or(LIMIT)?;
        let mut url = reqwest::Url::parse(&provider.destination.endpoint).map_err(|_| "Invalid AI provider base URL")?;
        match provider.destination.format {
            ProviderFormat::GoogleGenerativeAi => {
                let mut query = url.query_pairs_mut();
                query.append_pair("pageSize", "1000");
                if let Some(cursor) = &cursor {
                    query.append_pair("pageToken", cursor);
                }
            }
            ProviderFormat::AnthropicMessages => {
                let mut query = url.query_pairs_mut();
                query.append_pair("limit", "1000");
                if let Some(cursor) = &cursor {
                    query.append_pair("after_id", cursor);
                }
            }
            _ => {}
        }
        let response = provider.client.get(url).headers(headers.clone()).timeout(remaining).send().map_err(|_| "AI provider request failed")?;
        let value = response_json(response, MAX_DISCOVERY_RESPONSE_BYTES)?;
        let next = page(provider.destination.format, &value, &mut models)?;
        match next {
            Some(next) => {
                if index + 1 == MAX_PAGES || !seen.insert(next.clone()) {
                    return Err(LIMIT.into());
                }
                cursor = Some(next);
            }
            None => return Ok(models.into_values().collect()),
        }
    }
    Err(LIMIT.into())
}
