use std::path::Path;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ureq::Agent;

/// Build an HTTP agent using native TLS (Android's BoringSSL, no ring/clang needed).
fn http_agent() -> Result<Agent, String> {
    let connector = native_tls::TlsConnector::new()
        .map_err(|e| format!("failed to create TLS connector: {e}"))?;
    Ok(Agent::builder()
        .tls_connector(Arc::new(connector))
        .build())
}

pub const PRIMARY_MODEL: &str = "particle-1:free";
pub const FALLBACK_MODEL: &str = "openrouter/free";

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

/// Waits for a single OpenRouter OAuth callback request on `listener`, extracts `?code=...`,
/// sends a friendly HTML response, and closes the socket immediately.
pub fn wait_for_oauth_callback(listener: std::net::TcpListener) -> Result<String, String> {
    use std::io::{Read as _, Write as _};

    let (mut stream, _) = listener
        .accept()
        .map_err(|err| format!("OAuth callback accept failed: {err}"))?;
    let mut buf = [0u8; 4096];
    let n = stream
        .read(&mut buf)
        .map_err(|err| format!("OAuth callback read failed: {err}"))?;
    let request = String::from_utf8_lossy(&buf[..n]);
    let request_line = request.lines().next().unwrap_or("");
    let path = request_line.split_whitespace().nth(1).unwrap_or("");

    let code = path
        .split_once('?')
        .and_then(|(_, query)| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix("code="))
        })
        .map(|s| s.to_string());

    let (status, body) = if code.is_some() {
        (
            "200 OK",
            "<html><body style='font-family:sans-serif;background:#161b22;color:#e6edf3;padding:2rem;'>\
             <h2>OpenRouter connected!</h2><p>You can return to <b>ullama</b> now.</p>\
             <script>window.close();</script></body></html>",
        )
    } else {
        (
            "400 Bad Request",
            "<html><body><h2>Missing authorization code</h2></body></html>",
        )
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();

    code.ok_or_else(|| "OAuth callback did not contain a `code` parameter".to_string())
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
    let payload = KeyExchangeRequest {
        code,
        code_verifier,
        code_challenge_method: "S256",
    };
    let agent = http_agent()?;
    let response: KeyExchangeResponse = agent
        .post("https://openrouter.ai/api/v1/auth/keys")
        .set("Content-Type", "application/json")
        .send_json(payload)
        .map_err(|err| format!("OpenRouter key exchange failed: {err}"))?
        .into_json()
        .map_err(|err| format!("invalid OpenRouter key response: {err}"))?;
    Ok(response.key)
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: String,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'static str,
    models: [&'static str; 2],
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
}

pub fn edit_ulam_model(
    api_key: &str,
    current_source: &str,
    user_prompt: &str,
) -> Result<(String, String), String> {
    let system_prompt = "You are an expert in the ulam procedural 3D modeling language. \
Return ONLY the complete updated ulam source code inside a single ```ulam ... ``` fenced code block. \
Preserve `fn main(seed: int) -> Surface` and all valid helper functions.";

    let user_content = format!(
        "Current ulam script:\n```ulam\n{current_source}\n```\n\nRequested edit:\n{user_prompt}"
    );

    let payload = ChatRequest {
        model: PRIMARY_MODEL,
        models: [PRIMARY_MODEL, FALLBACK_MODEL],
        messages: vec![
            ChatMessage {
                role: "system",
                content: system_prompt.to_string(),
            },
            ChatMessage {
                role: "user",
                content: user_content,
            },
        ],
    };

    let agent = http_agent()?;
    let response: ChatResponse = agent
        .post("https://openrouter.ai/api/v1/chat/completions")
        .set("Authorization", &format!("Bearer {api_key}"))
        .set("Content-Type", "application/json")
        .set("HTTP-Referer", "https://github.com/Matthias-Fauconneau/ullama")
        .set("X-Title", "ullama")
        .send_json(payload)
        .map_err(|err| format!("OpenRouter request failed: {err}"))?
        .into_json()
        .map_err(|err| format!("invalid OpenRouter response: {err}"))?;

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

fn extract_code_block(content: &str) -> Option<String> {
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
