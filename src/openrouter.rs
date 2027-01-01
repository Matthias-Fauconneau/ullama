use std::path::Path;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD}};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const CALLBACK_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CALLBACK_REQUEST_BYTES: usize = 16 * 1024;
const MAX_ERROR_BODY_CHARS: usize = 300;

pub const PRIMARY_MODEL: &str = "particle-ai/particle-1:free";
pub const FALLBACK_MODELS: [&str; 3] = [
    PRIMARY_MODEL,
    "google/gemma-4-31b-it:free",
    "openrouter/free",
];

const API_KEY_FILENAME: &str = "openrouter_key";
const PKCE_VERIFIER_FILENAME: &str = "openrouter_pkce_verifier";

pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
}

pub fn generate_pkce_challenge() -> Result<PkceChallenge, String> {
    use std::io::Read as _;
    let mut bytes = [0u8; 32];
    let mut file = std::fs::File::open("/dev/urandom")
        .map_err(|err| format!("failed to open /dev/urandom: {err}"))?;
    file.read_exact(&mut bytes)
        .map_err(|err| format!("failed to read random bytes: {err}"))?;
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest);
    Ok(PkceChallenge {
        verifier,
        challenge,
    })
}

pub fn build_auth_url(port: u16, code_challenge: &str) -> String {
    format!(
        "https://openrouter.ai/auth?callback_url=http%3A%2F%2F127.0.0.1%3A{port}%2Fcallback&code_challenge={code_challenge}&code_challenge_method=S256"
    )
}

/// Waits for an OpenRouter OAuth callback request carrying `?code=...` on `listener`.
/// Ignores unrelated browser requests (e.g. speculative preconnects, `/favicon.ico`, `OPTIONS`),
/// sends an HTML response, and closes each socket immediately.
pub fn wait_for_oauth_callback(listener: std::net::TcpListener) -> Result<String, String> {
    use std::io::{Read as _, Write as _};

    loop {
        let (mut stream, peer_address) = listener
            .accept()
            .map_err(|err| format!("OAuth callback accept failed: {err}"))?;
        let _ = stream.set_read_timeout(Some(CALLBACK_READ_TIMEOUT));

        let mut buffer = Vec::with_capacity(2048);
        let mut chunk = [0u8; 2048];
        let mut read_error = None;
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(bytes_read) => {
                    buffer.extend_from_slice(&chunk[..bytes_read]);
                    if buffer.windows(4).any(|window| window == b"\r\n\r\n")
                        || buffer.len() >= MAX_CALLBACK_REQUEST_BYTES
                    {
                        break;
                    }
                }
                Err(err)
                    if err.kind() == std::io::ErrorKind::WouldBlock
                        || err.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(err) => {
                    read_error = Some(err);
                    break;
                }
            }
        }

        if let Some(err) = read_error {
            log::warn!("OAuth callback read failed from {peer_address}: {err}");
            continue;
        }
        if buffer.is_empty() {
            log::info!("Ignoring empty OAuth callback connection from {peer_address}");
            continue;
        }

        let request = String::from_utf8_lossy(&buffer);
        let request_line = request.lines().next().unwrap_or("");
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let target_path = parts.next().unwrap_or("");

        if method != "GET" {
            log::info!("Ignoring non-GET OAuth callback request: {method} {target_path}");
            let response = "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            continue;
        }

        let code = extract_query_parameter(target_path, "code");
        let error_parameter = extract_query_parameter(target_path, "error");

        if let Some(code) = code {
            log::info!(
                "Received OAuth callback code (length {}) on {}",
                code.len(),
                target_path.split('?').next().unwrap_or(target_path)
            );
            let body = "<!doctype html><html><body style='margin:0;height:100vh;display:flex;align-items:center;justify-content:center;background:#161b22;'>\
                 <a href='intent://auth/openrouter#Intent;scheme=ullama;package=io.github.matthias_fauconneau.ullama;end' \
                 style='display:flex;align-items:center;justify-content:center;width:120px;height:120px;border-radius:60px;background:#238636;color:#fff;font-size:64px;text-decoration:none;'>&#10003;</a>\
                 <iframe style='display:none' src='intent://auth/openrouter#Intent;scheme=ullama;package=io.github.matthias_fauconneau.ullama;end'></iframe>\
                 <script>setTimeout(function(){window.close();},400);</script>\
                 </body></html>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            return Ok(code);
        }

        if let Some(oauth_error) = error_parameter {
            let description =
                extract_query_parameter(target_path, "error_description").unwrap_or_default();
            log::error!("OpenRouter OAuth callback returned error: {oauth_error} {description}");
            let body = "<html><body><h2>OpenRouter authorization failed</h2><p>You can return to <b>ullama</b>.</p></body></html>";
            let response = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            return if description.is_empty() {
                Err(format!("OpenRouter authorization failed: {oauth_error}"))
            } else {
                Err(format!(
                    "OpenRouter authorization failed: {oauth_error} ({description})"
                ))
            };
        }

        log::info!("Ignoring OAuth callback request without code: {target_path}");
        let body = "Not found";
        let response = format!(
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    }
}

fn extract_query_parameter(target_path: &str, name: &str) -> Option<String> {
    let (_, query) = target_path.split_once('?')?;
    let query = query.split('#').next().unwrap_or(query);
    let prefix = format!("{name}=");
    query.split('&').find_map(|pair| {
        pair.strip_prefix(&prefix)
            .map(percent_decode)
            .filter(|value| !value.is_empty())
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let high = (bytes[index + 1] as char).to_digit(16);
                let low = (bytes[index + 2] as char).to_digit(16);
                if let (Some(high), Some(low)) = (high, low) {
                    output.push(((high << 4) | low) as u8);
                    index += 3;
                } else {
                    output.push(bytes[index]);
                    index += 1;
                }
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

pub fn take_pkce_verifier(dir: &Path) -> Result<String, String> {
    let path = dir.join(PKCE_VERIFIER_FILENAME);
    let verifier = std::fs::read_to_string(&path)
        .map_err(|err| format!("failed to read PKCE verifier: {err}"))?;
    let _ = std::fs::remove_file(&path);
    Ok(verifier.trim().to_string())
}

pub fn load_api_key(dir: &Path) -> Option<String> {
    let path = dir.join(API_KEY_FILENAME);
    let key = std::fs::read_to_string(path).ok()?;
    let trimmed = key.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn save_api_key(dir: &Path, api_key: &str) -> Result<(), String> {
    std::fs::write(dir.join(API_KEY_FILENAME), api_key.trim())
        .map_err(|err| format!("failed to save OpenRouter API key: {err}"))
}

#[derive(Serialize)]
struct KeyExchangeRequest<'a> {
    code: &'a str,
    code_verifier: &'a str,
    code_challenge_method: &'static str,
}

#[derive(Deserialize)]
struct KeyExchangeResponse {
    key: String,
}

pub fn exchange_code(code: &str, code_verifier: &str) -> Result<String, String> {
    exchange_code_with_endpoint(
        "https://openrouter.ai/api/v1/auth/keys",
        code,
        code_verifier,
    )
}

/// Calls `exchange_code`, retrying on retryable transport errors (such as Android blocking
/// background DNS with `EAI_NODATA` while the app is still behind the browser).
pub fn exchange_code_with_retry(
    code: &str,
    code_verifier: &str,
    max_attempts: usize,
    retry_delay: Duration,
) -> Result<String, String> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        match exchange_code(code, code_verifier) {
            Ok(key) => return Ok(key),
            Err(err) if attempt < max_attempts && is_retryable_exchange_error(&err) => {
                if attempt == 1 || attempt % 5 == 0 {
                    log::info!(
                        "OpenRouter key exchange blocked (attempt {attempt}/{max_attempts}); retrying after {retry_delay:?}"
                    );
                }
                std::thread::sleep(retry_delay);
            }
            Err(err) => return Err(err),
        }
    }
}

fn is_retryable_exchange_error(error_message: &str) -> bool {
    error_message.contains("transport Dns:")
        || error_message.contains("transport ConnectionFailed:")
        || error_message.contains("transport Io:")
}

fn exchange_code_with_endpoint(
    endpoint: &str,
    code: &str,
    code_verifier: &str,
) -> Result<String, String> {
    log::info!(
        "Exchanging OpenRouter OAuth code (code length {}, verifier length {})",
        code.len(),
        code_verifier.len()
    );
    let payload = KeyExchangeRequest {
        code,
        code_verifier,
        code_challenge_method: "S256",
    };
    let response = match ureq::post(endpoint)
        .set("Content-Type", "application/json")
        .send_json(payload)
    {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let raw_body = response.into_string().unwrap_or_default();
            let summary = truncate_for_display(&raw_body, MAX_ERROR_BODY_CHARS);
            let message = if summary.is_empty() {
                format!("OpenRouter key exchange failed: HTTP {status}")
            } else {
                format!("OpenRouter key exchange failed: HTTP {status}: {summary}")
            };
            log::error!("{message}");
            return Err(message);
        }
        Err(ureq::Error::Transport(transport)) => {
            let message = format!(
                "OpenRouter key exchange failed: transport {:?}: {transport}",
                transport.kind()
            );
            log::error!("{message}");
            return Err(message);
        }
    };
    let parsed: KeyExchangeResponse = response.into_json().map_err(|err| {
        let message = format!("invalid OpenRouter key response: {err}");
        log::error!("{message}");
        message
    })?;
    log::info!(
        "OpenRouter key exchange succeeded (key length {})",
        parsed.key.len()
    );
    Ok(parsed.key)
}

fn truncate_for_display(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    format!("{prefix}...")
}

#[derive(Serialize)]
#[serde(untagged)]
enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrlData },
}

#[derive(Serialize)]
struct ImageUrlData {
    url: String,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: MessageContent,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'static str,
    models: [&'static str; 3],
    messages: Vec<ChatMessage<'a>>,
}

#[derive(Deserialize)]
struct ChatChoiceMessage {
    content: String,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatChoiceMessage,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
    model: Option<String>,
    usage: Option<serde_json::Value>,
}

const SYSTEM_PROMPT: &str = "You are an expert in the ulam procedural 3D modeling language. \
Return ONLY the complete updated ulam source code inside a single ```ulam ... ``` fenced code block. \
Preserve `fn main(seed: int) -> Surface` and all valid helper functions.";

pub const ORACLE_RELAY_ENDPOINT: &str = "https://140.86.213.90.sslip.io/v1/chat/completions";
pub const OPENROUTER_ENDPOINT: &str = "https://openrouter.ai/api/v1/chat/completions";
pub const RELAY_ENDPOINT: &str =
    "https://ullama-relay.matthias-fauconneau.workers.dev/v1/chat/completions";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ModelChoice {
    #[default]
    Auto,
    Oracle,
    Gemini,
    OpenRouter,
    CloudflareGemini,
    CloudflareOpenRouter,
}

impl ModelChoice {
    pub fn next(self) -> Self {
        match self {
            ModelChoice::Auto => ModelChoice::Oracle,
            ModelChoice::Oracle => ModelChoice::Gemini,
            ModelChoice::Gemini => ModelChoice::OpenRouter,
            ModelChoice::OpenRouter => ModelChoice::CloudflareGemini,
            ModelChoice::CloudflareGemini => ModelChoice::CloudflareOpenRouter,
            ModelChoice::CloudflareOpenRouter => ModelChoice::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ModelChoice::Auto => "Auto",
            ModelChoice::Oracle => "Oracle",
            ModelChoice::Gemini => "Gemini",
            ModelChoice::OpenRouter => "OpenRouter",
            ModelChoice::CloudflareGemini => "CF Gemini",
            ModelChoice::CloudflareOpenRouter => "CF OR",
        }
    }
}

pub fn send_messages_via_oracle_relay(
    messages: &[crate::harness::HarnessMessage],
) -> Result<(String, String), String> {
    let (content, model, _usage) = send_messages_via_oracle_relay_with_usage(messages)?;
    Ok((content, model))
}

pub fn send_messages_via_oracle_relay_with_usage(
    messages: &[crate::harness::HarnessMessage],
) -> Result<(String, String, Option<serde_json::Value>), String> {
    send_messages_via_oracle_relay_with_options(messages, None)
}

pub fn send_messages_via_oracle_relay_with_options(
    messages: &[crate::harness::HarnessMessage],
    reasoning_effort: Option<&str>,
) -> Result<(String, String, Option<serde_json::Value>), String> {
    let serialized_messages: Vec<serde_json::Value> = messages
        .iter()
        .map(|message| message.to_openai_json())
        .collect();
    let mut payload = serde_json::json!({
        "messages": serialized_messages,
    });
    if let Some(effort) = reasoning_effort {
        payload["reasoning_effort"] = serde_json::Value::String(effort.to_string());
    }
    send_raw_chat_completion_with_usage(ORACLE_RELAY_ENDPOINT, None, &payload, "oracle-relay")
}

pub fn send_messages_via_cloudflare_relay(
    messages: &[crate::harness::HarnessMessage],
) -> Result<(String, String), String> {
    let (content, model, _usage) =
        send_messages_via_cloudflare_relay_with_options(messages, "auto", None, None)?;
    Ok((content, model))
}

pub fn send_messages_via_cloudflare_relay_with_options(
    messages: &[crate::harness::HarnessMessage],
    provider: &str,
    model: Option<&str>,
    reasoning_effort: Option<&str>,
) -> Result<(String, String, Option<serde_json::Value>), String> {
    let serialized_messages: Vec<serde_json::Value> = messages
        .iter()
        .map(|message| message.to_openai_json())
        .collect();
    let mut payload = serde_json::json!({
        "provider": provider,
        "messages": serialized_messages,
    });
    if let Some(model_name) = model {
        payload["model"] = serde_json::Value::String(model_name.to_string());
    } else if provider != "gemini" {
        payload["model"] = serde_json::Value::String(PRIMARY_MODEL.to_string());
        payload["models"] = serde_json::json!(FALLBACK_MODELS);
    }
    if let Some(effort) = reasoning_effort {
        payload["reasoning_effort"] = serde_json::Value::String(effort.to_string());
    }
    let label = match provider {
        "gemini" => "cloudflare-gemini",
        "openrouter" => "cloudflare-openrouter",
        _ => "cloudflare-relay",
    };
    send_raw_chat_completion_with_usage(RELAY_ENDPOINT, None, &payload, label)
}

pub fn send_messages(
    api_key: &str,
    messages: &[crate::harness::HarnessMessage],
) -> Result<(String, String), String> {
    let (content, model, _usage) = send_messages_with_options(api_key, messages, None)?;
    Ok((content, model))
}

pub fn send_messages_with_options(
    api_key: &str,
    messages: &[crate::harness::HarnessMessage],
    reasoning_effort: Option<&str>,
) -> Result<(String, String, Option<serde_json::Value>), String> {
    let serialized_messages: Vec<serde_json::Value> = messages
        .iter()
        .map(|message| message.to_openai_json())
        .collect();
    let mut payload = serde_json::json!({
        "model": PRIMARY_MODEL,
        "models": FALLBACK_MODELS,
        "messages": serialized_messages,
    });
    if let Some(effort) = reasoning_effort {
        payload["reasoning"] = serde_json::json!({ "effort": effort });
    }
    send_raw_chat_completion_with_usage(OPENROUTER_ENDPOINT, Some(api_key), &payload, PRIMARY_MODEL)
}

fn send_raw_chat_completion(
    endpoint: &str,
    api_key: Option<&str>,
    payload: &serde_json::Value,
    default_model_label: &str,
) -> Result<(String, String), String> {
    let (content, model, _usage) =
        send_raw_chat_completion_with_usage(endpoint, api_key, payload, default_model_label)?;
    Ok((content, model))
}

fn send_raw_chat_completion_with_usage(
    endpoint: &str,
    api_key: Option<&str>,
    payload: &serde_json::Value,
    default_model_label: &str,
) -> Result<(String, String, Option<serde_json::Value>), String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(90))
        .timeout_write(Duration::from_secs(15))
        .build();
    let mut request = agent
        .post(endpoint)
        .set("Content-Type", "application/json")
        .set("HTTP-Referer", "https://github.com/Matthias-Fauconneau/ullama")
        .set("X-Title", "ullama");
    if let Some(key) = api_key {
        request = request.set("Authorization", &format!("Bearer {key}"));
    }
    let response = match request.send_json(payload) {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let raw_body = response.into_string().unwrap_or_default();
            let summary = truncate_for_display(&raw_body, MAX_ERROR_BODY_CHARS);
            let message = if summary.is_empty() {
                format!("{default_model_label} request failed: HTTP {status}")
            } else {
                format!("{default_model_label} request failed: HTTP {status}: {summary}")
            };
            log::error!("{message}");
            return Err(message);
        }
        Err(ureq::Error::Transport(transport)) => {
            let message = format!(
                "{default_model_label} request failed: transport {:?}: {transport}",
                transport.kind()
            );
            log::error!("{message}");
            return Err(message);
        }
    };
    let response: ChatResponse = response.into_json().map_err(|err| {
        let message = format!("invalid {default_model_label} response: {err}");
        log::error!("{message}");
        message
    })?;
    let used_model = response
        .model
        .unwrap_or_else(|| default_model_label.to_string());
    let usage = response.usage;
    let content = response
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| format!("{default_model_label} returned no choices"))?
        .message
        .content;
    Ok((content, used_model, usage))
}

pub fn edit_ulam_model(
    api_key: &str,
    current_source: &str,
    user_prompt: &str,
) -> Result<(String, String), String> {
    edit_ulam_model_at(
        OPENROUTER_ENDPOINT,
        Some(api_key),
        current_source,
        user_prompt,
    )
}

pub fn edit_ulam_model_via_relay(
    current_source: &str,
    user_prompt: &str,
) -> Result<(String, String), String> {
    edit_ulam_model_at(RELAY_ENDPOINT, None, current_source, user_prompt)
}

fn edit_ulam_model_at(
    endpoint: &str,
    api_key: Option<&str>,
    current_source: &str,
    user_prompt: &str,
) -> Result<(String, String), String> {
    let user_content = format!(
        "Current ulam script:\n```ulam\n{current_source}\n```\n\nRequested edit:\n{user_prompt}"
    );
    let payload = ChatRequest {
        model: PRIMARY_MODEL,
        models: FALLBACK_MODELS,
        messages: vec![
            ChatMessage {
                role: "system",
                content: MessageContent::Text(SYSTEM_PROMPT.to_string()),
            },
            ChatMessage {
                role: "user",
                content: MessageContent::Text(user_content),
            },
        ],
    };
    send_chat_completion(endpoint, api_key, payload)
}

pub fn edit_ulam_model_with_image(
    api_key: &str,
    current_source: &str,
    user_prompt: &str,
    jpeg_bytes: &[u8],
) -> Result<(String, String), String> {
    edit_ulam_model_with_image_at(
        OPENROUTER_ENDPOINT,
        Some(api_key),
        current_source,
        user_prompt,
        jpeg_bytes,
    )
}

pub fn edit_ulam_model_with_image_via_relay(
    current_source: &str,
    user_prompt: &str,
    jpeg_bytes: &[u8],
) -> Result<(String, String), String> {
    edit_ulam_model_with_image_at(
        RELAY_ENDPOINT,
        None,
        current_source,
        user_prompt,
        jpeg_bytes,
    )
}

fn edit_ulam_model_with_image_at(
    endpoint: &str,
    api_key: Option<&str>,
    current_source: &str,
    user_prompt: &str,
    jpeg_bytes: &[u8],
) -> Result<(String, String), String> {
    let encoded_image = BASE64_STANDARD.encode(jpeg_bytes);
    let prompt_text = format!(
        "Current ulam script:\n```ulam\n{current_source}\n```\n\n\
         Look at the attached photo and update the ulam script to match it.\n\
         Additional instruction: {user_prompt}"
    );
    let payload = ChatRequest {
        model: PRIMARY_MODEL,
        models: FALLBACK_MODELS,
        messages: vec![
            ChatMessage {
                role: "system",
                content: MessageContent::Text(SYSTEM_PROMPT.to_string()),
            },
            ChatMessage {
                role: "user",
                content: MessageContent::Parts(vec![
                    ContentPart::Text { text: prompt_text },
                    ContentPart::ImageUrl {
                        image_url: ImageUrlData {
                            url: format!("data:image/jpeg;base64,{encoded_image}"),
                        },
                    },
                ]),
            },
        ],
    };
    send_chat_completion(endpoint, api_key, payload)
}

fn send_chat_completion(
    endpoint: &str,
    api_key: Option<&str>,
    payload: ChatRequest<'_>,
) -> Result<(String, String), String> {
    let mut request = ureq::post(endpoint)
        .set("Content-Type", "application/json")
        .set("HTTP-Referer", "https://github.com/Matthias-Fauconneau/ullama")
        .set("X-Title", "ullama");
    if let Some(key) = api_key {
        request = request.set("Authorization", &format!("Bearer {key}"));
    }
    let response = match request.send_json(payload)
    {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let raw_body = response.into_string().unwrap_or_default();
            let summary = truncate_for_display(&raw_body, MAX_ERROR_BODY_CHARS);
            let message = if summary.is_empty() {
                format!("OpenRouter request failed: HTTP {status}")
            } else {
                format!("OpenRouter request failed: HTTP {status}: {summary}")
            };
            log::error!("{message}");
            return Err(message);
        }
        Err(ureq::Error::Transport(transport)) => {
            let message = format!(
                "OpenRouter request failed: transport {:?}: {transport}",
                transport.kind()
            );
            log::error!("{message}");
            return Err(message);
        }
    };
    let response: ChatResponse = response.into_json().map_err(|err| {
        let message = format!("invalid OpenRouter response: {err}");
        log::error!("{message}");
        message
    })?;

    let used_model = response
        .model
        .unwrap_or_else(|| PRIMARY_MODEL.to_string());
    let content = response
        .choices
        .into_iter()
        .next()
        .ok_or_else(|| "OpenRouter returned no choices".to_string())?
        .message
        .content;

    let code = extract_code_block(&content)
        .ok_or_else(|| "model response did not contain a code block".to_string())?;
    Ok((code, used_model))
}

pub fn extract_code_block(content: &str) -> Option<String> {
    let start_marker = if let Some(idx) = content.find("```ulam") {
        idx + "```ulam".len()
    } else if let Some(idx) = content.find("```") {
        idx + "```".len()
    } else {
        return None;
    };
    let rest = &content[start_marker..];
    let rest = rest.strip_prefix('\r').unwrap_or(rest);
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    let end = rest.find("```")?;
    Some(rest[..end].trim_end().to_string() + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn extract_query_parameter_decodes_percent_encoding() {
        assert_eq!(
            extract_query_parameter("/callback?foo=1&code=abc%2Bdef%2F123#frag", "code"),
            Some("abc+def/123".to_string())
        );
        assert_eq!(extract_query_parameter("/callback?code=", "code"), None);
        assert_eq!(extract_query_parameter("/favicon.ico", "code"), None);
    }

    #[test]
    fn wait_for_oauth_callback_ignores_preconnect_and_favicon() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let address = listener.local_addr().expect("listener address");

        let client = std::thread::spawn(move || {
            // 1. Empty preconnect
            drop(TcpStream::connect(address).expect("connect empty"));
            // 2. Favicon request
            let mut favicon = TcpStream::connect(address).expect("connect favicon");
            favicon
                .write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .expect("write favicon");
            let mut response = String::new();
            favicon.read_to_string(&mut response).expect("read favicon");
            assert!(response.starts_with("HTTP/1.1 404"));
            // 3. Actual OAuth callback
            let mut callback = TcpStream::connect(address).expect("connect callback");
            callback
                .write_all(b"GET /callback?code=test%2Dcode%5F1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .expect("write callback");
            let mut ok_response = String::new();
            callback
                .read_to_string(&mut ok_response)
                .expect("read callback");
            assert!(ok_response.starts_with("HTTP/1.1 200"));
        });

        let code = wait_for_oauth_callback(listener).expect("receive oauth code");
        client.join().expect("client thread");
        assert_eq!(code, "test-code_1");
    }

    #[test]
    fn pkce_challenge_uses_sha256_base64url_without_padding() {
        let pkce = generate_pkce_challenge().expect("generate pkce");
        assert!(pkce.verifier.len() >= 43);
        assert!(!pkce.verifier.contains('='));
        assert!(!pkce.challenge.contains('='));
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(pkce.verifier.as_bytes()));
        assert_eq!(pkce.challenge, expected);
    }

    #[test]
    fn wait_for_oauth_callback_surfaces_oauth_error_parameter() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let address = listener.local_addr().expect("listener address");

        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(address).expect("connect callback");
            stream
                .write_all(
                    b"GET /callback?error=access_denied&error_description=user+cancelled HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                )
                .expect("write error callback");
            let mut response = String::new();
            stream.read_to_string(&mut response).expect("read error response");
            assert!(response.starts_with("HTTP/1.1 400"));
        });

        let err = wait_for_oauth_callback(listener).expect_err("expected oauth error");
        client.join().expect("client thread");
        assert!(err.contains("access_denied"), "unexpected error: {err}");
        assert!(err.contains("user cancelled"), "unexpected error: {err}");
    }

    fn spawn_mock_exchange_server(
        status: &str,
        body: &str,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let address = listener.local_addr().expect("mock address");
        let status = status.to_string();
        let body = body.to_string();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut request_bytes = Vec::new();
            let mut chunk = [0u8; 2048];
            let header_end = loop {
                let n = stream.read(&mut chunk).expect("read request");
                if n == 0 {
                    break None;
                }
                request_bytes.extend_from_slice(&chunk[..n]);
                if let Some(pos) = request_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(pos + 4);
                }
            };
            if let Some(end) = header_end {
                let headers = String::from_utf8_lossy(&request_bytes[..end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        if name.eq_ignore_ascii_case("content-length") {
                            value.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                while request_bytes.len() - end < content_length {
                    let n = stream.read(&mut chunk).expect("read body");
                    if n == 0 {
                        break;
                    }
                    request_bytes.extend_from_slice(&chunk[..n]);
                }
            }
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            String::from_utf8_lossy(&request_bytes).into_owned()
        });
        (format!("http://{address}/api/v1/auth/keys"), handle)
    }

    #[test]
    fn exchange_code_parses_success_response_and_sends_pkce_payload() {
        let (endpoint, server) = spawn_mock_exchange_server("200 OK", r#"{"key":"sk-or-test-123"}"#);
        let key = exchange_code_with_endpoint(&endpoint, "auth-code-1", "verifier-1")
            .expect("exchange should succeed");
        let raw_request = server.join().expect("server thread");
        assert_eq!(key, "sk-or-test-123");
        assert!(raw_request.contains("\"code\":\"auth-code-1\""));
        assert!(raw_request.contains("\"code_verifier\":\"verifier-1\""));
        assert!(raw_request.contains("\"code_challenge_method\":\"S256\""));
    }

    #[test]
    fn exchange_code_includes_http_error_body() {
        let (endpoint, server) = spawn_mock_exchange_server(
            "400 Bad Request",
            r#"{"error":{"message":"Invalid code","code":400}}"#,
        );
        let err = exchange_code_with_endpoint(&endpoint, "bad-code", "verifier-1")
            .expect_err("expected HTTP 400 error");
        let _ = server.join();
        assert!(err.contains("HTTP 400"), "unexpected error: {err}");
        assert!(err.contains("Invalid code"), "unexpected error: {err}");
    }

    #[test]
    fn exchange_code_reports_invalid_json_and_transport_error() {
        let (endpoint, server) = spawn_mock_exchange_server("200 OK", "not-json");
        let err = exchange_code_with_endpoint(&endpoint, "code", "verifier")
            .expect_err("expected invalid json error");
        let _ = server.join();
        assert!(
            err.contains("invalid OpenRouter key response"),
            "unexpected error: {err}"
        );

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral listener");
        let closed_address = listener.local_addr().expect("ephemeral address");
        drop(listener);
        let closed_endpoint = format!("http://{closed_address}/api/v1/auth/keys");
        let transport_err = exchange_code_with_endpoint(&closed_endpoint, "code", "verifier")
            .expect_err("expected transport error");
        assert!(
            transport_err.contains("transport"),
            "unexpected error: {transport_err}"
        );
    }

    #[test]
    fn retryable_exchange_error_matches_background_dns_and_network_errors() {
        assert!(is_retryable_exchange_error(
            "OpenRouter key exchange failed: transport Dns: No address associated with hostname"
        ));
        assert!(is_retryable_exchange_error(
            "OpenRouter key exchange failed: transport ConnectionFailed: refused"
        ));
        assert!(!is_retryable_exchange_error(
            "OpenRouter key exchange failed: HTTP 400: {\"error\":{\"message\":\"Invalid code\"}}"
        ));
    }

    #[test]
    fn multimodal_payload_encodes_jpeg_data_uri() {
        let encoded = BASE64_STANDARD.encode([0xFFu8, 0xD8, 0xFF, 0xE0]);
        let payload = ChatRequest {
            model: PRIMARY_MODEL,
            models: FALLBACK_MODELS,
            messages: vec![ChatMessage {
                role: "user",
                content: MessageContent::Parts(vec![
                    ContentPart::Text {
                        text: "recreate".to_string(),
                    },
                    ContentPart::ImageUrl {
                        image_url: ImageUrlData {
                            url: format!("data:image/jpeg;base64,{encoded}"),
                        },
                    },
                ]),
            }],
        };
        let json = serde_json::to_string(&payload).expect("serialize multimodal payload");
        assert!(json.contains("\"type\":\"image_url\""));
        assert!(json.contains(&format!("data:image/jpeg;base64,{encoded}")));
    }
}
