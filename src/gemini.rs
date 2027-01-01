use std::path::Path;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::{Deserialize, Serialize};

use crate::openrouter;

const MAX_ERROR_BODY_CHARS: usize = 300;
const API_KEY_FILENAME: &str = "gemini_key";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(45);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);

pub const PRIMARY_MODEL: &str = "gemini-4-hydrogen";
pub const FALLBACK_MODELS: [&str; 3] = [
    PRIMARY_MODEL,
    "gemini-3.8-flash",
    "gemini-flash-latest",
];

const SYSTEM_PROMPT: &str = "You are an expert in the ulam procedural 3D modeling language. \
Return ONLY the complete updated ulam source code inside a single ```ulam ... ``` fenced code block. \
Preserve `fn main(seed: int) -> Surface` and all valid helper functions.";

pub fn is_gemini_api_key(text: &str) -> bool {
    let trimmed = text.trim();
    (trimmed.starts_with("AIza") || trimmed.starts_with("AQ."))
        && trimmed.len() >= 20
        && !trimmed.contains(char::is_whitespace)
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
        .map_err(|err| format!("failed to save Gemini API key: {err}"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GenerateContentRequest {
    system_instruction: SystemInstruction,
    contents: Vec<Content>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation_config: Option<GenerationConfig>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GenerationConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_config: Option<ThinkingConfig>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ThinkingConfig {
    thinking_budget: u32,
}

fn thinking_config_for_effort(effort: Option<&str>) -> Option<GenerationConfig> {
    let budget = match effort {
        Some("high") => 8192,
        Some("medium") => 4096,
        Some("low") => 1024,
        _ => return None,
    };
    Some(GenerationConfig {
        thinking_config: Some(ThinkingConfig {
            thinking_budget: budget,
        }),
    })
}

#[derive(Serialize)]
struct SystemInstruction {
    parts: Vec<TextPart>,
}

#[derive(Serialize)]
struct TextPart {
    text: String,
}

#[derive(Serialize)]
struct Content {
    role: &'static str,
    parts: Vec<Part>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Part {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inline_data: Option<InlineData>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InlineData {
    mime_type: String,
    data: String,
}

#[derive(Deserialize)]
struct GenerateContentResponse {
    candidates: Option<Vec<Candidate>>,
}

#[derive(Deserialize)]
struct Candidate {
    content: Option<CandidateContent>,
}

#[derive(Deserialize)]
struct CandidateContent {
    parts: Option<Vec<ResponsePart>>,
}

#[derive(Deserialize)]
struct ResponsePart {
    text: Option<String>,
}

pub fn edit_ulam_model(
    api_key: &str,
    current_source: &str,
    user_prompt: &str,
) -> Result<(String, String), String> {
    let user_content = format!(
        "Current ulam script:\n```ulam\n{current_source}\n```\n\nRequested edit:\n{user_prompt}"
    );
    let payload = GenerateContentRequest {
        system_instruction: SystemInstruction {
            parts: vec![TextPart {
                text: SYSTEM_PROMPT.to_string(),
            }],
        },
        contents: vec![Content {
            role: "user",
            parts: vec![Part {
                text: Some(user_content),
                inline_data: None,
            }],
        }],
        generation_config: None,
    };
    send_with_fallback(
        "https://generativelanguage.googleapis.com/v1beta/models",
        api_key,
        &payload,
    )
}

pub fn edit_ulam_model_with_image(
    api_key: &str,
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
    let payload = GenerateContentRequest {
        system_instruction: SystemInstruction {
            parts: vec![TextPart {
                text: SYSTEM_PROMPT.to_string(),
            }],
        },
        contents: vec![Content {
            role: "user",
            parts: vec![
                Part {
                    text: Some(prompt_text),
                    inline_data: None,
                },
                Part {
                    text: None,
                    inline_data: Some(InlineData {
                        mime_type: "image/jpeg".to_string(),
                        data: encoded_image,
                    }),
                },
            ],
        }],
        generation_config: None,
    };
    send_with_fallback(
        "https://generativelanguage.googleapis.com/v1beta/models",
        api_key,
        &payload,
    )
}

fn send_with_fallback(
    base_url: &str,
    api_key: &str,
    payload: &GenerateContentRequest,
) -> Result<(String, String), String> {
    let mut last_error = String::new();
    for model in FALLBACK_MODELS {
        let endpoint = format!("{base_url}/{model}:generateContent");
        match send_generate_content(&endpoint, api_key, payload) {
            Ok(code) => return Ok((code, model.to_string())),
            Err((retryable, err)) => {
                log::warn!("Gemini model {model} failed (retryable={retryable}): {err}");
                last_error = err;
                if !retryable {
                    return Err(last_error);
                }
            }
        }
    }
    Err(last_error)
}

pub fn send_messages(
    api_key: &str,
    messages: &[crate::harness::HarnessMessage],
) -> Result<(String, String), String> {
    send_messages_with_status(api_key, messages, |_| {})
}

pub fn send_messages_with_status(
    api_key: &str,
    messages: &[crate::harness::HarnessMessage],
    on_status: impl FnMut(String),
) -> Result<(String, String), String> {
    send_messages_with_options(api_key, messages, None, on_status)
}

pub fn send_messages_with_options(
    api_key: &str,
    messages: &[crate::harness::HarnessMessage],
    reasoning_effort: Option<&str>,
    mut on_status: impl FnMut(String),
) -> Result<(String, String), String> {
    let mut system_text = String::new();
    let mut contents = Vec::new();

    for message in messages {
        if message.role == "system" {
            let text = message.plain_text();
            if !text.is_empty() {
                if !system_text.is_empty() {
                    system_text.push_str("\n\n");
                }
                system_text.push_str(&text);
            }
            continue;
        }
        let role = if message.role == "assistant" {
            "model"
        } else {
            "user"
        };
        let mut parts = Vec::new();
        for part in &message.parts {
            match part {
                crate::harness::HarnessPart::Text(text) => {
                    parts.push(Part {
                        text: Some(text.clone()),
                        inline_data: None,
                    });
                }
                crate::harness::HarnessPart::ImageDataUrl {
                    mime_type,
                    base64_data,
                } => {
                    parts.push(Part {
                        text: None,
                        inline_data: Some(InlineData {
                            mime_type: mime_type.clone(),
                            data: base64_data.clone(),
                        }),
                    });
                }
            }
        }
        if !parts.is_empty() {
            contents.push(Content { role, parts });
        }
    }

    if system_text.is_empty() {
        system_text = SYSTEM_PROMPT.to_string();
    }

    let payload = GenerateContentRequest {
        system_instruction: SystemInstruction {
            parts: vec![TextPart { text: system_text }],
        },
        contents,
        generation_config: thinking_config_for_effort(reasoning_effort),
    };
    let base_url = "https://generativelanguage.googleapis.com/v1beta/models";
    let mut last_error = String::new();
    for (index, model) in FALLBACK_MODELS.iter().enumerate() {
        on_status(if index == 0 {
            format!("Asking {model}...")
        } else {
            format!("Retrying with {model}...")
        });
        let endpoint = format!("{base_url}/{model}:generateContent");
        let started_at = Instant::now();
        log::info!("Gemini request start model={model} messages={}", payload.contents.len());
        match send_generate_content_raw(&endpoint, api_key, &payload) {
            Ok(text) => {
                log::info!(
                    "Gemini request ok model={model} elapsed_ms={} out_chars={}",
                    started_at.elapsed().as_millis(),
                    text.len()
                );
                return Ok((text, (*model).to_string()));
            }
            Err((retryable, err)) => {
                log::warn!(
                    "Gemini model {model} failed elapsed_ms={} (retryable={retryable}): {err}",
                    started_at.elapsed().as_millis()
                );
                last_error = err;
                if !retryable {
                    return Err(last_error);
                }
            }
        }
    }
    Err(last_error)
}

fn send_generate_content(
    endpoint: &str,
    api_key: &str,
    payload: &GenerateContentRequest,
) -> Result<String, (bool, String)> {
    let text = send_generate_content_raw(endpoint, api_key, payload)?;
    openrouter::extract_code_block(&text)
        .ok_or_else(|| (false, "Gemini response did not contain a code block".to_string()))
}

fn send_generate_content_raw(
    endpoint: &str,
    api_key: &str,
    payload: &GenerateContentRequest,
) -> Result<String, (bool, String)> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout_read(READ_TIMEOUT)
        .timeout_write(WRITE_TIMEOUT)
        .build();
    let response = match agent
        .post(endpoint)
        .set("x-goog-api-key", api_key)
        .set("Content-Type", "application/json")
        .send_json(payload)
    {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let raw_body = response.into_string().unwrap_or_default();
            let summary = truncate_for_display(&raw_body, MAX_ERROR_BODY_CHARS);
            let message = if summary.is_empty() {
                format!("Gemini request failed: HTTP {status}")
            } else {
                format!("Gemini request failed: HTTP {status}: {summary}")
            };
            log::error!("{message}");
            let retryable = matches!(status, 404 | 408 | 429 | 500 | 502 | 503 | 504);
            return Err((retryable, message));
        }
        Err(ureq::Error::Transport(transport)) => {
            let message = format!(
                "Gemini request failed: transport {:?}: {transport}",
                transport.kind()
            );
            log::error!("{message}");
            // Retry next fallback model on timeout / transient transport failure.
            return Err((true, message));
        }
    };

    let parsed: GenerateContentResponse = response.into_json().map_err(|err| {
        let message = format!("invalid Gemini response: {err}");
        log::error!("{message}");
        (false, message)
    })?;

    let text = parsed
        .candidates
        .and_then(|candidates| candidates.into_iter().next())
        .and_then(|candidate| candidate.content)
        .and_then(|content| content.parts)
        .map(|parts| {
            parts
                .into_iter()
                .filter_map(|part| part.text)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();

    Ok(text)
}

fn truncate_for_display(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    format!("{prefix}...")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    fn spawn_mock_gemini_server(
        status: &str,
        body: &str,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gemini server");
        let address = listener.local_addr().expect("mock gemini address");
        let status = status.to_string();
        let body = body.to_string();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept gemini request");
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
        (format!("http://{address}"), handle)
    }

    #[test]
    fn is_gemini_api_key_validates_prefix_and_length() {
        assert!(is_gemini_api_key("AIzaSyDummyKeyValue1234567890"));
        assert!(is_gemini_api_key("AQ.DummyKeyValue1234567890abcd"));
        assert!(!is_gemini_api_key("sk-or-v1-12345678901234567890"));
        assert!(!is_gemini_api_key("AIza short"));
        assert!(!is_gemini_api_key("AQ.short"));
    }

    #[test]
    fn send_generate_content_sends_api_key_header_and_extracts_code_block() {
        let response_json = r#"{
            "candidates": [{
                "content": {
                    "parts": [{"text": "Here you go:\n```ulam\nfn main(seed: int) -> Surface { cube() }\n```"}]
                }
            }]
        }"#;
        let (base_url, server) = spawn_mock_gemini_server("200 OK", response_json);
        let endpoint = format!("{base_url}/{PRIMARY_MODEL}:generateContent");
        let payload = GenerateContentRequest {
            generation_config: None,
            system_instruction: SystemInstruction {
                parts: vec![TextPart {
                    text: "system".to_string(),
                }],
            },
            contents: vec![Content {
                role: "user",
                parts: vec![
                    Part {
                        text: Some("make a cube".to_string()),
                        inline_data: None,
                    },
                    Part {
                        text: None,
                        inline_data: Some(InlineData {
                            mime_type: "image/jpeg".to_string(),
                            data: BASE64_STANDARD.encode([0xFFu8, 0xD8, 0xFF, 0xE0]),
                        }),
                    },
                ],
            }],
        };

        let code = send_generate_content(&endpoint, "AIzaSyTestKey1234567890", &payload)
            .expect("gemini response should parse");
        let raw_request = server.join().expect("server thread");

        assert_eq!(code, "fn main(seed: int) -> Surface { cube() }\n");
        let lower_request = raw_request.to_ascii_lowercase();
        assert!(lower_request.contains("x-goog-api-key: aiza"));
        assert!(raw_request.contains("\"inlineData\""));
        assert!(raw_request.contains("\"mimeType\":\"image/jpeg\""));
    }
}
