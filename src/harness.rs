use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::bundled_examples::BUNDLED_EXAMPLES;

pub const MAX_HARNESS_STEPS: usize = 6;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HarnessCommand {
    WriteUlamFull(String),
    PatchUlam { search: String, replace: String },
    WriteTodo(String),
    ListExamples,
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
}

impl ExampleLibrary {
    pub fn new(script_directory: Option<PathBuf>) -> Self {
        Self { script_directory }
    }

    pub fn list_names(&self) -> Vec<String> {
        let mut names = BTreeSet::new();
        for (name, _content) in BUNDLED_EXAMPLES {
            names.insert((*name).to_string());
        }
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
                    names.insert(file_name.to_string_lossy().into_owned());
                }
            }
        }
        names.into_iter().collect()
    }

    pub fn load_source(&self, requested_name: &str) -> Option<(String, String)> {
        let sanitized_name = Path::new(requested_name.trim())
            .file_name()?
            .to_string_lossy()
            .into_owned();

        if let Some(directory) = &self.script_directory {
            let local_path = directory.join(&sanitized_name);
            if local_path.is_file()
                && let Ok(content) = std::fs::read_to_string(&local_path)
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

pub fn build_system_prompt(example_names: &[String]) -> String {
    let examples_csv = example_names.join(", ");
    format!(
        "You are an expert in the ulam procedural 3D modeling language.\n\
Always preserve `fn main(seed: int) -> Surface` and valid helper functions.\n\n\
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
3. Updated TODO list (only when present or when tracking multi-step work):\n\
```todo\n\
- [x] done item\n\
- [ ] remaining item\n\
```\n\
4. Read-only inspection / preview commands (one per line):\n\
```tool\n\
list\n\
read <file.ulam> [start-end]\n\
grep <pattern> [file.ulam]\n\
view\n\
```\n\n\
# Available Examples (bundled + local folder)\n\
{examples_csv}\n\n\
If you include `tool` commands, you will receive their output (and rendered image for `view`) in the next turn. \
When you are done, return your final code or patch with no `tool` block."
    )
}

pub fn build_initial_user_prompt(
    script_name: &str,
    current_source: &str,
    todo_content: Option<(&Path, &str)>,
    user_prompt: &str,
) -> String {
    let mut prompt = String::new();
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
            let language_tag = language.trim().to_ascii_lowercase();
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
                        parse_patch_blocks(&block_body, &mut commands);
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
        .any(|command| matches!(command, HarnessCommand::PatchUlam { .. }))
        && assistant_text.contains("<<<SEARCH")
    {
        parse_patch_blocks(assistant_text, &mut commands);
    }

    commands
}

fn parse_patch_blocks(text: &str, commands: &mut Vec<HarnessCommand>) {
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
        commands.push(HarnessCommand::PatchUlam {
            search: search_body.to_string(),
            replace: replace_body.to_string(),
        });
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

pub struct TurnOutcome {
    pub latest_source: String,
    pub wrote_script: bool,
    pub last_model: String,
}

pub fn run_turn(
    history: &mut Vec<HarnessMessage>,
    script_path: &Path,
    initial_source: &str,
    user_prompt: &str,
    image_attachment: Option<CapturedViewImage>,
    library: &ExampleLibrary,
    mut call_model: impl FnMut(&[HarnessMessage]) -> Result<(String, String), String>,
    mut render_view: impl FnMut(&str) -> Result<CapturedViewImage, String>,
    mut on_event: impl FnMut(HarnessEvent),
) -> Result<TurnOutcome, String> {
    if history.is_empty() {
        let system_prompt = build_system_prompt(&library.list_names());
        history.push(HarnessMessage::text("system", system_prompt));
    }

    let script_name = script_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "model.ulam".to_string());
    let existing_todo = read_associated_todo(script_path);
    let user_text = if history.len() == 1 {
        build_initial_user_prompt(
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
    let mut wrote_script = false;
    let mut last_model = String::new();

    for step in 0..MAX_HARNESS_STEPS {
        if step > 0 {
            on_event(HarnessEvent::Status(format!(
                "Agent step {}/{MAX_HARNESS_STEPS}...",
                step + 1
            )));
        }

        let (assistant_text, used_model) = call_model(history)?;
        last_model = used_model;
        history.push(HarnessMessage::text("assistant", assistant_text.clone()));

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
}
