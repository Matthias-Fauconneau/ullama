use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::bundled_examples::BUNDLED_EXAMPLES;

/// Subdirectory of the data directory holding trashed models (hidden from the picker).
pub const TRASH_DIR_NAME: &str = "trash";

pub const MAX_HARNESS_STEPS: usize = 8;
pub const HARNESS_STEP_OPTIONS: [usize; 4] = [4, 6, 8, 12];
const MAX_HARNESS_STEPS_FILE: &str = "max_harness_steps.txt";

pub fn load_max_harness_steps(data_dir: &Path) -> usize {
    let raw = std::fs::read_to_string(data_dir.join(MAX_HARNESS_STEPS_FILE)).ok();
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value >= 1 && *value <= 32)
        .unwrap_or(MAX_HARNESS_STEPS)
}

pub fn save_max_harness_steps(data_dir: &Path, steps: usize) -> Result<(), String> {
    let clamped = steps.clamp(1, 32);
    std::fs::write(
        data_dir.join(MAX_HARNESS_STEPS_FILE),
        format!("{clamped}\n"),
    )
    .map_err(|err| format!("failed to save max_harness_steps: {err}"))
}

pub fn next_harness_step_option(current: usize) -> usize {
    let index = HARNESS_STEP_OPTIONS
        .iter()
        .position(|value| *value == current)
        .unwrap_or(0);
    HARNESS_STEP_OPTIONS[(index + 1) % HARNESS_STEP_OPTIONS.len()]
}
pub const MAX_HISTORY_MESSAGES: usize = 32;
pub const MAX_READ_LINES: usize = 250;
pub const MAX_GREP_MATCHES: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HarnessPart {
    Text(String),
    ImageDataUrl {
        mime_type: String,
        base64_data: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessMessage {
    pub role: &'static str,
    pub parts: Vec<HarnessPart>,
}

impl HarnessMessage {
    pub fn text(role: &'static str, text: impl Into<String>) -> Self {
        Self {
            role,
            parts: vec![HarnessPart::Text(text.into())],
        }
    }

    pub fn text_and_image(
        role: &'static str,
        text: impl Into<String>,
        mime_type: impl Into<String>,
        base64_data: impl Into<String>,
    ) -> Self {
        Self {
            role,
            parts: vec![
                HarnessPart::Text(text.into()),
                HarnessPart::ImageDataUrl {
                    mime_type: mime_type.into(),
                    base64_data: base64_data.into(),
                },
            ],
        }
    }

    pub fn plain_text(&self) -> String {
        let mut combined = String::new();
        for part in &self.parts {
            if let HarnessPart::Text(text) = part {
                if !combined.is_empty() {
                    combined.push('\n');
                }
                combined.push_str(text);
            }
        }
        combined
    }

    pub fn to_openai_json(&self) -> serde_json::Value {
        if self.parts.len() == 1
            && let HarnessPart::Text(text) = &self.parts[0]
        {
            return serde_json::json!({
                "role": self.role,
                "content": text,
            });
        }

        let content_parts: Vec<serde_json::Value> = self
            .parts
            .iter()
            .map(|part| match part {
                HarnessPart::Text(text) => serde_json::json!({
                    "type": "text",
                    "text": text,
                }),
                HarnessPart::ImageDataUrl {
                    mime_type,
                    base64_data,
                } => serde_json::json!({
                    "type": "image_url",
                    "image_url": {
                        "url": format!("data:{mime_type};base64,{base64_data}"),
                    },
                }),
            })
            .collect();

        serde_json::json!({
            "role": self.role,
            "content": content_parts,
        })
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct CapturedViewImage {
    pub mime_type: String,
    pub base64_data: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DocDetailLevel {
    Index,
    #[default]
    Signatures,
    Full,
}

impl DocDetailLevel {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "index" | "names" => Some(Self::Index),
            "sig" | "signature" | "signatures" => Some(Self::Signatures),
            "full" | "doc" | "docs" => Some(Self::Full),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogDetailLevel {
    Errors,
    #[default]
    Summary,
    Full,
}

impl LogDetailLevel {
    pub fn next(self) -> Self {
        match self {
            Self::Errors => Self::Summary,
            Self::Summary => Self::Full,
            Self::Full => Self::Errors,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HarnessCommand {
    WriteUlamFull(String),
    PatchUlam { search: String, replace: String },
    PatchDependency {
        file_name: String,
        search: String,
        replace: String,
    },
    WriteTodo(String),
    ListExamples,
    Help {
        target: String,
        detail: DocDetailLevel,
    },
    ReadFile {
        name: String,
        start_line: Option<usize>,
        end_line: Option<usize>,
    },
    Grep {
        pattern: String,
        file_name: Option<String>,
    },
    View,
}

#[derive(Clone, Debug)]
pub enum HarnessEvent {
    Status(String),
    ScriptWritten(String),
    DependencyWritten {
        path: PathBuf,
        name: String,
        content: String,
    },
    TodoWritten { path: PathBuf, content: String },
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Converts a message list into replay-safe JSON (keeps full text, replaces
/// base64 image blobs with metadata so logs stay compact and inspectable).
pub fn messages_to_replay_json(messages: &[HarnessMessage]) -> serde_json::Value {
    let serialized: Vec<serde_json::Value> = messages
        .iter()
        .map(|message| {
            let parts: Vec<serde_json::Value> = message
                .parts
                .iter()
                .map(|part| match part {
                    HarnessPart::Text(text) => serde_json::json!({
                        "type": "text",
                        "text": text,
                    }),
                    HarnessPart::ImageDataUrl {
                        mime_type,
                        base64_data,
                    } => serde_json::json!({
                        "type": "image",
                        "mime_type": mime_type,
                        "base64_len": base64_data.len(),
                    }),
                })
                .collect();
            serde_json::json!({
                "role": message.role,
                "parts": parts,
            })
        })
        .collect();
    serde_json::Value::Array(serialized)
}

/// Append-only JSONL logger for replaying full harness turns and benchmarking latency.
pub struct ReplayLogger {
    path: PathBuf,
    turn_id: String,
}

impl ReplayLogger {
    pub fn open(log_directory: &Path, script_path: &Path) -> Self {
        let timestamp_ms = now_unix_ms();
        let stem = script_path
            .file_stem()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "model".to_string());
        let turn_id = format!("{timestamp_ms}-{stem}");
        let path = log_directory.join("harness_replay.jsonl");
        let _ = std::fs::create_dir_all(log_directory);
        Self { path, turn_id }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn record(&self, mut entry: serde_json::Value) {
        if let Some(object) = entry.as_object_mut() {
            object
                .entry("timestamp_ms".to_string())
                .or_insert_with(|| serde_json::json!(now_unix_ms()));
            object
                .entry("turn_id".to_string())
                .or_insert_with(|| serde_json::json!(self.turn_id));
        }
        let Ok(line) = serde_json::to_string(&entry) else {
            return;
        };
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
}

pub struct TimedCallResult {
    pub ok: bool,
    pub latency_ms: u64,
}

pub fn measure_duration<T>(action: impl FnOnce() -> T) -> (T, u64) {
    let start = Instant::now();
    let result = action();
    let latency_ms = start.elapsed().as_millis() as u64;
    (result, latency_ms)
}

/// Formats a Unix millisecond timestamp as `HH:MM:SS` if on the same UTC day as `now_ms`,
/// otherwise `YYYY-MM-DD HH:MM`.
pub fn format_timestamp_label(timestamp_ms: u64, now_ms: u64) -> String {
    if timestamp_ms == 0 {
        return String::new();
    }
    let total_secs = timestamp_ms / 1000;
    let now_secs = now_ms / 1000;
    let days = (total_secs / 86_400) as i64;
    let now_days = (now_secs / 86_400) as i64;
    let secs_of_day = total_secs % 86_400;
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let _second = secs_of_day % 60;
    if days == now_days {
        format!("{hour:02}:{minute:02}")
    } else {
        let (year, month, day) = civil_from_days(days);
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
    }
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = y + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

/// Estimates typical single-round LLM latency in milliseconds using recent replay entries,
/// reasoning effort, and approximate context length.
pub fn estimate_round_latency_ms(
    jsonl: &str,
    model_hint: &str,
    reasoning_effort: Option<&str>,
    context_chars: usize,
) -> u64 {
    let mut matching_samples = Vec::new();
    let mut all_samples = Vec::new();
    let hint_lower = model_hint.to_ascii_lowercase();
    for line in jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        if entry.get("event").and_then(|v| v.as_str()) != Some("model_response") {
            continue;
        }
        if entry.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            continue;
        }
        let Some(latency_ms) = entry.get("latency_ms").and_then(|v| v.as_u64()) else {
            continue;
        };
        if latency_ms < 200 || latency_ms > 180_000 {
            continue;
        }
        all_samples.push(latency_ms);
        let provider = entry
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let model = entry
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !hint_lower.is_empty()
            && (provider.contains(&hint_lower) || model.contains(&hint_lower))
        {
            matching_samples.push(latency_ms);
        }
    }

    let pool = if matching_samples.len() >= 2 {
        matching_samples
    } else {
        all_samples
    };

    let base_ms = if pool.is_empty() {
        8_000u64
    } else {
        let mut recent: Vec<u64> = pool.into_iter().rev().take(12).collect();
        recent.sort_unstable();
        recent[recent.len() / 2]
    };

    let effort_multiplier = match reasoning_effort {
        Some("high") => 1.8,
        Some("medium") => 1.25,
        _ => 1.0,
    };
    let context_extra_ms = (context_chars.saturating_sub(12_000) / 8_000) as u64 * 750;
    let estimated = (base_ms as f64 * effort_multiplier) as u64 + context_extra_ms;
    estimated.clamp(1_500, 120_000)
}

/// Formats replay log entries for `model_stem` at the requested `LogDetailLevel`, newest turn first.
pub fn format_model_log_for_viewer(
    jsonl: &str,
    model_stem: &str,
    detail: LogDetailLevel,
    max_entries: usize,
) -> String {
    match detail {
        LogDetailLevel::Errors => format_model_errors_for_viewer(jsonl, model_stem, max_entries),
        LogDetailLevel::Summary => {
            format_model_conversation_with_detail(jsonl, model_stem, false, max_entries)
        }
        LogDetailLevel::Full => {
            format_model_conversation_with_detail(jsonl, model_stem, true, max_entries)
        }
    }
}

fn format_model_conversation_with_detail(
    jsonl: &str,
    model_stem: &str,
    include_full_details: bool,
    max_entries: usize,
) -> String {
    let suffix = format!("-{model_stem}");
    let filtered_lines: Vec<&str> = jsonl
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return false;
            }
            let Ok(entry) = serde_json::from_str::<serde_json::Value>(trimmed) else {
                return false;
            };
            entry
                .get("turn_id")
                .and_then(|value| value.as_str())
                .is_some_and(|turn_id| turn_id.ends_with(&suffix))
        })
        .collect();
    if filtered_lines.is_empty() {
        return String::new();
    }
    format_replay_log_with_detail(&filtered_lines.join("\n"), include_full_details, max_entries)
}

/// Formats `harness_replay.jsonl` into a concise, human-readable latency and replay view,
/// grouping entries newest-turn-first so the latest run appears at the top of the overlay.
/// Filters replay log JSONL entries to the full conversation for `model_stem`,
/// including turn durations and per-step latencies, newest turn first.
pub fn format_model_conversation_for_viewer(
    jsonl: &str,
    model_stem: &str,
    max_entries: usize,
) -> String {
    format_model_conversation_with_detail(jsonl, model_stem, true, max_entries)
}

/// Filters replay log JSONL entries to errors relevant to `model_stem`, newest first.
pub fn format_model_errors_for_viewer(jsonl: &str, model_stem: &str, max_entries: usize) -> String {
    let suffix = format!("-{model_stem}");
    let mut entries: Vec<serde_json::Value> = jsonl
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str::<serde_json::Value>(trimmed).ok()
            }
        })
        .filter(|entry| {
            let turn_id = entry
                .get("turn_id")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            if !turn_id.ends_with(&suffix) {
                return false;
            }
            let has_error_text = entry
                .get("error")
                .and_then(|value| value.as_str())
                .is_some_and(|err| !err.trim().is_empty());
            let failed_flag = entry
                .get("ok")
                .and_then(|value| value.as_bool())
                .is_some_and(|ok| !ok)
                || entry
                    .get("compile_ok")
                    .and_then(|value| value.as_bool())
                    .is_some_and(|ok| !ok);
            has_error_text || failed_flag
        })
        .collect();

    if entries.is_empty() {
        return String::new();
    }
    if entries.len() > max_entries {
        let keep_from = entries.len() - max_entries;
        entries.drain(0..keep_from);
    }

    let now_ms = now_unix_ms();
    let mut lines = Vec::new();
    let mut last_turn_id = String::new();
    for entry in entries.into_iter().rev() {
        let turn_id = entry
            .get("turn_id")
            .and_then(|value| value.as_str())
            .unwrap_or("unknown");
        let ts_ms = entry
            .get("timestamp_ms")
            .and_then(|value| value.as_u64())
            .unwrap_or(0);
        let ts_label = format_timestamp_label(ts_ms, now_ms);
        let ts_prefix = if ts_label.is_empty() {
            String::new()
        } else {
            format!("[{ts_label}] ")
        };
        if turn_id != last_turn_id {
            if !lines.is_empty() {
                lines.push(String::new());
            }
            let turn_header = if ts_label.is_empty() {
                format!("--- Error ({turn_id}) ---")
            } else {
                format!("--- {ts_label} ---")
            };
            lines.push(turn_header);
            last_turn_id = turn_id.to_string();
        }
        let event = entry
            .get("event")
            .and_then(|value| value.as_str())
            .unwrap_or("event");
        let err = entry
            .get("error")
            .and_then(|value| value.as_str())
            .unwrap_or("failed");
        lines.push(format!("{ts_prefix}{event}: {err}"));
    }
    lines.join("\n")
}

pub fn format_replay_log_for_viewer(jsonl: &str, max_entries: usize) -> String {
    format_replay_log_with_detail(jsonl, true, max_entries)
}

fn format_replay_log_with_detail(
    jsonl: &str,
    include_full_details: bool,
    max_entries: usize,
) -> String {
    let mut entries: Vec<serde_json::Value> = jsonl
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str::<serde_json::Value>(trimmed).ok()
            }
        })
        .collect();

    if entries.is_empty() {
        return "// No harness replay entries yet.\n// Send a prompt to record latency and model steps."
            .to_string();
    }

    if entries.len() > max_entries {
        let keep_from = entries.len() - max_entries;
        entries.drain(0..keep_from);
    }

    let now_ms = now_unix_ms();
    let mut output_lines = Vec::new();
    let mut last_turn_id = String::new();
    for entry in entries.into_iter().rev() {
        let turn_id = entry
            .get("turn_id")
            .and_then(|value| value.as_str())
            .unwrap_or("unknown");
        let ts_ms = entry
            .get("timestamp_ms")
            .and_then(|value| value.as_u64())
            .unwrap_or(0);
        let ts_label = format_timestamp_label(ts_ms, now_ms);
        let ts_prefix = if ts_label.is_empty() {
            String::new()
        } else {
            format!("[{ts_label}] ")
        };
        if turn_id != last_turn_id {
            if !output_lines.is_empty() {
                output_lines.push(String::new());
            }
            let turn_header = if include_full_details {
                format!("=== TURN {turn_id} ===")
            } else if !ts_label.is_empty() {
                format!("--- {ts_label} ---")
            } else {
                "--- Run ---".to_string()
            };
            output_lines.push(turn_header);
            last_turn_id = turn_id.to_string();
        }

        let event = entry
            .get("event")
            .and_then(|value| value.as_str())
            .unwrap_or("event");
        match event {
            "turn_start" => {
                let prompt = entry
                    .get("prompt")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                let has_image = entry
                    .get("has_image")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let img_tag = if has_image { " (+photo)" } else { "" };
                output_lines.push(format!(
                    "{ts_prefix}Prompt{img_tag}: {}",
                    truncate_preview(prompt, if include_full_details { 240 } else { 120 })
                ));
            }
            "turn_end" => {
                let ok = entry
                    .get("ok")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let total_ms = entry
                    .get("total_latency_ms")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                let steps = entry
                    .get("steps")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                let model = entry
                    .get("last_model")
                    .and_then(|value| value.as_str())
                    .unwrap_or("-");
                let status_label = if ok { "Done" } else { "Failed" };
                let total_secs = total_ms as f64 / 1000.0;
                if include_full_details {
                    output_lines.push(format!(
                        "{ts_prefix}{status_label} in {total_secs:.1}s ({steps} rounds, {model})"
                    ));
                } else {
                    output_lines.push(format!(
                        "{ts_prefix}{status_label} in {total_secs:.1}s ({steps} rounds)"
                    ));
                }
                if let Some(error) = entry.get("error").and_then(|value| value.as_str()) {
                    output_lines.push(format!(
                        "  Error: {}",
                        truncate_preview(error, if include_full_details { 400 } else { 160 })
                    ));
                }
            }
            "model_request" => {
                if !include_full_details {
                    continue;
                }
                let step = entry
                    .get("step")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                let provider = entry
                    .get("provider")
                    .and_then(|value| value.as_str())
                    .unwrap_or("-");
                let count = entry
                    .get("message_count")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                output_lines.push(format!("{ts_prefix}Request #{step} -> {provider} ({count} msgs)"));
            }
            "model_response" => {
                let step = entry
                    .get("step")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                let provider = entry
                    .get("provider")
                    .and_then(|value| value.as_str())
                    .unwrap_or("-");
                let latency_ms = entry
                    .get("latency_ms")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                let latency_secs = latency_ms as f64 / 1000.0;
                let ok = entry
                    .get("ok")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                if ok {
                    let model = entry
                        .get("model")
                        .and_then(|value| value.as_str())
                        .unwrap_or("-");
                    let chars = entry
                        .get("output_chars")
                        .and_then(|value| value.as_u64())
                        .unwrap_or(0);
                    let cache_summary = if include_full_details {
                        entry
                            .get("usage")
                            .and_then(|usage| usage.as_object())
                            .map(|usage| {
                                let mut parts = Vec::new();
                                let cached = usage
                                    .get("cached_tokens")
                                    .or_else(|| usage.get("cache_n"))
                                    .and_then(|value| value.as_u64());
                                let prompt_tokens = usage
                                    .get("prompt_tokens")
                                    .and_then(|value| value.as_u64());
                                match (cached, prompt_tokens) {
                                    (Some(c), Some(p)) => parts.push(format!("cache={c}/{p}")),
                                    (Some(c), None) => parts.push(format!("cache={c}")),
                                    (None, Some(p)) => parts.push(format!("prompt={p}")),
                                    (None, None) => {}
                                }
                                if let Some(ttft) = usage
                                    .get("time_to_first_token")
                                    .and_then(|value| value.as_f64())
                                {
                                    parts.push(format!("ttft={ttft:.2}s"));
                                }
                                if let Some(tps) = usage
                                    .get("tokens_per_second")
                                    .and_then(|value| value.as_f64())
                                {
                                    parts.push(format!("tps={tps:.1}"));
                                }
                                if let Some(reasoning) = usage
                                    .get("reasoning_tokens")
                                    .and_then(|value| value.as_u64())
                                    .filter(|count| *count > 0)
                                {
                                    parts.push(format!("reason={reasoning}"));
                                }
                                if parts.is_empty() {
                                    String::new()
                                } else {
                                    format!(" {}", parts.join(" "))
                                }
                            })
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    if include_full_details {
                        output_lines.push(format!(
                            "{ts_prefix}Round #{step} {provider} ({model}) {latency_secs:.1}s {chars}c{cache_summary}"
                        ));
                        if let Some(content) = entry.get("content").and_then(|value| value.as_str())
                        {
                            output_lines.push(format!("  {}", truncate_preview(content, 200)));
                        }
                    } else {
                        output_lines.push(format!(
                            "{ts_prefix}Round #{step}: {latency_secs:.1}s ({provider})"
                        ));
                    }
                } else {
                    let error = entry
                        .get("error")
                        .and_then(|value| value.as_str())
                        .unwrap_or("error");
                    output_lines.push(format!(
                        "[res #{step} FAIL] {provider} {latency_ms}ms: {}",
                        truncate_preview(error, 140)
                    ));
                }
            }
            "script_written" => {
                let compile_ok = entry
                    .get("compile_ok")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let compile_ms = entry
                    .get("compile_latency_ms")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                let chars = entry
                    .get("source_chars")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                output_lines.push(format!(
                    "[write] {chars}c jit_ok={compile_ok} jit={compile_ms}ms"
                ));
                if let Some(error) = entry.get("error").and_then(|value| value.as_str()) {
                    output_lines.push(format!("  err: {}", truncate_preview(error, 140)));
                }
            }
            "jit_compile" => {
                let ok = entry
                    .get("ok")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let latency_ms = entry
                    .get("latency_ms")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                output_lines.push(format!("[jit] ok={ok} {latency_ms}ms"));
            }
            "view_rendered" => {
                let ok = entry
                    .get("ok")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let latency_ms = entry
                    .get("latency_ms")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                let b64_len = entry
                    .get("base64_len")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                output_lines.push(format!("[view] ok={ok} {latency_ms}ms b64={b64_len}"));
            }
            "todo_written" => {
                let ok = entry
                    .get("ok")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let chars = entry
                    .get("chars")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(0);
                output_lines.push(format!("[todo] ok={ok} {chars}c"));
            }
            other => {
                output_lines.push(format!("[{other}] {}", truncate_preview(&entry.to_string(), 140)));
            }
        }
    }

    output_lines.join("\n")
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let single_line = text.replace('\r', " ").replace('\n', " ");
    let trimmed = single_line.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let prefix: String = trimmed.chars().take(max_chars).collect();
        format!("{prefix}...")
    }
}

/// Returns `true` if `source` defines a top-level `fn main` function (ignoring `//` comments).
pub fn has_main_function(source: &str) -> bool {
    for raw_line in source.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim_start();
        let Some(after_fn) = line.strip_prefix("fn") else {
            continue;
        };
        if !after_fn.starts_with(char::is_whitespace) {
            continue;
        }
        let after_ws = after_fn.trim_start();
        if let Some(after_main) = after_ws.strip_prefix("main") {
            let is_boundary = after_main.is_empty()
                || after_main.starts_with('(')
                || after_main.starts_with(char::is_whitespace);
            if is_boundary {
                return true;
            }
        }
    }
    false
}

pub fn parse_shebang_dependencies(source: &str) -> Vec<String> {
    let Some(first_line) = source.lines().next() else {
        return Vec::new();
    };
    let Some(rest) = first_line.strip_prefix("#!") else {
        return Vec::new();
    };
    let mut tokens = rest.trim().split_whitespace();
    let Some(first) = tokens.next() else {
        return Vec::new();
    };
    let after_env = if Path::new(first)
        .file_name()
        .is_some_and(|name| name == "env")
    {
        let Some(next) = tokens.next() else {
            return Vec::new();
        };
        if next == "-S" {
            let Some(command) = tokens.next() else {
                return Vec::new();
            };
            command
        } else {
            next
        }
    } else {
        first
    };
    if !Path::new(after_env)
        .file_name()
        .is_some_and(|name| name == "ulam")
    {
        return Vec::new();
    }
    tokens
        .filter_map(|token| {
            Path::new(token)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect()
}

pub fn find_existing_todo_path(script_path: &Path) -> Option<PathBuf> {
    let stem = script_path.file_stem()?.to_string_lossy();
    let parent = script_path.parent()?;

    let per_file_path = parent.join(format!("{stem}.TODO.md"));
    if per_file_path.is_file() {
        return Some(per_file_path);
    }

    let directory_path = parent.join("TODO.md");
    if directory_path.is_file() {
        return Some(directory_path);
    }

    None
}

pub fn target_todo_path(script_path: &Path) -> PathBuf {
    if let Some(existing) = find_existing_todo_path(script_path) {
        return existing;
    }
    let stem = script_path
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "model".to_string());
    let parent = script_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join(format!("{stem}.TODO.md"))
}

pub fn read_associated_todo(script_path: &Path) -> Option<(PathBuf, String)> {
    let path = find_existing_todo_path(script_path)?;
    let content = std::fs::read_to_string(&path).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some((path, content))
    }
}

pub struct ExampleLibrary {
    script_directory: Option<PathBuf>,
    overrides: std::collections::BTreeMap<String, String>,
}

impl ExampleLibrary {
    pub fn new(script_directory: Option<PathBuf>) -> Self {
        Self {
            script_directory,
            overrides: std::collections::BTreeMap::new(),
        }
    }

    pub fn with_source_override(&self, name: impl Into<String>, source: String) -> Self {
        let mut overrides = self.overrides.clone();
        let sanitized = Path::new(name.into().trim())
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !sanitized.is_empty() {
            overrides.insert(sanitized, source);
        }
        Self {
            script_directory: self.script_directory.clone(),
            overrides,
        }
    }

    pub fn script_directory(&self) -> Option<&Path> {
        self.script_directory.as_deref()
    }

    pub fn list_bundled_names(&self) -> Vec<String> {
        let mut names: Vec<String> = BUNDLED_EXAMPLES
            .iter()
            .map(|(name, _content)| (*name).to_string())
            .collect();
        let mut seen: BTreeSet<String> = names.iter().cloned().collect();
        if let Some(directory) = &self.script_directory {
            let relay_directory = crate::relay_examples::relay_examples_dir(directory);
            if let Ok(entries) = std::fs::read_dir(&relay_directory) {
                let mut relay_names = Vec::new();
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file()
                        && let Some(extension) = path.extension()
                        && extension == "ulam"
                        && let Some(file_name) = path.file_name()
                    {
                        let name = file_name.to_string_lossy().into_owned();
                        if seen.insert(name.clone()) {
                            relay_names.push(name);
                        }
                    }
                }
                relay_names.sort();
                names.extend(relay_names);
            }
        }
        names
    }

    pub fn list_local_names(&self) -> Vec<String> {
        let bundled: BTreeSet<String> = self.list_bundled_names().into_iter().collect();
        let mut local_entries: Vec<(std::time::SystemTime, String)> = Vec::new();
        if let Some(directory) = &self.script_directory
            && let Ok(entries) = std::fs::read_dir(directory)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && let Some(extension) = path.extension()
                    && extension == "ulam"
                    && let Some(file_name) = path.file_name()
                {
                    let name = file_name.to_string_lossy().into_owned();
                    if bundled.contains(name.as_str()) {
                        continue;
                    }
                    let modified_time = std::fs::metadata(&path)
                        .and_then(|metadata| metadata.modified())
                        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                    local_entries.push((modified_time, name));
                }
            }
        }
        local_entries.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        local_entries.into_iter().map(|(_time, name)| name).collect()
    }

    pub fn list_names(&self) -> Vec<String> {
        let mut names = self.list_bundled_names();
        names.extend(self.list_local_names());
        names
    }

    /// Lists local and bundled `.ulam` models that define a `main` entry point.
    pub fn list_runnable_names(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut runnable = Vec::new();
        let trash_directory = self.script_directory.as_ref().map(|directory| directory.join(TRASH_DIR_NAME));
        for name in self.list_local_names().into_iter().chain(self.list_bundled_names()) {
            if !seen.insert(name.clone()) {
                continue;
            }
            // Models moved to `trash/` are hidden from the picker (restore by moving them out).
            if trash_directory.as_ref().is_some_and(|trash| trash.join(&name).exists()) {
                continue;
            }
            if let Some((_resolved, source)) = self.load_source(&name)
                && has_main_function(&source)
            {
                runnable.push(name);
            }
        }
        runnable
    }

    /// Maps each reusable part model (runnable model imported by another runnable
    /// model) to its primary top-level assembly name so parts can be grouped/color-coded.
    pub fn list_part_assemblies(&self) -> std::collections::BTreeMap<String, String> {
        let runnable = self.list_runnable_names();
        let runnable_set: BTreeSet<&str> = runnable.iter().map(String::as_str).collect();
        let mut reverse_deps: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();

        for name in &runnable {
            let Some((resolved_name, source)) = self.load_source(name) else {
                continue;
            };
            let Ok(modules) = self.resolve_modules_in_memory(&resolved_name, &source) else {
                continue;
            };
            for (module_name, _module_source) in modules {
                if module_name != resolved_name && runnable_set.contains(module_name.as_str()) {
                    reverse_deps
                        .entry(module_name)
                        .or_default()
                        .push(resolved_name.clone());
                }
            }
        }

        // Prefer a top-level assembly (one not itself used as a part) as the group owner.
        let part_set: BTreeSet<String> = reverse_deps.keys().cloned().collect();
        let mut assemblies = std::collections::BTreeMap::new();
        for (part_name, mut users) in reverse_deps {
            users.sort();
            let owner = users
                .iter()
                .find(|user| !part_set.contains(*user))
                .cloned()
                .unwrap_or_else(|| users[0].clone());
            assemblies.insert(part_name, owner);
        }
        assemblies
    }

    /// Returns the set of runnable models that are imported as dependencies by
    /// at least one other runnable model (i.e. reusable parts / sub-assemblies).
    pub fn list_part_names(&self) -> BTreeSet<String> {
        self.list_part_assemblies().into_keys().collect()
    }

    /// Finds runnable models (other than `dependency_name` and `exclude_name`) whose
    /// transitive module dependencies include `dependency_name`.
    pub fn find_dependents(&self, dependency_name: &str, exclude_name: &str) -> Vec<String> {
        let target_dep = Path::new(dependency_name.trim())
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| dependency_name.to_string());
        let excluded = Path::new(exclude_name.trim())
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| exclude_name.to_string());

        let mut dependents = Vec::new();
        for name in self.list_runnable_names() {
            if name == target_dep || name == excluded {
                continue;
            }
            let Some((resolved_name, source)) = self.load_source(&name) else {
                continue;
            };
            if let Ok(modules) = self.resolve_modules_in_memory(&resolved_name, &source)
                && modules
                    .iter()
                    .any(|(module_name, _module_source)| module_name == &target_dep)
            {
                dependents.push(resolved_name);
            }
        }
        dependents
    }

    pub fn load_source(&self, requested_name: &str) -> Option<(String, String)> {
        let sanitized_name = Path::new(requested_name.trim())
            .file_name()?
            .to_string_lossy()
            .into_owned();

        if let Some(override_source) = self.overrides.get(&sanitized_name) {
            return Some((sanitized_name, override_source.clone()));
        }

        if let Some(directory) = &self.script_directory {
            let local_path = directory.join(&sanitized_name);
            if local_path.is_file()
                && let Ok(content) = std::fs::read_to_string(&local_path)
            {
                return Some((sanitized_name, content));
            }
            let relay_path =
                crate::relay_examples::relay_examples_dir(directory).join(&sanitized_name);
            if relay_path.is_file()
                && let Ok(content) = std::fs::read_to_string(&relay_path)
            {
                return Some((sanitized_name, content));
            }
        }

        for (bundled_name, bundled_content) in BUNDLED_EXAMPLES {
            if *bundled_name == sanitized_name {
                return Some((sanitized_name, (*bundled_content).to_string()));
            }
        }

        None
    }

    /// Resolves a script and its transitive shebang module dependencies in memory,
    /// checking the local script directory before `BUNDLED_EXAMPLES`.
    /// Dependencies are returned in topological order with `entry_name` last.
    pub fn resolve_modules_in_memory(
        &self,
        entry_name: &str,
        entry_source: &str,
    ) -> Result<Vec<(String, String)>, String> {
        let sanitized_entry = Path::new(entry_name.trim())
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| entry_name.to_string());

        let mut visiting: BTreeSet<String> = BTreeSet::new();
        let mut loaded: BTreeSet<String> = BTreeSet::new();
        let mut ordered: Vec<(String, String)> = Vec::new();

        fn visit(
            library: &ExampleLibrary,
            module_name: &str,
            module_source: &str,
            visiting: &mut BTreeSet<String>,
            loaded: &mut BTreeSet<String>,
            ordered: &mut Vec<(String, String)>,
        ) -> Result<(), String> {
            if loaded.contains(module_name) || visiting.contains(module_name) {
                return Ok(());
            }
            visiting.insert(module_name.to_string());

            for dependency_name in parse_shebang_dependencies(module_source) {
                if loaded.contains(&dependency_name) || visiting.contains(&dependency_name) {
                    continue;
                }
                let Some((resolved_name, dependency_source)) = library.load_source(&dependency_name)
                else {
                    return Err(format!("missing module dependency: {dependency_name}"));
                };
                visit(
                    library,
                    &resolved_name,
                    &dependency_source,
                    visiting,
                    loaded,
                    ordered,
                )?;
            }

            visiting.remove(module_name);
            loaded.insert(module_name.to_string());
            ordered.push((module_name.to_string(), module_source.to_string()));
            Ok(())
        }

        // Ensure common.ulam is loaded first when present and not already handled by shebang order.
        let declared_dependencies = parse_shebang_dependencies(entry_source);
        let mentions_common = sanitized_entry == "common.ulam"
            || declared_dependencies.iter().any(|name| name == "common.ulam");
        if !mentions_common
            && let Some((resolved_common, common_source)) = self.load_source("common.ulam")
        {
            loaded.insert(resolved_common.clone());
            ordered.push((resolved_common, common_source));
        }

        visit(
            self,
            &sanitized_entry,
            entry_source,
            &mut visiting,
            &mut loaded,
            &mut ordered,
        )?;

        Ok(ordered)
    }

    pub fn read_file(
        &self,
        name: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
    ) -> String {
        let Some((resolved_name, content)) = self.load_source(name) else {
            return format!("ERROR: file not found: {name}");
        };

        let lines: Vec<&str> = content.lines().collect();
        let total_lines = lines.len();
        if total_lines == 0 {
            return format!("FILE {resolved_name} (empty)");
        }

        let start = start_line.unwrap_or(1).max(1);
        if start > total_lines {
            return format!(
                "ERROR: start line {start} is past end of {resolved_name} ({total_lines} lines)"
            );
        }
        let requested_end = end_line
            .unwrap_or(start.saturating_add(MAX_READ_LINES - 1))
            .min(total_lines);
        let end = requested_end.min(start.saturating_add(MAX_READ_LINES - 1));

        let mut output = format!("FILE {resolved_name} (lines {start}-{end} of {total_lines}):\n");
        for line_number in start..=end {
            output.push_str(&format!("{line_number:4}: {}\n", lines[line_number - 1]));
        }
        if end < total_lines {
            output.push_str(&format!(
                "... ({} more lines; use `read {resolved_name} {}-{}` to continue)",
                total_lines - end,
                end + 1,
                (end + MAX_READ_LINES).min(total_lines)
            ));
        }
        output
    }

    pub fn grep(&self, pattern: &str, optional_file: Option<&str>) -> String {
        let trimmed_pattern = pattern.trim();
        if trimmed_pattern.is_empty() {
            return "ERROR: grep pattern cannot be empty".to_string();
        }
        let needle = trimmed_pattern.to_lowercase();

        let target_names: Vec<String> = match optional_file {
            Some(file_name) if !file_name.trim().is_empty() => vec![file_name.trim().to_string()],
            _ => self.list_names(),
        };

        let mut matches = Vec::new();
        for name in target_names {
            let Some((resolved_name, content)) = self.load_source(&name) else {
                if optional_file.is_some() {
                    return format!("ERROR: file not found: {name}");
                }
                continue;
            };
            for (index, line) in content.lines().enumerate() {
                if line.to_lowercase().contains(&needle) {
                    matches.push(format!("{resolved_name}:{}: {}", index + 1, line.trim()));
                    if matches.len() >= MAX_GREP_MATCHES {
                        matches.push(format!("... (truncated at {MAX_GREP_MATCHES} matches)"));
                        return matches.join("\n");
                    }
                }
            }
        }

        if matches.is_empty() {
            format!("No matches for '{trimmed_pattern}'")
        } else {
            matches.join("\n")
        }
    }
}

pub fn build_warmup_messages() -> Vec<HarnessMessage> {
    let bundled_names: Vec<String> = BUNDLED_EXAMPLES
        .iter()
        .map(|(name, _content)| (*name).to_string())
        .collect();
    vec![
        HarnessMessage::text("system", build_system_prompt(&bundled_names)),
        HarnessMessage::text("user", "Warmup: reply with just OK."),
    ]
}

pub fn format_builtin_docs(detail: DocDetailLevel) -> String {
    #[cfg(target_os = "android")]
    {
        let ulam_detail = match detail {
            DocDetailLevel::Index => ulam::builtins::BuiltinDocDetail::Index,
            DocDetailLevel::Signatures => ulam::builtins::BuiltinDocDetail::Signatures,
            DocDetailLevel::Full => ulam::builtins::BuiltinDocDetail::Full,
        };
        ulam::builtins::format_builtins_markdown_with_detail(ulam_detail)
    }
    #[cfg(not(target_os = "android"))]
    {
        let label = match detail {
            DocDetailLevel::Index => "index",
            DocDetailLevel::Signatures => "signatures",
            DocDetailLevel::Full => "full",
        };
        format!("# Builtin Functions ({label})\n(Available on Android build with embedded ulam crate.)\n")
    }
}

pub fn format_module_docs(module_name: &str, source: &str, detail: DocDetailLevel) -> String {
    let mut entries: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut pending_docs: Vec<String> = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut idx = 0;
    while idx < lines.len() {
        let trimmed = lines[idx].trim();
        if let Some(comment) = trimmed.strip_prefix("///") {
            pending_docs.push(comment.trim().to_string());
            idx += 1;
            continue;
        }
        if trimmed.is_empty() {
            pending_docs.clear();
            idx += 1;
            continue;
        }
        if trimmed.starts_with("fn ") {
            let mut signature = trimmed.to_string();
            while !signature.contains('{') && !signature.contains(';') && !signature.contains('=') && idx + 1 < lines.len() {
                idx += 1;
                signature.push(' ');
                signature.push_str(lines[idx].trim());
            }
            if let Some(brace) = signature.find('{') {
                signature.truncate(brace);
            } else if let Some(eq) = signature.find('=') {
                signature.truncate(eq);
            } else if let Some(semi) = signature.find(';') {
                signature.truncate(semi);
            }
            let signature = signature.trim().to_string();
            let name = signature
                .strip_prefix("fn ")
                .and_then(|rest| rest.split('(').next())
                .unwrap_or("")
                .trim()
                .to_string();
            if !name.is_empty() {
                entries.push((name, signature, std::mem::take(&mut pending_docs)));
            } else {
                pending_docs.clear();
            }
        } else {
            pending_docs.clear();
        }
        idx += 1;
    }

    if entries.is_empty() {
        return format!("HELP {module_name}: no top-level functions found.");
    }

    match detail {
        DocDetailLevel::Index => {
            let names: Vec<&str> = entries.iter().map(|(name, _, _)| name.as_str()).collect();
            format!("# {module_name} (Index)\n{}\n", names.join(", "))
        }
        DocDetailLevel::Signatures => {
            let mut out = format!("# {module_name} (Signatures)\n```ulam\n");
            for (_, sig, _) in entries {
                out.push_str(&sig);
                out.push('\n');
            }
            out.push_str("```\n");
            out
        }
        DocDetailLevel::Full => {
            let mut out = format!("# {module_name} (Full)\n```ulam\n");
            for (_, sig, docs) in entries {
                for doc in docs {
                    out.push_str(&format!("/// {doc}\n"));
                }
                out.push_str(&sig);
                out.push('\n');
            }
            out.push_str("```\n");
            out
        }
    }
}

/// Detects an imperative conditional whose branch ends with an assignment.
pub fn conditional_assignment_hint(source: &str, error_offset: usize) -> bool {
    let mut start = error_offset.saturating_sub(160).min(source.len());
    let mut end = error_offset.saturating_add(320).min(source.len());
    while !source.is_char_boundary(start) {
        start -= 1;
    }
    while !source.is_char_boundary(end) {
        end += 1;
    }
    let context = &source[start..end];
    let Some(if_start) = context.rfind("if") else {
        return false;
    };
    let after_if = &context[if_start + 2..];
    let Some(open) = after_if.find('{') else {
        return false;
    };
    let Some(close) = after_if[open + 1..].find('}') else {
        return false;
    };
    let branch = after_if[open + 1..open + 1 + close].trim_end();
    branch.ends_with(';') && branch.contains('=')
}

pub fn build_system_prompt(embedded_example_names: &[String]) -> String {
    let examples_csv = embedded_example_names.join(", ");
    let builtin_index = format_builtin_docs(DocDetailLevel::Index);
    let common_index = BUNDLED_EXAMPLES
        .iter()
        .find(|(name, _)| *name == "common.ulam")
        .map(|(_, content)| format_module_docs("common.ulam", content, DocDetailLevel::Index))
        .unwrap_or_default();
    format!(
        "You are an expert in the Ulam declarative, expression-based 3D modeling language.\n\
Always preserve `fn main(seed: int) -> Surface` and valid helper functions. Ulam is declarative, not imperative: bindings introduce values and are not reassigned. `if` is an expression, and every branch must end with the value it produces. Do not write conditional assignment such as `if condition {{ result = a; }}`; bind the result once with `result = if condition {{ a }} else {{ b }};`. Blocks may contain local bindings, but their final expression is the block value.\n\n\
# Incremental Work\n\
Write back to the `.ulam` file EARLY and OFTEN so the user sees live 3D progress while you explore and refine.\n\
Prefer emitting an initial working version or a small patch right away, then inspect examples or call `view` to polish details.\n\n\
# Output Blocks & Tool Commands\n\
You may emit any combination of these fenced blocks in a single reply:\n\
1. Full script update:\n\
```ulam\n\
// complete updated script\n\
```\n\
2. Targeted exact search/replace patch (no line numbers; search must match uniquely):\n\
```patch\n\
<<<SEARCH\n\
exact existing lines\n\
===REPLACE\n\
replacement lines\n\
>>>\n\
```\n\
To edit a shared dependency module (e.g. `common.ulam`), append its filename: ```` ```patch common.ulam ````. \
Dependency edits are automatically checked against all other models that use it and rejected if any other model's GLB output changes or fails to compile.\n\
3. Updated TODO list (only when present or when tracking multi-step work):\n\
```todo\n\
- [x] done item\n\
- [ ] remaining item\n\
```\n\
4. Read-only inspection / preview commands (one per line):\n\
```tool\n\
list\n\
help [builtins|<file.ulam>] [index|signatures|full]\n\
read <file.ulam> [start-end]\n\
grep <pattern> [file.ulam]\n\
view\n\
```\n\n\
# Builtins & Common Helpers Index\n\
{builtin_index}\
{common_index}\n\
# Embedded Examples (stable order)\n\
{examples_csv}\n\n\
If you include `tool` commands, you will receive their output (and rendered image for `view`) in the next turn. \
Prefer emitting an initial working ulam model or patch on your very first turn before iterating or inspecting further. \
When you are done, return your final code or patch with no `tool` block."
    )
}

pub fn build_initial_user_prompt(
    local_example_names: &[String],
    script_name: &str,
    current_source: &str,
    todo_content: Option<(&Path, &str)>,
    user_prompt: &str,
) -> String {
    let mut prompt = String::new();
    if !local_example_names.is_empty() {
        prompt.push_str(&format!(
            "Additional local files: {}\n\n",
            local_example_names.join(", ")
        ));
    }
    prompt.push_str(&format!(
        "Current script ({script_name}):\n```ulam\n{current_source}\n```\n\n"
    ));
    if let Some((todo_path, content)) = todo_content {
        let todo_name = todo_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "TODO.md".to_string());
        prompt.push_str(&format!(
            "Associated {todo_name}:\n```markdown\n{content}\n```\n\n"
        ));
    }
    prompt.push_str(&format!("User request:\n{user_prompt}"));
    prompt
}

pub fn apply_search_replace(source: &str, search: &str, replace: &str) -> Result<String, String> {
    if search.is_empty() {
        return Err("patch SEARCH block is empty".to_string());
    }
    let first_match = source
        .find(search)
        .ok_or_else(|| "patch SEARCH block not found in current script".to_string())?;
    let second_start = first_match + search.len();
    if source[second_start..].contains(search) {
        return Err("patch SEARCH block matched more than once; include more context".to_string());
    }
    let mut updated = String::with_capacity(source.len() + replace.len());
    updated.push_str(&source[..first_match]);
    updated.push_str(replace);
    updated.push_str(&source[second_start..]);
    Ok(updated)
}

pub fn parse_commands(assistant_text: &str) -> Vec<HarnessCommand> {
    let mut commands = Vec::new();
    let lines: Vec<&str> = assistant_text.lines().collect();
    let mut index = 0;

    while index < lines.len() {
        let trimmed = lines[index].trim();
        if let Some(language) = trimmed.strip_prefix("```") {
            let fence_info = language.trim();
            let mut info_parts = fence_info.split_whitespace();
            let language_tag = info_parts
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let target_file = info_parts.next().map(|value| value.to_string());
            let block_start = index + 1;
            let mut block_end = block_start;
            while block_end < lines.len() && !lines[block_end].trim().starts_with("```") {
                block_end += 1;
            }
            if block_end < lines.len() {
                let block_body = lines[block_start..block_end].join("\n");
                match language_tag.as_str() {
                    "ulam" => {
                        if !block_body.trim().is_empty() {
                            commands.push(HarnessCommand::WriteUlamFull(block_body));
                        }
                    }
                    "patch" | "diff" => {
                        parse_patch_blocks(&block_body, target_file.as_deref(), &mut commands);
                    }
                    "todo" => {
                        commands.push(HarnessCommand::WriteTodo(block_body));
                    }
                    "tool" | "tools" => {
                        parse_tool_lines(&block_body, &mut commands);
                    }
                    _ => {}
                }
                index = block_end + 1;
                continue;
            }
        }
        index += 1;
    }

    // Fallback: accept bare <<<SEARCH ... ===REPLACE ... >>> blocks outside fences.
    if !commands
        .iter()
        .any(|command| {
            matches!(
                command,
                HarnessCommand::PatchUlam { .. } | HarnessCommand::PatchDependency { .. }
            )
        })
        && assistant_text.contains("<<<SEARCH")
    {
        parse_patch_blocks(assistant_text, None, &mut commands);
    }

    commands
}

fn parse_patch_blocks(
    text: &str,
    target_file: Option<&str>,
    commands: &mut Vec<HarnessCommand>,
) {
    let mut remaining = text;
    while let Some(search_marker) = remaining.find("<<<SEARCH") {
        let after_search_marker = &remaining[search_marker + "<<<SEARCH".len()..];
        let after_search_marker = strip_leading_newline(after_search_marker);
        let Some(replace_marker) = after_search_marker.find("===REPLACE") else {
            break;
        };
        let search_body = strip_trailing_newline(&after_search_marker[..replace_marker]);
        let after_replace_marker = &after_search_marker[replace_marker + "===REPLACE".len()..];
        let after_replace_marker = strip_leading_newline(after_replace_marker);
        let Some(end_marker) = after_replace_marker.find(">>>") else {
            break;
        };
        let replace_body = strip_trailing_newline(&after_replace_marker[..end_marker]);
        if let Some(file_name) = target_file {
            commands.push(HarnessCommand::PatchDependency {
                file_name: file_name.to_string(),
                search: search_body.to_string(),
                replace: replace_body.to_string(),
            });
        } else {
            commands.push(HarnessCommand::PatchUlam {
                search: search_body.to_string(),
                replace: replace_body.to_string(),
            });
        }
        remaining = &after_replace_marker[end_marker + ">>>".len()..];
    }
}

fn parse_tool_lines(text: &str, commands: &mut Vec<HarnessCommand>) {
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(verb) = parts.next() else {
            continue;
        };
        match verb.to_ascii_lowercase().as_str() {
            "list" => commands.push(HarnessCommand::ListExamples),
            "view" => commands.push(HarnessCommand::View),
            "help" => {
                let first = parts.next();
                let second = parts.next();
                let (target, detail) = match (first, second) {
                    (None, _) => ("builtins".to_string(), DocDetailLevel::Index),
                    (Some(arg), None) => {
                        if let Some(parsed_detail) = DocDetailLevel::parse(arg) {
                            ("builtins".to_string(), parsed_detail)
                        } else {
                            (arg.to_string(), DocDetailLevel::Signatures)
                        }
                    }
                    (Some(target), Some(detail_str)) => (
                        target.to_string(),
                        DocDetailLevel::parse(detail_str).unwrap_or(DocDetailLevel::Signatures),
                    ),
                };
                commands.push(HarnessCommand::Help { target, detail });
            }
            "read" => {
                let Some(target) = parts.next() else {
                    continue;
                };
                if let Some((file_name, range_part)) = target.split_once(':') {
                    let (start_line, end_line) = parse_line_range(range_part);
                    commands.push(HarnessCommand::ReadFile {
                        name: file_name.to_string(),
                        start_line,
                        end_line,
                    });
                } else {
                    let (start_line, end_line) = parts
                        .next()
                        .map(parse_line_range)
                        .unwrap_or((None, None));
                    commands.push(HarnessCommand::ReadFile {
                        name: target.to_string(),
                        start_line,
                        end_line,
                    });
                }
            }
            "grep" => {
                let rest = line[verb.len()..].trim();
                if rest.is_empty() {
                    continue;
                }
                let mut rest_parts = rest.split_whitespace();
                let pattern = rest_parts.next().unwrap_or("").trim_matches('"').trim_matches('\'');
                let file_name = rest_parts.next().map(|value| value.to_string());
                commands.push(HarnessCommand::Grep {
                    pattern: pattern.to_string(),
                    file_name,
                });
            }
            _ => {}
        }
    }
}

fn parse_line_range(range_text: &str) -> (Option<usize>, Option<usize>) {
    if let Some((start_text, end_text)) = range_text.split_once('-') {
        let start = start_text.trim().parse::<usize>().ok();
        let end = end_text.trim().parse::<usize>().ok();
        (start, end)
    } else if let Ok(single_line) = range_text.trim().parse::<usize>() {
        (Some(single_line), Some(single_line))
    } else {
        (None, None)
    }
}

fn strip_leading_newline(text: &str) -> &str {
    let text = text.strip_prefix('\r').unwrap_or(text);
    text.strip_prefix('\n').unwrap_or(text)
}

fn strip_trailing_newline(text: &str) -> &str {
    let text = text.strip_suffix('\n').unwrap_or(text);
    text.strip_suffix('\r').unwrap_or(text)
}

pub fn prune_history(history: &mut Vec<HarnessMessage>) {
    // Strip old base64 images so only the most recent image message stays in context.
    let mut seen_image = false;
    for message in history.iter_mut().rev() {
        let has_image = message
            .parts
            .iter()
            .any(|part| matches!(part, HarnessPart::ImageDataUrl { .. }));
        if has_image {
            if seen_image {
                message.parts.retain(|part| !matches!(part, HarnessPart::ImageDataUrl { .. }));
                if message.parts.is_empty() {
                    message.parts.push(HarnessPart::Text("[previous image omitted]".to_string()));
                }
            } else {
                seen_image = true;
            }
        }
    }

    // Keep system prompt at index 0 plus the most recent MAX_HISTORY_MESSAGES entries.
    if history.len() > MAX_HISTORY_MESSAGES + 1 {
        let remove_count = history.len() - (MAX_HISTORY_MESSAGES + 1);
        history.drain(1..1 + remove_count);
    }
}

/// Returns `true` if `message` is a user turn that only carries error feedback
/// (for example a failed patch or view render). These turns are dropped from the
/// conversation history once the model produces a compiling script, so they do
/// not distract later rounds.
fn is_error_turn(message: &HarnessMessage) -> bool {
    if message.role != "user" {
        return false;
    }
    let text = message.plain_text();
    let is_error_section = |section: &str| {
        let trimmed = section.trim();
        trimmed.starts_with("PATCH_ULAM ERROR:")
            || trimmed.starts_with("PATCH_DEP ERROR:")
            || trimmed.starts_with("PATCH_DEP REJECTED:")
            || trimmed.starts_with("VIEW ERROR:")
            || trimmed.starts_with("ERROR:")
    };
    text.split("\n\n").any(is_error_section)
}

/// Removes error-feedback user turns from `history` while keeping the first
/// message (the system prompt) at index 0. Call this after the model writes a
/// script that compiles successfully so failed-attempt noise does not carry
/// into later context.
pub fn drop_error_turns(history: &mut Vec<HarnessMessage>) {
    if history.is_empty() {
        return;
    }
    let system = history.first().cloned();
    let kept: Vec<HarnessMessage> = history
        .iter()
        .skip(1)
        .filter(|message| !is_error_turn(message))
        .cloned()
        .collect();
    *history = system.into_iter().chain(kept).collect();
}

/// Checks whether replacing `dependency_name`'s source with `new_source` leaves
/// every other runnable dependent model's compiled GLB output identical.
pub fn verify_dependency_edit(
    library: &ExampleLibrary,
    dependency_name: &str,
    new_source: &str,
    active_script_name: &str,
    compile_glb_hash: impl Fn(&ExampleLibrary, &str) -> Result<String, String>,
) -> Result<Vec<String>, String> {
    let dependents = library.find_dependents(dependency_name, active_script_name);
    let candidate_library = library.with_source_override(dependency_name, new_source.to_string());
    let mut diffs = Vec::new();
    for dependent_name in &dependents {
        let baseline = compile_glb_hash(library, dependent_name);
        let candidate = compile_glb_hash(&candidate_library, dependent_name);
        match (baseline, candidate) {
            (Ok(old_hash), Ok(new_hash)) if old_hash == new_hash => {}
            (Ok(_old_hash), Ok(_new_hash)) => {
                diffs.push(format!("{dependent_name}: GLB output changed"));
            }
            (Ok(_old_hash), Err(err)) => {
                diffs.push(format!("{dependent_name}: broke compilation ({err})"));
            }
            (Err(_old_err), Ok(_new_hash)) => {
                // Baseline already failed; candidate now compiles, so no regression.
            }
            (Err(_old_err), Err(_new_err)) => {
                // Baseline already failed; leave it alone.
            }
        }
    }
    if diffs.is_empty() {
        Ok(dependents)
    } else {
        Err(diffs.join("; "))
    }
}

pub struct TurnOutcome {
    pub latest_source: String,
    pub wrote_script: bool,
    pub last_model: String,
}

#[allow(clippy::too_many_arguments)]
pub fn run_turn(
    history: &mut Vec<HarnessMessage>,
    script_path: &Path,
    initial_source: &str,
    user_prompt: &str,
    image_attachment: Option<CapturedViewImage>,
    library: &ExampleLibrary,
    call_model: impl FnMut(&[HarnessMessage]) -> Result<(String, String), String>,
    render_view: impl FnMut(&str) -> Result<CapturedViewImage, String>,
    on_event: impl FnMut(HarnessEvent),
) -> Result<TurnOutcome, String> {
    run_turn_with_dep_verifier(
        history,
        script_path,
        initial_source,
        user_prompt,
        image_attachment,
        library,
        call_model,
        render_view,
        |_library, _dep_name, _new_source, _active_name| {
            Err("dependency editing verifier is unavailable in this environment".to_string())
        },
        on_event,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_turn_with_dep_verifier(
    history: &mut Vec<HarnessMessage>,
    script_path: &Path,
    initial_source: &str,
    user_prompt: &str,
    image_attachment: Option<CapturedViewImage>,
    library: &ExampleLibrary,
    call_model: impl FnMut(&[HarnessMessage]) -> Result<(String, String), String>,
    render_view: impl FnMut(&str) -> Result<CapturedViewImage, String>,
    verify_dep: impl FnMut(&ExampleLibrary, &str, &str, &str) -> Result<Vec<String>, String>,
    on_event: impl FnMut(HarnessEvent),
) -> Result<TurnOutcome, String> {
    run_turn_with_dep_verifier_and_steps(
        history,
        script_path,
        initial_source,
        user_prompt,
        image_attachment,
        library,
        MAX_HARNESS_STEPS,
        call_model,
        render_view,
        verify_dep,
        on_event,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_turn_with_dep_verifier_and_steps(
    history: &mut Vec<HarnessMessage>,
    script_path: &Path,
    initial_source: &str,
    user_prompt: &str,
    image_attachment: Option<CapturedViewImage>,
    library: &ExampleLibrary,
    max_steps: usize,
    mut call_model: impl FnMut(&[HarnessMessage]) -> Result<(String, String), String>,
    mut render_view: impl FnMut(&str) -> Result<CapturedViewImage, String>,
    mut verify_dep: impl FnMut(&ExampleLibrary, &str, &str, &str) -> Result<Vec<String>, String>,
    mut on_event: impl FnMut(HarnessEvent),
) -> Result<TurnOutcome, String> {
    let max_steps = max_steps.max(1);
    if history.is_empty() {
        let system_prompt = build_system_prompt(&library.list_bundled_names());
        history.push(HarnessMessage::text("system", system_prompt));
    }

    let script_name = script_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "model.ulam".to_string());
    let existing_todo = read_associated_todo(script_path);
    let user_text = if history.len() == 1 {
        build_initial_user_prompt(
            &library.list_local_names(),
            &script_name,
            initial_source,
            existing_todo
                .as_ref()
                .map(|(path, content)| (path.as_path(), content.as_str())),
            user_prompt,
        )
    } else {
        user_prompt.to_string()
    };

    let user_message = match image_attachment {
        Some(image) => HarnessMessage::text_and_image(
            "user",
            user_text,
            image.mime_type,
            image.base64_data,
        ),
        None => HarnessMessage::text("user", user_text),
    };
    history.push(user_message);
    prune_history(history);

    let mut current_source = initial_source.to_string();
    let mut working_library = ExampleLibrary {
        script_directory: library.script_directory.clone(),
        overrides: library.overrides.clone(),
    };
    let mut wrote_script = false;
    let mut last_model = String::new();

    for step in 0..max_steps {
        if step > 0 {
            on_event(HarnessEvent::Status(format!(
                "step:{}/{max_steps}",
                step + 1
            )));
        }

        let (assistant_text, used_model) = call_model(history)?;
        last_model = used_model;
        history.push(HarnessMessage::text("assistant", assistant_text.clone()));

        if step + 1 == max_steps {
            on_event(HarnessEvent::Status("finishing".to_string()));
        }

        let commands = parse_commands(&assistant_text);
        let mut feedback_sections = Vec::new();
        let mut requested_view = false;

        for command in commands {
            match command {
                HarnessCommand::WriteUlamFull(new_source) => {
                    current_source = new_source;
                    wrote_script = true;
                    on_event(HarnessEvent::ScriptWritten(current_source.clone()));
                    feedback_sections.push("WRITE_ULAM: OK (updated live view)".to_string());
                }
                HarnessCommand::PatchUlam { search, replace } => {
                    match apply_search_replace(&current_source, &search, &replace) {
                        Ok(updated) => {
                            current_source = updated;
                            wrote_script = true;
                            on_event(HarnessEvent::ScriptWritten(current_source.clone()));
                            feedback_sections.push("PATCH_ULAM: OK (updated live view)".to_string());
                        }
                        Err(err) => {
                            feedback_sections.push(format!("PATCH_ULAM ERROR: {err}"));
                        }
                    }
                }
                HarnessCommand::PatchDependency {
                    file_name,
                    search,
                    replace,
                } => {
                    let Some((resolved_name, existing_source)) =
                        working_library.load_source(&file_name)
                    else {
                        feedback_sections.push(format!(
                            "PATCH_DEP ERROR: dependency not found: {file_name}"
                        ));
                        continue;
                    };
                    if resolved_name == script_name {
                        match apply_search_replace(&current_source, &search, &replace) {
                            Ok(updated) => {
                                current_source = updated;
                                wrote_script = true;
                                on_event(HarnessEvent::ScriptWritten(current_source.clone()));
                                feedback_sections
                                    .push("PATCH_ULAM: OK (updated live view)".to_string());
                            }
                            Err(err) => {
                                feedback_sections.push(format!("PATCH_ULAM ERROR: {err}"));
                            }
                        }
                        continue;
                    }
                    let updated_dep = match apply_search_replace(&existing_source, &search, &replace)
                    {
                        Ok(updated) => updated,
                        Err(err) => {
                            feedback_sections.push(format!(
                                "PATCH_DEP ERROR ({resolved_name}): {err}"
                            ));
                            continue;
                        }
                    };
                    on_event(HarnessEvent::Status(format!(
                        "Verifying {resolved_name} dependents..."
                    )));
                    match verify_dep(&working_library, &resolved_name, &updated_dep, &script_name) {
                        Ok(verified_dependents) => {
                            let target_path = script_path
                                .parent()
                                .unwrap_or_else(|| Path::new("."))
                                .join(&resolved_name);
                            working_library = working_library
                                .with_source_override(&resolved_name, updated_dep.clone());
                            on_event(HarnessEvent::DependencyWritten {
                                path: target_path,
                                name: resolved_name.clone(),
                                content: updated_dep,
                            });
                            feedback_sections.push(format!(
                                "PATCH_DEP OK: updated {resolved_name} (verified {} other dependent(s) with identical GLB)",
                                verified_dependents.len()
                            ));
                        }
                        Err(reason) => {
                            feedback_sections.push(format!(
                                "PATCH_DEP REJECTED ({resolved_name}): {reason}"
                            ));
                        }
                    }
                }
                HarnessCommand::WriteTodo(todo_content) => {
                    let todo_path = target_todo_path(script_path);
                    on_event(HarnessEvent::TodoWritten {
                        path: todo_path.clone(),
                        content: todo_content,
                    });
                    let todo_name = todo_path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "TODO.md".to_string());
                    feedback_sections.push(format!("TODO: OK (saved {todo_name})"));
                }
                HarnessCommand::ListExamples => {
                    feedback_sections.push(format!(
                        "EXAMPLES:\n{}",
                        library.list_names().join("\n")
                    ));
                }
                HarnessCommand::Help { target, detail } => {
                    let output = if target.eq_ignore_ascii_case("builtins")
                        || target.eq_ignore_ascii_case("builtin")
                    {
                        format_builtin_docs(detail)
                    } else if let Some((resolved_name, source)) = working_library.load_source(&target) {
                        format_module_docs(&resolved_name, &source, detail)
                    } else {
                        format!("ERROR: unknown help target '{target}' (use 'builtins' or a module filename like 'common.ulam').")
                    };
                    feedback_sections.push(format!("HELP:\n{output}"));
                }
                HarnessCommand::ReadFile {
                    name,
                    start_line,
                    end_line,
                } => {
                    feedback_sections.push(library.read_file(&name, start_line, end_line));
                }
                HarnessCommand::Grep { pattern, file_name } => {
                    feedback_sections.push(library.grep(&pattern, file_name.as_deref()));
                }
                HarnessCommand::View => {
                    requested_view = true;
                }
            }
        }

        let has_followup = requested_view
            || feedback_sections.iter().any(|section| {
                section.starts_with("FILE ")
                    || section.starts_with("EXAMPLES:")
                    || section.starts_with("HELP:")
                    || section.starts_with("ERROR:")
                    || section.starts_with("PATCH_ULAM ERROR:")
                    || section.starts_with("No matches")
                    || (!section.starts_with("WRITE_ULAM:")
                        && !section.starts_with("PATCH_ULAM:")
                        && !section.starts_with("TODO:"))
            });

        if !has_followup {
            break;
        }

        if requested_view {
            on_event(HarnessEvent::Status("Rendering view for model...".to_string()));
            match render_view(&current_source) {
                Ok(captured_image) => {
                    feedback_sections.push("VIEW: rendered current script.".to_string());
                    history.push(HarnessMessage::text_and_image(
                        "user",
                        feedback_sections.join("\n\n"),
                        captured_image.mime_type,
                        captured_image.base64_data,
                    ));
                }
                Err(err) => {
                    feedback_sections.push(format!("VIEW ERROR: {err}"));
                    history.push(HarnessMessage::text("user", feedback_sections.join("\n\n")));
                }
            }
        } else {
            history.push(HarnessMessage::text("user", feedback_sections.join("\n\n")));
        }
        prune_history(history);
    }

    Ok(TurnOutcome {
        latest_source: current_source,
        wrote_script,
        last_model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crocodile_conditional_assignment_is_detected() {
        let source = "fn main(u: float) -> float = { r = 0.8; if (u < 0.2) { r = r * (u / 0.2); } r }";
        assert!(conditional_assignment_hint(source, source.find("if").unwrap()));
    }

    #[test]
    fn system_prompt_explains_declarative_conditional_values() {
        let prompt = build_system_prompt(&[]);
        assert!(prompt.contains("Ulam is declarative, not imperative"));
        assert!(prompt.contains("every branch must end with the value it produces"));
        assert!(prompt.contains("result = if condition { a } else { b };"));
    }

    #[test]
    fn parses_ulam_patch_todo_and_tool_commands() {
        let reply = "\
Let me check an example and make an early update.
```ulam
fn main(seed: int) -> Surface { cube() }
```
```patch
<<<SEARCH
cube()
===REPLACE
sphere()
>>>
```
```todo
- [x] starter shape
- [ ] refine color
```
```tool
list
read dna.ulam 1-10
grep gridmesh dna.ulam
view
```";

        let commands = parse_commands(reply);
        assert_eq!(commands.len(), 7);
        assert!(matches!(commands[0], HarnessCommand::WriteUlamFull(_)));
        assert_eq!(
            commands[1],
            HarnessCommand::PatchUlam {
                search: "cube()".to_string(),
                replace: "sphere()".to_string(),
            }
        );
        assert!(matches!(commands[2], HarnessCommand::WriteTodo(_)));
        assert_eq!(commands[3], HarnessCommand::ListExamples);
        assert_eq!(
            commands[4],
            HarnessCommand::ReadFile {
                name: "dna.ulam".to_string(),
                start_line: Some(1),
                end_line: Some(10),
            }
        );
        assert_eq!(
            commands[5],
            HarnessCommand::Grep {
                pattern: "gridmesh".to_string(),
                file_name: Some("dna.ulam".to_string()),
            }
        );
        assert_eq!(commands[6], HarnessCommand::View);
    }

    #[test]
    fn search_replace_requires_unique_match() {
        let updated = apply_search_replace("a\nb\nc", "b", "B").unwrap();
        assert_eq!(updated, "a\nB\nc");
        assert!(apply_search_replace("a\nb\nc", "missing", "x").is_err());
        assert!(apply_search_replace("a\na\n", "a", "x").is_err());
    }

    #[test]
    fn example_library_reads_and_greps_bundled_and_local_files() {
        let temp_dir = std::env::temp_dir().join(format!(
            "ullama-harness-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&temp_dir);
        let local_file = temp_dir.join("custom_local.ulam");
        std::fs::write(&local_file, "fn custom_marker() -> int { 1 }\nline two\n").unwrap();

        let library = ExampleLibrary::new(Some(temp_dir.clone()));
        let names = library.list_names();
        assert!(names.contains(&"dna.ulam".to_string()));
        assert!(names.contains(&"custom_local.ulam".to_string()));

        let partial = library.read_file("custom_local.ulam", Some(1), Some(1));
        assert!(partial.contains("custom_marker"));
        assert!(!partial.contains("line two"));

        let grep_result = library.grep("custom_marker", None);
        assert!(grep_result.contains("custom_local.ulam:1:"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn todo_prefers_script_stem_then_directory_fallback() {
        let temp_dir = std::env::temp_dir().join(format!(
            "ullama-todo-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&temp_dir);
        let script = temp_dir.join("dragon.ulam");
        std::fs::write(&temp_dir.join("TODO.md"), "dir todo").unwrap();
        assert_eq!(
            find_existing_todo_path(&script).unwrap(),
            temp_dir.join("TODO.md")
        );

        std::fs::write(&temp_dir.join("dragon.TODO.md"), "stem todo").unwrap();
        assert_eq!(
            find_existing_todo_path(&script).unwrap(),
            temp_dir.join("dragon.TODO.md")
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn run_turn_writes_incrementally_and_returns_view_image() {
        let mut history = Vec::new();
        let library = ExampleLibrary::new(None);
        let mut step = 0;
        let mut events = Vec::new();
        let mut view_called = false;

        let outcome = run_turn(
            &mut history,
            Path::new("/tmp/nonexistent_dir_for_test/model.ulam"),
            "fn main(seed: int) -> Surface { a() }",
            "make it better",
            None,
            &library,
            |messages| {
                step += 1;
                if step == 1 {
                    Ok((
                        "```ulam\nfn main(seed: int) -> Surface { b() }\n```\n```tool\nview\n```"
                            .to_string(),
                        "relay".to_string(),
                    ))
                } else {
                    let has_image = messages.last().unwrap().parts.iter().any(|part| {
                        matches!(part, HarnessPart::ImageDataUrl { mime_type, .. } if mime_type == "image/webp")
                    });
                    assert!(has_image);
                    Ok((
                        "```patch\n<<<SEARCH\nb()\n===REPLACE\nc()\n>>>\n```".to_string(),
                        "relay".to_string(),
                    ))
                }
            },
            |_source| {
                view_called = true;
                Ok(CapturedViewImage {
                    mime_type: "image/webp".to_string(),
                    base64_data: "UklGRg==".to_string(),
                })
            },
            |event| events.push(event),
        )
        .unwrap();

        assert!(view_called);
        assert!(outcome.wrote_script);
        assert_eq!(outcome.latest_source, "fn main(seed: int) -> Surface { c() }");
        let writes: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ScriptWritten(src) => Some(src.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(writes.len(), 2);
        assert!(writes[0].contains("b()"));
        assert!(writes[1].contains("c()"));
    }

    #[test]
    fn prune_history_keeps_only_latest_image() {
        let mut history = vec![
            HarnessMessage::text("system", "sys"),
            HarnessMessage::text_and_image("user", "img1", "image/webp", "AAAA"),
            HarnessMessage::text("assistant", "ok"),
            HarnessMessage::text_and_image("user", "img2", "image/webp", "BBBB"),
        ];
        prune_history(&mut history);
        assert!(!history[1]
            .parts
            .iter()
            .any(|part| matches!(part, HarnessPart::ImageDataUrl { .. })));
        assert!(history[3]
            .parts
            .iter()
            .any(|part| matches!(part, HarnessPart::ImageDataUrl { .. })));
    }

    #[test]
    fn drop_error_turns_removes_error_feedback_but_keeps_system_and_assistant() {
        let mut history = vec![
            HarnessMessage::text("system", "sys"),
            HarnessMessage::text("user", "make a cube"),
            HarnessMessage::text("assistant", "```ulam\nfn main(seed: int) -> Surface { cube() }\n```"),
            HarnessMessage::text(
                "user",
                "PATCH_ULAM ERROR: search block not found in current script",
            ),
            HarnessMessage::text("user", "VIEW ERROR: glb missing"),
            HarnessMessage::text("user", "HELP:\n# builtins...\n"),
        ];
        drop_error_turns(&mut history);
        assert_eq!(history.len(), 4);
        assert_eq!(history[0].role, "system");
        assert_eq!(history[1].role, "user");
        assert_eq!(history[2].role, "assistant");
        assert_eq!(history[3].plain_text(), "HELP:\n# builtins...\n");
    }

    #[test]
    fn drop_error_turns_keeps_everything_when_no_error_turns() {
        let mut history = vec![
            HarnessMessage::text("system", "sys"),
            HarnessMessage::text("user", "make a cube"),
            HarnessMessage::text("assistant", "ok"),
        ];
        drop_error_turns(&mut history);
        assert_eq!(history.len(), 3);
    }

    #[test]
    fn replay_logger_writes_jsonl_and_omits_raw_base64() {
        let temp_dir = std::env::temp_dir().join(format!(
            "ullama-replay-log-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let logger = ReplayLogger::open(&temp_dir, Path::new("/tmp/dragon.ulam"));
        let messages = vec![HarnessMessage::text_and_image(
            "user",
            "check view",
            "image/webp",
            "SUPERSECRETBASE64",
        )];
        logger.record(serde_json::json!({
            "event": "model_request",
            "messages": messages_to_replay_json(&messages),
        }));
        let contents = std::fs::read_to_string(logger.path()).unwrap();
        assert!(contents.contains("\"event\":\"model_request\""));
        assert!(contents.contains("\"base64_len\":17"));
        assert!(!contents.contains("SUPERSECRETBASE64"));
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn format_replay_log_groups_newest_first_with_latency() {
        let sample = [
            r#"{"turn_id":"1-dna","event":"turn_start","prompt":"add glow","has_image":false}"#,
            r#"{"turn_id":"1-dna","event":"model_response","step":0,"provider":"gemini","model":"g4","ok":true,"latency_ms":840,"output_chars":120,"content":"hello"}"#,
            r#"{"turn_id":"1-dna","event":"turn_end","ok":true,"total_latency_ms":910,"steps":1,"last_model":"g4"}"#,
            r#"{"turn_id":"2-dna","event":"script_written","source_chars":512,"compile_ok":true,"compile_latency_ms":42}"#,
        ]
        .join("\n");

        let formatted = format_replay_log_for_viewer(&sample, 50);
        let turn2_index = formatted.find("=== TURN 2-dna ===").unwrap();
        let turn1_index = formatted.find("=== TURN 1-dna ===").unwrap();
        assert!(turn2_index < turn1_index);
        assert!(formatted.contains("0.8s"));
        assert!(formatted.contains("0.9s"));
        assert!(formatted.contains("jit=42ms"));
    }

    #[test]
    fn parse_commands_supports_help_tool() {
        let reply = "```tool\nhelp\nhelp signatures\nhelp common.ulam full\n```";
        let commands = parse_commands(reply);
        assert_eq!(
            commands,
            vec![
                HarnessCommand::Help {
                    target: "builtins".to_string(),
                    detail: DocDetailLevel::Index,
                },
                HarnessCommand::Help {
                    target: "builtins".to_string(),
                    detail: DocDetailLevel::Signatures,
                },
                HarnessCommand::Help {
                    target: "common.ulam".to_string(),
                    detail: DocDetailLevel::Full,
                },
            ]
        );
    }

    #[test]
    fn format_timestamp_label_shows_time_today_and_date_when_older() {
        let now_ms = 1_798_820_000_000u64;
        let same_day = format_timestamp_label(now_ms - 60_000, now_ms);
        assert!(same_day.len() == 5 && same_day.contains(':'));
        let older = format_timestamp_label(now_ms - 3 * 86_400_000, now_ms);
        assert!(older.contains('-') && older.contains(':'));
    }

    #[test]
    fn estimate_round_latency_respects_reasoning_effort() {
        let sample = [
            r#"{"event":"model_response","provider":"gemini","model":"g4","ok":true,"latency_ms":4000}"#,
            r#"{"event":"model_response","provider":"gemini","model":"g4","ok":true,"latency_ms":6000}"#,
        ]
        .join("\n");
        let normal = estimate_round_latency_ms(&sample, "gemini", None, 4000);
        let high = estimate_round_latency_ms(&sample, "gemini", Some("high"), 4000);
        assert!(high > normal);
    }

    #[test]
    fn parse_shebang_dependencies_supports_env_and_direct_ulam() {
        assert_eq!(
            parse_shebang_dependencies(
                "#!/usr/bin/env -S ulam common.ulam cage.ulam head.ulam\nfn main() {}"
            ),
            vec!["common.ulam", "cage.ulam", "head.ulam"]
        );
        assert_eq!(
            parse_shebang_dependencies("#!/usr/local/bin/ulam subdir/helper.ulam main.ulam\n"),
            vec!["helper.ulam", "main.ulam"]
        );
        assert!(parse_shebang_dependencies("#!/bin/sh\necho hi").is_empty());
        assert!(parse_shebang_dependencies("// no shebang\nfn main() {}").is_empty());
    }

    #[test]
    fn resolve_modules_in_memory_handles_transitive_cycles_and_local_override() {
        let temp_dir = std::env::temp_dir().join(format!(
            "ullama-module-resolver-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        std::fs::write(
            temp_dir.join("common.ulam"),
            "fn shared_helper() -> float { 1.0 }\n",
        )
        .unwrap();
        std::fs::write(
            temp_dir.join("alpha.ulam"),
            "#!/usr/bin/env -S ulam beta.ulam alpha.ulam\nfn alpha() -> float { 2.0 }\n",
        )
        .unwrap();
        std::fs::write(
            temp_dir.join("beta.ulam"),
            "#!/usr/bin/env -S ulam alpha.ulam beta.ulam\nfn beta() -> float { 3.0 }\n",
        )
        .unwrap();

        let library = ExampleLibrary::new(Some(temp_dir.clone()));
        let entry_source = "#!/usr/bin/env -S ulam common.ulam alpha.ulam entry.ulam\nfn main() -> float { alpha() }\n";
        let resolved = library
            .resolve_modules_in_memory("entry.ulam", entry_source)
            .unwrap();
        let names: Vec<&str> = resolved.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, vec!["common.ulam", "beta.ulam", "alpha.ulam", "entry.ulam"]);

        // Entry without common.ulam in shebang still gets local common.ulam prepended.
        let standalone = library
            .resolve_modules_in_memory("solo.ulam", "fn main() -> float { shared_helper() }\n")
            .unwrap();
        let solo_names: Vec<&str> = standalone.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(solo_names, vec!["common.ulam", "solo.ulam"]);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn has_main_function_ignores_comments_and_partial_names() {
        assert!(has_main_function("fn main(seed: int) -> Surface {}"));
        assert!(has_main_function("fn main () -> Surface {}"));
        assert!(has_main_function("  fn main() {}"));
        assert!(!has_main_function("// fn main(seed: int) -> Surface {}"));
        assert!(!has_main_function("fn maintain(x: int) -> int { x }"));
        assert!(!has_main_function("fn helper() -> float { 1.0 }"));
    }

    #[test]
    fn parse_commands_supports_dependency_patch_fence() {
        let reply = "```patch common.ulam\n<<<SEARCH\nfn a() -> float = 1.0;\n===REPLACE\nfn a() -> float = 2.0;\n>>>\n```";
        let commands = parse_commands(reply);
        assert_eq!(
            commands,
            vec![HarnessCommand::PatchDependency {
                file_name: "common.ulam".to_string(),
                search: "fn a() -> float = 1.0;".to_string(),
                replace: "fn a() -> float = 2.0;".to_string(),
            }]
        );
    }

    #[test]
    fn verify_dependency_edit_accepts_identical_glb_and_rejects_diff() {
        let temp_dir = std::env::temp_dir().join(format!(
            "ullama-dep-verify-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        std::fs::write(
            temp_dir.join("my_shared_helper.ulam"),
            "fn helper() -> float { 1.0 }\n",
        )
        .unwrap();
        std::fs::write(
            temp_dir.join("other.ulam"),
            "#!/usr/bin/env -S ulam common.ulam my_shared_helper.ulam other.ulam\nfn main() -> float { helper() }\n",
        )
        .unwrap();
        std::fs::write(
            temp_dir.join("active.ulam"),
            "#!/usr/bin/env -S ulam common.ulam my_shared_helper.ulam active.ulam\nfn main() -> float { helper() }\n",
        )
        .unwrap();

        let library = ExampleLibrary::new(Some(temp_dir.clone()));

        // Identical GLB hash passes.
        let ok_result = verify_dependency_edit(
            &library,
            "my_shared_helper.ulam",
            "fn helper() -> float { 1.0 } // comment\n",
            "active.ulam",
            |_lib, _model| Ok("same-hash".to_string()),
        );
        assert_eq!(ok_result, Ok(vec!["other.ulam".to_string()]));

        // Changed GLB hash rejects with the affected model name.
        let err_result = verify_dependency_edit(
            &library,
            "my_shared_helper.ulam",
            "fn helper() -> float { 2.0 }\n",
            "active.ulam",
            |lib, _model| {
                let (_name, src) = lib.load_source("my_shared_helper.ulam").unwrap();
                Ok(if src.contains("2.0") {
                    "changed-hash".to_string()
                } else {
                    "original-hash".to_string()
                })
            },
        );
        assert!(err_result.unwrap_err().contains("other.ulam"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn list_part_names_flags_runnable_dependencies() {
        let temp_dir = std::env::temp_dir().join(format!(
            "ullama-part-names-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        std::fs::write(
            temp_dir.join("test_part_wheel.ulam"),
            "fn main() -> float { 1.0 }\n",
        )
        .unwrap();
        std::fs::write(
            temp_dir.join("test_assembly_car.ulam"),
            "#!/usr/bin/env -S ulam common.ulam test_part_wheel.ulam test_assembly_car.ulam\nfn main() -> float { 2.0 }\n",
        )
        .unwrap();

        let library = ExampleLibrary::new(Some(temp_dir.clone()));
        let parts = library.list_part_names();
        assert!(parts.contains("test_part_wheel.ulam"));
        assert!(!parts.contains("test_assembly_car.ulam"));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
