//! Wire adapters: one selected protocol, shared by probes and transcript tasks.
use super::{ProviderAuth, ProviderDestination, ProviderFormat, ResolvedProvider, Secret, validate_key};
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub enum ProviderCredential<'a> {
    ApiKey(&'a str),
    AwsSigV4 { access_key_id: &'a str, secret_access_key: &'a str, session_token: Option<&'a str> },
}
#[derive(Serialize, Deserialize)]
struct AwsCredential<'a> {
    access_key_id: &'a str,
    secret_access_key: &'a str,
    session_token: Option<&'a str>,
}
const INVALID_AWS: &str = "Invalid AWS signing credentials";

pub(super) fn validate_settings(format: ProviderFormat, auth: ProviderAuth, region: &str) -> Result<(), String> {
    if auth == ProviderAuth::AwsSigV4 {
        if format != ProviderFormat::AmazonBedrock {
            return Err("AWS SigV4 authentication requires Amazon Bedrock format".into());
        }
        if region.is_empty() || region.len() > 64 || !region.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Err("AWS region is required for SigV4 authentication".into());
        }
    } else if !region.is_empty() {
        return Err("AWS region is only used for SigV4 authentication".into());
    }
    Ok(())
}
pub(super) fn validate_model(format: ProviderFormat, model: &str) -> Result<(), String> {
    if matches!(format, ProviderFormat::GoogleGenerativeAi | ProviderFormat::AmazonBedrock) {
        let component = if format == ProviderFormat::GoogleGenerativeAi { model.strip_prefix("models/").unwrap_or(model) } else { model };
        if component.is_empty() || matches!(component, "." | "..") {
            return Err("AI provider model is required".into());
        }
    }
    Ok(())
}
fn validate_aws(c: &AwsCredential<'_>) -> Result<(), String> {
    if c.access_key_id.is_empty() || c.access_key_id.len() > 128 || !c.access_key_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(INVALID_AWS.into());
    }
    validate_key(c.secret_access_key.as_bytes()).map_err(|_| INVALID_AWS)?;
    if c.secret_access_key.contains(['"', '\\']) {
        return Err(INVALID_AWS.into());
    }
    if let Some(token) = c.session_token {
        validate_key(token.as_bytes()).map_err(|_| INVALID_AWS)?;
        if token.contains(['"', '\\']) {
            return Err(INVALID_AWS.into());
        }
    }
    Ok(())
}
pub(super) fn encode_credential(auth: ProviderAuth, credential: ProviderCredential<'_>) -> Result<Secret, String> {
    match (auth, credential) {
        (ProviderAuth::AwsSigV4, ProviderCredential::AwsSigV4 { access_key_id, secret_access_key, session_token }) => {
            let c = AwsCredential { access_key_id, secret_access_key, session_token };
            validate_aws(&c)?;
            let bytes = Secret(serde_json::to_vec(&c).map_err(|_| INVALID_AWS)?);
            if bytes.0.len() > 2560 {
                return Err("AWS credentials exceed secure storage limit".into());
            }
            Ok(bytes)
        }
        (ProviderAuth::ApiKey | ProviderAuth::BearerToken, ProviderCredential::ApiKey(key)) => {
            validate_key(key.as_bytes())?;
            Ok(Secret(key.as_bytes().to_vec()))
        }
        _ => Err("Credentials do not match the selected authentication method".into()),
    }
}
pub(super) fn validate_stored(auth: ProviderAuth, key: &[u8]) -> Result<(), String> {
    if auth == ProviderAuth::AwsSigV4 {
        let c: AwsCredential<'_> = serde_json::from_slice(key).map_err(|_| INVALID_AWS)?;
        validate_aws(&c)
    } else {
        validate_key(key)
    }
}
/// RFC3986 encoding, used for model path components and AWS canonical URI.
pub(super) fn encode_path(value: &str, preserve_slashes: bool) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') || (preserve_slashes && b == b'/') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
    out
}
pub(super) fn endpoint(base: &str, model: &str, format: ProviderFormat) -> String {
    match format {
        ProviderFormat::OpenAiChatCompletions => format!("{base}/chat/completions"),
        ProviderFormat::OpenAiResponses => format!("{base}/responses"),
        ProviderFormat::AnthropicMessages => format!("{base}/messages"),
        ProviderFormat::GoogleGenerativeAi => format!("{base}/models/{}:generateContent", encode_path(model.strip_prefix("models/").unwrap_or(model), false)),
        ProviderFormat::AmazonBedrock => format!("{base}/model/{}/converse", encode_path(model, false)),
    }
}
/// DeepSeek's hybrid models take `thinking: disabled`; the reasoning-only ones (reasoner, R1)
/// cannot turn it off. Matched by name prefix, so a differently spelled or relayed model still
/// gets the toggle instead of silently thinking through the whole output budget.
fn deepseek_non_thinking(d: &ProviderDestination) -> bool {
    let model = d.model.to_ascii_lowercase();
    model.starts_with("deepseek") && !model.contains("reasoner") && !model.contains("r1")
}
pub(super) fn body(d: &ProviderDestination, system: Option<&str>, prompt: &str, probe: bool) -> Value {
    // room for a dozen candidates with their titles and reasons
    let tokens = if probe { 16 } else { 8192 };
    match d.format {
        ProviderFormat::OpenAiChatCompletions => {
            let mut messages = Vec::with_capacity(2);
            if let Some(system) = system {
                messages.push(json!({"role":"system","content":system}));
            }
            messages.push(json!({"role":"user","content":prompt}));
            // Keep the probe budget equal to the analysis budget (8192): a reasoning model's
            // thinking chain can exhaust a small limit before writing any visible text, which
            // would falsely fail the connection test.
            let chat_tokens = if probe { 8192 } else { tokens };
            let mut body = json!({"model":d.model,"max_tokens":chat_tokens,"stream":false,"messages":messages});
            if deepseek_non_thinking(d) {
                body["thinking"] = json!({"type":"disabled"});
            }
            // No response_format: relays and models that reject it would fail the whole request,
            // and the reply parser already reads JSON out of prose or code fences anyway.
            body
        }
        ProviderFormat::OpenAiResponses => {
            let mut body = json!({"model":d.model,"max_output_tokens":tokens,"stream":false,"store":false,"input":[{"role":"user","content":[{"type":"input_text","text":prompt}]}]});
            if let Some(system) = system {
                body["instructions"] = json!(system);
            }
            if !probe {
                body["text"] = json!({"format":{"type":"json_object"}});
            }
            body
        }
        ProviderFormat::AnthropicMessages => {
            let mut body = json!({"model":d.model,"max_tokens":tokens,"stream":false,"messages":[{"role":"user","content":[{"type":"text","text":prompt}]}]});
            if let Some(system) = system {
                body["system"] = json!(system);
            }
            if d.endpoint == "https://api.deepseek.com/anthropic/v1/messages" && deepseek_non_thinking(d) {
                body["thinking"] = json!({"type":"disabled"});
            }
            body
        }
        ProviderFormat::GoogleGenerativeAi => {
            let mut body = json!({"contents":[{"role":"user","parts":[{"text":prompt}]}],"generationConfig":{"maxOutputTokens":tokens}});
            if let Some(system) = system {
                body["systemInstruction"] = json!({"parts":[{"text":system}]});
            }
            if !probe {
                body["generationConfig"]["responseMimeType"] = json!("application/json");
            }
            body
        }
        ProviderFormat::AmazonBedrock => {
            let mut body = json!({"messages":[{"role":"user","content":[{"text":prompt}]}],"inferenceConfig":{"maxTokens":tokens}});
            if let Some(system) = system {
                body["system"] = json!([{"text":system}]);
            }
            body
        }
    }
}
fn text_blocks(blocks: Option<&Vec<Value>>, kind: Option<(&str, &str)>, text_key: &str) -> String {
    let mut text = String::new();
    if let Some(blocks) = blocks {
        for block in blocks {
            if kind.is_some_and(|(key, value)| block[key].as_str() != Some(value)) {
                continue;
            }
            if let Some(part) = block[text_key].as_str() {
                text.push_str(part);
            }
        }
    }
    text
}
/// What a service answered: its text, and whether it stopped at its output limit (the text is then
/// cut off, and only the parts it finished can be used).
pub(crate) struct Reply {
    pub text: String,
    pub cut: bool,
}

/// The service stopped because it ran out of output room, in each protocol's own words.
fn cut_off(format: ProviderFormat, envelope: &Value) -> bool {
    let at = |pointer: &str, value: &str| envelope.pointer(pointer).and_then(Value::as_str) == Some(value);
    match format {
        ProviderFormat::OpenAiChatCompletions => at("/choices/0/finish_reason", "length"),
        ProviderFormat::OpenAiResponses => at("/status", "incomplete") && at("/incomplete_details/reason", "max_output_tokens"),
        ProviderFormat::AnthropicMessages => at("/stop_reason", "max_tokens"),
        ProviderFormat::GoogleGenerativeAi => at("/candidates/0/finishReason", "MAX_TOKENS"),
        ProviderFormat::AmazonBedrock => at("/stopReason", "max_tokens"),
    }
}

pub(super) fn answer(format: ProviderFormat, envelope: &Value) -> Result<Reply, String> {
    let cut = cut_off(format, envelope);
    let text = match format {
        ProviderFormat::OpenAiChatCompletions => {
            let content = envelope.pointer("/choices/0/message/content").and_then(Value::as_str).unwrap_or("");
            if content.trim().is_empty()
                && !cut
                && envelope.pointer("/choices/0/message/reasoning_content").and_then(Value::as_str).is_some_and(|reasoning| !reasoning.trim().is_empty())
            {
                return Err("AI provider returned reasoning without a final answer".into());
            }
            content.to_string()
        }
        ProviderFormat::OpenAiResponses => {
            if envelope["status"] == "incomplete" && !cut {
                return Err(match envelope.pointer("/incomplete_details/reason").and_then(Value::as_str) {
                    Some("content_filter") => "AI service filtered the response",
                    _ => "AI service returned an incomplete response",
                }
                .into());
            }
            let mut text = String::new();
            if let Some(items) = envelope["output"].as_array() {
                for item in items {
                    if item["type"] == "message" && item["role"] == "assistant" {
                        text.push_str(&text_blocks(item["content"].as_array(), Some(("type", "output_text")), "text"));
                    }
                }
            }
            text
        }
        ProviderFormat::AnthropicMessages => {
            if envelope["stop_reason"] == "refusal" {
                return Err("AI service filtered the response".into());
            }
            let blocks = envelope["content"].as_array();
            let text = text_blocks(blocks, Some(("type", "text")), "text");
            if !cut && text.trim().is_empty() && blocks.is_some_and(|items| items.iter().any(|item| item["type"] == "thinking")) {
                return Err("AI provider returned reasoning without a final answer".into());
            }
            text
        }
        ProviderFormat::GoogleGenerativeAi => {
            let parts = envelope.pointer("/candidates/0/content/parts").and_then(Value::as_array);
            let mut text = String::new();
            if let Some(parts) = parts {
                for part in parts {
                    if part["thought"] != true
                        && let Some(t) = part["text"].as_str()
                    {
                        text.push_str(t);
                    }
                }
            }
            text
        }
        ProviderFormat::AmazonBedrock => text_blocks(envelope.pointer("/output/message/content").and_then(Value::as_array), None, "text"),
    };
    match (text.trim().is_empty(), cut) {
        (true, true) => Err(super::CUT_OFF.into()),
        (true, false) => Err("AI provider returned no answer".into()),
        (false, _) => Ok(Reply { text, cut }),
    }
}
fn sensitive(value: &[u8]) -> Result<HeaderValue, String> {
    let mut v = HeaderValue::from_bytes(value).map_err(|_| "Invalid AI provider API key")?;
    v.set_sensitive(true);
    Ok(v)
}
pub(super) fn headers(provider: &ResolvedProvider, payload: &[u8]) -> Result<HeaderMap, String> {
    if provider.destination.auth == ProviderAuth::AwsSigV4 {
        let now: chrono::DateTime<chrono::Utc> = std::time::SystemTime::now().into();
        return signed_headers(&provider.destination, &provider.key.0, payload, &now.format("%Y%m%dT%H%M%SZ").to_string());
    }
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    match (provider.destination.format, provider.destination.auth) {
        (ProviderFormat::AnthropicMessages, ProviderAuth::ApiKey) => {
            headers.insert("x-api-key", sensitive(&provider.key.0)?);
        }
        (ProviderFormat::GoogleGenerativeAi, ProviderAuth::ApiKey) => {
            headers.insert("x-goog-api-key", sensitive(&provider.key.0)?);
        }
        _ => {
            let mut bytes = Secret(Vec::with_capacity(7 + provider.key.0.len()));
            bytes.0.extend_from_slice(b"Bearer ");
            bytes.0.extend_from_slice(&provider.key.0);
            headers.insert("authorization", sensitive(&bytes.0)?);
        }
    }
    if provider.destination.format == ProviderFormat::AnthropicMessages {
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    }
    Ok(headers)
}
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
fn hash(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}
fn hmac(key: &[u8], bytes: &[u8]) -> Result<Secret, String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| INVALID_AWS)?;
    mac.update(bytes);
    Ok(Secret(mac.finalize().into_bytes().to_vec()))
}
pub(super) fn signed_headers(d: &ProviderDestination, key: &[u8], payload: &[u8], date_time: &str) -> Result<HeaderMap, String> {
    let c: AwsCredential<'_> = serde_json::from_slice(key).map_err(|_| INVALID_AWS)?;
    validate_aws(&c)?;
    let url = reqwest::Url::parse(&d.endpoint).map_err(|_| "Invalid AI provider base URL")?;
    let host = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().ok_or("Invalid AI provider base URL")?),
        None => url.host_str().ok_or("Invalid AI provider base URL")?.to_string(),
    };
    let date = &date_time[..8];
    let payload_hash = hash(payload);
    let mut canonical_headers =
        zeroize::Zeroizing::new(format!("content-type:application/json\nhost:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{date_time}\n"));
    let mut signed = "content-type;host;x-amz-content-sha256;x-amz-date".to_string();
    if let Some(token) = c.session_token {
        canonical_headers.push_str("x-amz-security-token:");
        canonical_headers.push_str(token);
        canonical_headers.push('\n');
        signed.push_str(";x-amz-security-token");
    }
    // Bedrock (unlike S3) uses standard SigV4 double URI encoding.
    let canonical = zeroize::Zeroizing::new(format!("POST\n{}\n\n{}\n{signed}\n{payload_hash}", encode_path(url.path(), true), canonical_headers.as_str()));
    let scope = format!("{date}/{}/bedrock/aws4_request", d.region);
    let string_to_sign = format!("AWS4-HMAC-SHA256\n{date_time}\n{scope}\n{}", hash(canonical.as_bytes()));
    let mut initial = Secret(b"AWS4".to_vec());
    initial.0.extend_from_slice(c.secret_access_key.as_bytes());
    let date_key = hmac(&initial.0, date.as_bytes())?;
    let region_key = hmac(&date_key.0, d.region.as_bytes())?;
    let service_key = hmac(&region_key.0, b"bedrock")?;
    let signing_key = hmac(&service_key.0, b"aws4_request")?;
    let signature = hmac(&signing_key.0, string_to_sign.as_bytes())?;
    let authorization =
        zeroize::Zeroizing::new(format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={}", c.access_key_id, hex(&signature.0)));
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert("host", HeaderValue::from_str(&host).map_err(|_| "Invalid AI provider base URL")?);
    headers.insert("x-amz-date", HeaderValue::from_str(date_time).map_err(|_| INVALID_AWS)?);
    headers.insert("x-amz-content-sha256", HeaderValue::from_str(&payload_hash).map_err(|_| INVALID_AWS)?);
    if let Some(token) = c.session_token {
        headers.insert("x-amz-security-token", sensitive(token.as_bytes())?);
    }
    headers.insert("authorization", sensitive(authorization.as_bytes())?);
    Ok(headers)
}
