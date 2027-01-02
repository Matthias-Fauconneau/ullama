use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};

use android_activity::AndroidApp;
use notify::{EventKind, RecursiveMode, Watcher};
use ui::{Commands, Context, Event, EventContext, ImageView, Result as UiResult, Widget, int2, size};
use viewer::{LoadOptions, ViewerState, ViewerWidget, VulkanRenderer, cli, model};

use crate::android_intent::{self, IncomingIntent};
use crate::code_overlay::{CodeOverlay, SpeechLanguage, SubmitButtonState};
use crate::harness::{
    self, CapturedViewImage, DocDetailLevel, ExampleLibrary, HarnessEvent, HarnessMessage,
};
use crate::{gemini, openrouter, relay_examples};

const CUBE_GLTF: &[u8] = include_bytes!("../assets/cube.gltf");

const NEW_MODEL_TEMPLATE: &str = r#"#!/usr/bin/env -S ulam common.ulam model.ulam
// New procedural ulam model

fn main(seed: int) -> Surface {
    gridmesh(res_u: 32, res_v: 16, field: fn(u: float, v: float) -> Vertex {
        theta = u * 2.0 * pi;
        phi = v * pi;
        sp = sin(phi);
        (
            position: v3(sp * cos(theta), cos(phi), sp * sin(theta)),
            color: rgb(0.24, 0.56, 0.88),
        )
    }) |> material(roughness: 0.35, metallic: 0.1)
}
"#;

fn next_new_model_path(data_dir: &Path) -> PathBuf {
    for index in 1..10_000 {
        let candidate = data_dir.join(format!("new_{index}.ulam"));
        if !candidate.exists() {
            return candidate;
        }
    }
    data_dir.join("new_model.ulam")
}

fn is_unnamed_new_model(path: &Path) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    if let Some(rest) = stem.strip_prefix("new_") {
        !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit())
    } else {
        false
    }
}

fn slug_from_prompt(prompt: &str) -> String {
    let mut slug = String::new();
    let mut last_underscore = true;
    for ch in prompt.chars() {
        let mapped = match ch.to_ascii_lowercase() {
            'a'..='z' | '0'..='9' => Some(ch.to_ascii_lowercase()),
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' | 'À' | 'Á' | 'Â' | 'Ä' => Some('a'),
            'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' | 'Ê' | 'Ë' => Some('e'),
            'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => Some('i'),
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' | 'Ò' | 'Ó' | 'Ô' | 'Ö' => Some('o'),
            'ù' | 'ú' | 'û' | 'ü' | 'Ù' | 'Ú' | 'Û' | 'Ü' => Some('u'),
            'ç' | 'Ç' => Some('c'),
            'ñ' | 'Ñ' => Some('n'),
            _ => None,
        };
        if let Some(c) = mapped {
            slug.push(c);
            last_underscore = false;
        } else if !last_underscore && !slug.is_empty() {
            slug.push('_');
            last_underscore = true;
        }
        if slug.len() >= 28 {
            break;
        }
    }
    let trimmed = slug.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "model".to_string()
    } else {
        trimmed
    }
}

fn unique_model_path(data_dir: &Path, stem: &str) -> PathBuf {
    let candidate = data_dir.join(format!("{stem}.ulam"));
    if !candidate.exists() {
        return candidate;
    }
    for index in 2..10_000 {
        let next = data_dir.join(format!("{stem}_{index}.ulam"));
        if !next.exists() {
            return next;
        }
    }
    candidate
}

static JNI_BRIDGE: OnceLock<
    Mutex<Option<(mpsc::Sender<BackgroundEvent>, std::os::fd::OwnedFd)>>,
> = OnceLock::new();

fn set_jni_bridge(tx: mpsc::Sender<BackgroundEvent>, trigger: std::os::fd::OwnedFd) {
    let slot = JNI_BRIDGE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some((tx, trigger));
    }
}

fn send_from_jni(event: BackgroundEvent) {
    if let Some(slot) = JNI_BRIDGE.get()
        && let Ok(guard) = slot.lock()
        && let Some((tx, trigger)) = guard.as_ref()
    {
        let _ = tx.send(event);
        let _ = ui::trigger(trigger);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn Java_io_github_matthias_1fauconneau_ullama_UllamaActivity_nativeOnPromptText(
    mut env: jni::EnvUnowned<'_>,
    _class: jni::objects::JClass<'_>,
    text: jni::objects::JString<'_>,
) {
    let _ = env.with_env(|env| -> jni::errors::Result<()> {
        match text.try_to_string(env) {
            Ok(value) => {
                log::info!("nativeOnPromptText len={}", value.len());
                send_from_jni(BackgroundEvent::PromptText(value));
            }
            Err(err) => log::error!("nativeOnPromptText failed: {err}"),
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn Java_io_github_matthias_1fauconneau_ullama_UllamaActivity_nativeOnPromptSubmit(
    mut env: jni::EnvUnowned<'_>,
    _class: jni::objects::JClass<'_>,
    text: jni::objects::JString<'_>,
) {
    let _ = env.with_env(|env| -> jni::errors::Result<()> {
        match text.try_to_string(env) {
            Ok(value) => {
                log::info!("nativeOnPromptSubmit len={}", value.len());
                send_from_jni(BackgroundEvent::PromptSubmit(value));
            }
            Err(err) => log::error!("nativeOnPromptSubmit failed: {err}"),
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn Java_io_github_matthias_1fauconneau_ullama_UllamaActivity_nativeOnSpeechResult(
    mut env: jni::EnvUnowned<'_>,
    _class: jni::objects::JClass<'_>,
    text: jni::objects::JString<'_>,
) {
    let _ = env.with_env(|env| -> jni::errors::Result<()> {
        match text.try_to_string(env) {
            Ok(value) => send_from_jni(BackgroundEvent::SpeechResult(value)),
            Err(err) => log::error!("nativeOnSpeechResult failed: {err}"),
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn Java_io_github_matthias_1fauconneau_ullama_UllamaActivity_nativeOnSpeechCancel(
    _env: jni::EnvUnowned<'_>,
    _class: jni::objects::JClass<'_>,
) {
    send_from_jni(BackgroundEvent::SpeechCancel);
}

#[unsafe(no_mangle)]
pub extern "C" fn Java_io_github_matthias_1fauconneau_ullama_UllamaActivity_nativeOnImageCaptured(
    mut env: jni::EnvUnowned<'_>,
    _class: jni::objects::JClass<'_>,
    jpeg_array: jni::objects::JByteArray<'_>,
) {
    let _ = env.with_env(|env| -> jni::errors::Result<()> {
        let len = jpeg_array.len(env)?;
        if len > 0 {
            let mut buffer = vec![0i8; len];
            jpeg_array.get_region(env, 0, &mut buffer)?;
            let bytes = buffer.into_iter().map(|b| b as u8).collect();
            send_from_jni(BackgroundEvent::ImageCaptured(bytes));
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn Java_io_github_matthias_1fauconneau_ullama_UllamaActivity_nativeOnImageCancel(
    _env: jni::EnvUnowned<'_>,
    _class: jni::objects::JClass<'_>,
) {
    send_from_jni(BackgroundEvent::ImageCancel);
}

#[unsafe(no_mangle)]
pub extern "C" fn Java_io_github_matthias_1fauconneau_ullama_UllamaActivity_nativeOnImeHeightChanged(
    _env: jni::EnvUnowned<'_>,
    _class: jni::objects::JClass<'_>,
    height_px: jni::sys::jint,
) {
    send_from_jni(BackgroundEvent::ImeHeight(height_px.max(0)));
}

#[unsafe(no_mangle)]
pub extern "C" fn Java_io_github_matthias_1fauconneau_ullama_UllamaActivity_nativeOnFontScaleChanged(
    _env: jni::EnvUnowned<'_>,
    _class: jni::objects::JClass<'_>,
    font_scale: jni::sys::jfloat,
) {
    if font_scale.is_finite() && font_scale > 0.0 {
        send_from_jni(BackgroundEvent::FontScale(font_scale));
    }
}

static MODEL_PICKER_OPEN: AtomicBool = AtomicBool::new(false);
static THUMBNAIL_LOADER_ACTIVE: AtomicBool = AtomicBool::new(false);
static THUMBNAIL_LOADER_RUNNING: AtomicBool = AtomicBool::new(false);

const VIEW_MODES: &[cli::RenderMode] = &[
    cli::RenderMode::Lit,
    cli::RenderMode::Clay,
    cli::RenderMode::Albedo,
    cli::RenderMode::Normals,
    cli::RenderMode::UvGrid,
];

fn key_for_render_mode(mode: cli::RenderMode) -> Option<char> {
    match mode {
        cli::RenderMode::Lit => None,
        cli::RenderMode::Clay => Some('k'),
        cli::RenderMode::Albedo => Some('a'),
        cli::RenderMode::Normals => Some('n'),
        cli::RenderMode::UvGrid => Some('u'),
        _ => None,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn Java_io_github_matthias_1fauconneau_ullama_UllamaActivity_nativeOnClipboardText(
    mut env: jni::EnvUnowned<'_>,
    _class: jni::objects::JClass<'_>,
    text: jni::objects::JString<'_>,
) {
    let _ = env.with_env(|env| -> jni::errors::Result<()> {
        match text.try_to_string(env) {
            Ok(value) => send_from_jni(BackgroundEvent::ClipboardText(value)),
            Err(err) => log::error!("nativeOnClipboardText failed: {err}"),
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn Java_io_github_matthias_1fauconneau_ullama_UllamaActivity_nativeOnBackPressed(
    _env: jni::EnvUnowned<'_>,
    _class: jni::objects::JClass<'_>,
) -> jni::sys::jboolean {
    if MODEL_PICKER_OPEN.load(Ordering::Relaxed) {
        return jni::sys::JNI_FALSE;
    }
    send_from_jni(BackgroundEvent::BackPressed);
    jni::sys::JNI_TRUE
}

enum BackgroundEvent {
    GlbReady(PathBuf),
    CompileProgress(f32),
    CompileErrors {
        path: PathBuf,
        errors: Vec<crate::code_overlay::CodeError>,
    },
    ScriptUpdated {
        source: String,
        path: PathBuf,
    },
    ScriptHighlighted {
        path: PathBuf,
        source: String,
        spans: Vec<ulam::highlight::HighlightSpan>,
    },
    TodoUpdated {
        path: PathBuf,
    },
    ConversationUpdated {
        script_path: PathBuf,
        history: Vec<HarnessMessage>,
    },
    TurnFinished,
    ReplayLogUpdated,
    ExamplesSynced {
        updated: Vec<String>,
        removed: Vec<String>,
    },
    ExampleSubmitted {
        ok: bool,
        message: String,
    },
    ThumbnailGlbReady {
        name: String,
        loaded: Box<viewer::model::LoadedModel>,
        cache_path: PathBuf,
    },
    ThumbnailReady {
        name: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    ThumbnailMapped {
        name: String,
        width: u32,
        height: u32,
        mmap: Arc<memmap2::Mmap>,
    },
    ThumbnailCompiling {
        name: String,
    },
    ThumbnailFailed {
        name: String,
        reason: String,
    },
    ApiKeyReady(String),
    PromptText(String),
    PromptSubmit(String),
    SpeechResult(String),
    SpeechCancel,
    ImageCaptured(Vec<u8>),
    ImageCancel,
    ImeHeight(i32),
    FontScale(f32),
    ClipboardText(String),
    BackPressed,
    Status(String),
    Error(String),
}

/// Bundled example source (embedded from the pinned `ulam` checkout by `build.rs`).
fn bundled_example_source(name: &str) -> Option<&'static str> {
    crate::bundled_examples::BUNDLED_EXAMPLES
        .iter()
        .find(|(bundled_name, _)| *bundled_name == name)
        .map(|(_, source)| *source)
}

const PRISTINE_MANIFEST_NAME: &str = ".pristine_examples.json";

fn load_pristine_manifest(data_dir: &Path) -> std::collections::BTreeMap<String, String> {
    std::fs::read_to_string(data_dir.join(PRISTINE_MANIFEST_NAME))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_pristine_manifest(data_dir: &Path, manifest: &std::collections::BTreeMap<String, String>) {
    if let Ok(raw) = serde_json::to_string_pretty(manifest) {
        let _ = std::fs::write(data_dir.join(PRISTINE_MANIFEST_NAME), raw);
    }
}

/// Copies a bundled example to the data directory (the compiler reads scripts from disk)
/// and remembers its hash so the copy can be recognised as unedited later.
fn write_pristine_example_copy(data_dir: &Path, name: &str, source: &str) -> std::io::Result<()> {
    std::fs::write(data_dir.join(name), source)?;
    let mut manifest = load_pristine_manifest(data_dir);
    manifest.insert(name.to_string(), relay_examples::sha256_hex(source.as_bytes()));
    save_pristine_manifest(data_dir, &manifest);
    Ok(())
}

/// Deletes copies of bundled examples that were never edited, so they are re-copied from the
/// current embedded version on next open instead of going stale. Edited copies are kept
/// (and stop being tracked).
///
/// One-time migration: builds before `.pristine_examples.json` existed copied examples
/// without tracking them, and every such copy found on the development devices was verified
/// to be unedited. On the first run with the manifest absent, those legacy copies of bundled
/// examples are removed.
fn remove_unedited_example_copies(data_dir: &Path) {
    let first_run_with_tracking = !data_dir.join(PRISTINE_MANIFEST_NAME).exists();
    let mut manifest = load_pristine_manifest(data_dir);
    for (name, recorded_hash) in std::mem::take(&mut manifest) {
        let path = data_dir.join(&name);
        if let Ok(current) = std::fs::read(&path)
            && relay_examples::sha256_hex(&current) == recorded_hash
        {
            let _ = std::fs::remove_file(&path);
        }
    }
    if first_run_with_tracking {
        for (name, _source) in crate::bundled_examples::BUNDLED_EXAMPLES {
            let _ = std::fs::remove_file(data_dir.join(name));
        }
    }
    save_pristine_manifest(data_dir, &manifest);
}

/// Prepares the data directory.
///
/// Unedited bundled files (`common.ulam`, examples) are never copied to disk: they are
/// resolved from the embedded copy by `ExampleLibrary::load_source`, so they can never go
/// stale. Only the placeholder viewer model and the initial working script (which the
/// compiler reads from disk and the user edits) are created, and only when missing.
fn prepare_data_directory(app: &AndroidApp) -> Result<(PathBuf, PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let dir = app
        .internal_data_path()
        .ok_or("Android internal data path is unavailable")?;
    std::fs::create_dir_all(&dir)?;

    // Migration: older builds copied `common.ulam` here, which shadowed the embedded
    // (current) version with a stale one.
    let _ = std::fs::remove_file(dir.join("common.ulam"));

    let cube_path = dir.join("cube.gltf");
    if !cube_path.exists() {
        std::fs::write(&cube_path, CUBE_GLTF)?;
    }

    remove_unedited_example_copies(&dir);

    let initial_script_path = dir.join("dna.ulam");
    if !initial_script_path.exists()
        && let Some(source) = bundled_example_source("dna.ulam")
    {
        write_pristine_example_copy(&dir, "dna.ulam", source)?;
    }

    Ok((dir, cube_path, initial_script_path))
}

fn cached_glb_path(data_dir: &Path, model_name: &str) -> PathBuf {
    let stem = Path::new(model_name)
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "model".to_string());
    data_dir.join("glbs").join(format!("{stem}.glb"))
}

fn glb_hash_sidecar_path(glb_path: &Path) -> PathBuf {
    glb_path.with_extension("glb.sha256")
}

const CACHE_VERSION: &str = env!("ULLAMA_CACHE_VERSION");

fn ensure_fresh_disk_cache(data_dir: &Path) {
    let thumb_dir = data_dir.join("thumbnails");
    let glbs_dir = data_dir.join("glbs");
    let logs_dir = data_dir.join("logs");
    let stamp_path = thumb_dir.join(".cache_version");
    let matches = std::fs::read_to_string(&stamp_path)
        .ok()
        .is_some_and(|stored| stored.trim() == CACHE_VERSION);
    if matches {
        return;
    }
    log::info!(
        "Invalidating cached GLBs/thumbnails for new build/parser version: {CACHE_VERSION}"
    );
    if let Ok(entries) = std::fs::read_dir(&thumb_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("rgba") {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(&glbs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let _ = std::fs::remove_file(path);
        }
    }
    let _ = std::fs::remove_file(logs_dir.join("failed_thumbnails.txt"));
    let _ = std::fs::create_dir_all(&thumb_dir);
    let _ = std::fs::write(&stamp_path, CACHE_VERSION);
}

fn resolved_modules_sha256(resolved_modules: &[(String, String)]) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    hasher.update(CACHE_VERSION.as_bytes());
    hasher.update(b"\0");
    for (module_name, module_source) in resolved_modules {
        hasher.update(module_name.as_bytes());
        hasher.update(b"\0");
        hasher.update(module_source.as_bytes());
        hasher.update(b"\0");
    }
    format!("{:x}", hasher.finalize())
}

fn try_get_cached_glb(
    data_dir: &Path,
    library: &ExampleLibrary,
    entry_name: &str,
    entry_source: &str,
) -> Option<PathBuf> {
    let glb_path = cached_glb_path(data_dir, entry_name);
    if !glb_path.is_file() {
        return None;
    }
    let expected_hash = std::fs::read_to_string(glb_hash_sidecar_path(&glb_path)).ok()?;
    let resolved_modules = library.resolve_modules_in_memory(entry_name, entry_source).ok()?;
    let actual_hash = resolved_modules_sha256(&resolved_modules);
    if expected_hash.trim() == actual_hash {
        Some(glb_path)
    } else {
        None
    }
}

fn compile_ulam_source_to_glb(
    library: &ExampleLibrary,
    entry_name: &str,
    entry_source: &str,
    glb_path: &Path,
) -> Result<(), String> {
    compile_ulam_source_to_glb_with_progress(
        library,
        entry_name,
        entry_source,
        glb_path,
        |_progress| {},
    )
}

fn extract_code_errors_for_source(
    source: &str,
    active_name: &str,
    error_text: &str,
) -> Vec<crate::code_overlay::CodeError> {
    let mut errors = Vec::new();
    let prefix = format!("{active_name}:");
    for line in error_text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(&prefix) else {
            continue;
        };
        let mut parts = rest.splitn(3, ':');
        let (Some(line_str), Some(col_str), message_opt) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(line_num), Ok(col_num)) = (line_str.parse::<usize>(), col_str.parse::<usize>())
        else {
            continue;
        };
        if line_num == 0 {
            continue;
        }
        let message = message_opt
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or(trimmed)
            .to_string();
        let mut byte_offset = 0usize;
        let mut matched_span = None;
        for (idx, src_line) in source.split('\n').enumerate() {
            if idx + 1 == line_num {
                let col_offset = col_num.saturating_sub(1).min(src_line.len());
                let start = (byte_offset + col_offset).min(source.len());
                let end = (byte_offset + src_line.len()).max((start + 1).min(source.len()));
                if start < end {
                    matched_span = Some(start..end);
                } else {
                    matched_span = Some(0..0);
                }
                break;
            }
            byte_offset += src_line.len() + 1;
        }
        match matched_span {
            Some(span) if !span.is_empty() => {
                errors.push(crate::code_overlay::CodeError { span, message });
            }
            None if !source.is_empty() => {
                errors.push(crate::code_overlay::CodeError {
                    span: 0..1,
                    message,
                });
            }
            _ => {}
        }
    }
    errors
}

fn compile_ulam_source_to_glb_with_progress(
    library: &ExampleLibrary,
    entry_name: &str,
    entry_source: &str,
    glb_path: &Path,
    mut on_progress: impl FnMut(f32),
) -> Result<(), String> {
    use ulam::parser::Parser as _;

    if let Some(parent) = glb_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    on_progress(0.15);
    let resolved_modules = library.resolve_modules_in_memory(entry_name, entry_source)?;
    let source_hash = resolved_modules_sha256(&resolved_modules);
    let mut source_map = ulam::text::SourceMap::new();
    for (module_name, module_source) in resolved_modules {
        source_map.push(module_name, module_source);
    }

    on_progress(0.32);
    let (program, parse_errors) = ulam::parser().parse(source_map.combined()).into_output_errors();
    if !parse_errors.is_empty() {
        let mut details = Vec::new();
        for error in parse_errors.iter().take(10) {
            let span = error.span();
            let (file_name, local_range) = source_map.resolve(span.start..span.end);
            let file_content = source_map
                .files()
                .iter()
                .find(|file| file.id == file_name)
                .map(|file| file.content.as_str())
                .unwrap_or("");
            let byte_offset = local_range.start.min(file_content.len());
            let prefix = &file_content[..byte_offset];
            let line_number = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
            let column_number = prefix
                .rfind('\n')
                .map_or(byte_offset + 1, |idx| byte_offset - idx);
            let line_text = file_content
                .lines()
                .nth(line_number.saturating_sub(1))
                .unwrap_or("")
                .trim_end();
            let conditional_hint = if crate::harness::conditional_assignment_hint(
                source_map.combined(),
                span.end,
            ) {
                "\nHint: Ulam is declarative and expression-based. `if` is an expression: make each branch end with its value, then bind the result once, e.g. `result = if condition { a } else { b };`. Do not assign to an outer variable inside an `if` branch."
            } else {
                ""
            };
            if line_text.is_empty() {
                details.push(format!(
                    "{file_name}:{line_number}:{column_number}: {error}{conditional_hint}"
                ));
            } else {
                details.push(format!(
                    "{file_name}:{line_number}:{column_number}: {error}\n  {line_text}{conditional_hint}"
                ));
            }
        }
        if parse_errors.len() > 10 {
            details.push(format!("... and {} more parse error(s)", parse_errors.len() - 10));
        }
        return Err(details.join("\n\n"));
    }
    let program = program.ok_or_else(|| "parse returned no program".to_string())?;

    on_progress(0.50);
    let mut env = ulam::eval::Environment::new_root();
    env.load_program(&program)
        .map_err(|err| err.format_diagnostic(&source_map))?;
    ulam::builtins::register_std_builtins(&mut env);

    on_progress(0.62);
    let main_args = match env.get("main") {
        Some(ulam::ast::span::Spanned {
            inner: ulam::eval::Value::Function { parameters, .. },
            ..
        }) if parameters.iter().any(|p| p.name.inner == "seed") => {
            vec![ulam::eval::call::EvaluatedArg {
                name: Some(ulam::ast::span::nospan("seed")),
                value: ulam::ast::span::nospan(ulam::eval::Value::Integer(47)),
                span: program.span,
            }]
        }
        _ => Vec::new(),
    };
    let result = env
        .invoke_entry("main", program.span, &main_args)
        .map_err(|err| err.format_diagnostic(&source_map))?;
    let ulam::eval::Value::Surface(mut surface) = result else {
        return Err(format!("expected Surface, got {}", result.type_name()));
    };

    const MOBILE_TRIANGLE_BUDGET: usize = 60_000;
    if surface.triangle_count() > MOBILE_TRIANGLE_BUDGET {
        let original_tris = surface.triangle_count();
        match surface.simplify(0.0, MOBILE_TRIANGLE_BUDGET, 0.05, false) {
            Ok(simplified) => {
                log::info!(
                    "meshoptimizer-rs simplified {entry_name}: {original_tris} -> {} tris",
                    simplified.triangle_count()
                );
                surface = std::rc::Rc::new(simplified);
            }
            Err(err) => {
                log::warn!("meshoptimizer-rs simplify skipped for {entry_name}: {err}");
            }
        }
    }

    on_progress(0.88);
    let tmp_path = glb_path.with_extension("glb.tmp");
    ulam::glb::export_surface_glb_with_metadata(&tmp_path, &surface, None)
        .map_err(|err| format!("glb export failed: {err}"))?;
    std::fs::rename(&tmp_path, glb_path).map_err(|err| format!("rename failed: {err}"))?;
    let _ = std::fs::write(glb_hash_sidecar_path(glb_path), source_hash);
    on_progress(1.0);
    log::info!(
        "JIT compiled {entry_name} -> {} ({} verts, {} tris)",
        glb_path.display(),
        surface.vertex_count(),
        surface.triangle_count()
    );
    Ok(())
}

fn compile_model_glb_sha256(library: &ExampleLibrary, model_name: &str) -> Result<String, String> {
    use sha2::Digest as _;

    let Some((resolved_name, source)) = library.load_source(model_name) else {
        return Err(format!("missing model: {model_name}"));
    };
    let stem = Path::new(&resolved_name)
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dep_check".to_string());
    let temp_glb = std::env::temp_dir().join(format!(
        "ullama-dep-check-{}-{stem}-{}.glb",
        std::process::id(),
        harness::now_unix_ms()
    ));

    let compile_outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        compile_ulam_source_to_glb(library, &resolved_name, &source, &temp_glb)
    }));
    let result = match compile_outcome {
        Ok(Ok(())) => {
            let bytes = std::fs::read(&temp_glb)
                .map_err(|err| format!("failed to read temp GLB for {resolved_name}: {err}"))?;
            let digest = sha2::Sha256::digest(&bytes);
            Ok(format!("{digest:x}"))
        }
        Ok(Err(err)) => Err(err),
        Err(_panic) => Err("panic in compiler".to_string()),
    };
    let _ = std::fs::remove_file(&temp_glb);
    result
}

fn compile_ulam_to_glb(
    script_path: &Path,
    glb_path: &Path,
) -> Result<(), String> {
    let entry_name = script_path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "model.ulam".to_string());
    let entry_source = std::fs::read_to_string(script_path)
        .map_err(|err| format!("failed to read {}: {err}", script_path.display()))?;
    let library = ExampleLibrary::new(script_path.parent().map(Path::to_path_buf));
    compile_ulam_source_to_glb(&library, &entry_name, &entry_source, glb_path)
}

fn render_glb_to_webp(glb_path: &Path) -> Result<CapturedViewImage, String> {
    use base64::Engine as _;

    let load_options = LoadOptions::default();
    let mut headless = viewer::render::HeadlessRenderer::load(glb_path, &load_options)
        .map_err(|err| format!("failed to load GLB for view: {err}"))?;
    let render_options = viewer::render::RenderOptions::default();
    let output = headless
        .render(&render_options)
        .map_err(|err| format!("failed to render view: {err}"))?;
    let image = output.image;
    let width = image.width();
    let height = image.height();
    let rgba_bytes = match image.format {
        viewer::render::CaptureFormat::Rgba8UnormSrgb => image.data,
        _ => {
            return Err("unsupported capture pixel format for WebP view".to_string());
        }
    };

    let mut webp_bytes = Vec::new();
    let encoder = image_webp::WebPEncoder::new(&mut webp_bytes);
    encoder
        .encode(&rgba_bytes, width, height, image_webp::ColorType::Rgba8)
        .map_err(|err| format!("WebP encode failed: {err}"))?;

    Ok(CapturedViewImage {
        mime_type: "image/webp".to_string(),
        base64_data: base64::engine::general_purpose::STANDARD.encode(webp_bytes),
    })
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        format!("panic: {text}")
    } else if let Some(text) = payload.downcast_ref::<String>() {
        format!("panic: {text}")
    } else {
        "panic in compiler".to_string()
    }
}

fn spawn_jit_compile(
    script_path: PathBuf,
    glb_path: PathBuf,
    tx: mpsc::Sender<BackgroundEvent>,
    trigger: std::os::fd::OwnedFd,
) {
    let _ = std::thread::Builder::new()
        .name("jit-compile".to_string())
        .stack_size(THUMBNAIL_WORKER_STACK_BYTES)
        .spawn(move || {
            let entry_name = script_path
                .file_name()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_else(|| "model.ulam".to_string());
            let entry_source = match std::fs::read_to_string(&script_path) {
                Ok(text) => text,
                Err(err) => {
                    let _ = tx.send(BackgroundEvent::Error(format!(
                        "failed to read {}: {err}",
                        script_path.display()
                    )));
                    let _ = ui::trigger(&trigger);
                    return;
                }
            };
            let library = ExampleLibrary::new(script_path.parent().map(Path::to_path_buf));
            let progress_tx = tx.clone();
            let progress_trigger = trigger.try_clone().ok();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                compile_ulam_source_to_glb_with_progress(
                    &library,
                    &entry_name,
                    &entry_source,
                    &glb_path,
                    |progress| {
                        let _ = progress_tx.send(BackgroundEvent::CompileProgress(progress));
                        if let Some(ref tr) = progress_trigger {
                            let _ = ui::trigger(tr);
                        }
                    },
                )
            }));
            let ev = match outcome {
                Ok(Ok(())) => BackgroundEvent::GlbReady(glb_path),
                Ok(Err(err)) => BackgroundEvent::Error(err),
                Err(panic_payload) => BackgroundEvent::Error(panic_payload_message(panic_payload)),
            };
            let _ = tx.send(ev);
            let _ = ui::trigger(&trigger);
        });
}

fn render_loaded_thumbnail_on_context(
    context: &Context,
    _commands: &mut Commands,
    thumbnail_renderer: &mut Option<VulkanRenderer>,
    loaded: viewer::model::LoadedModel,
) -> Result<(u32, u32, Vec<u8>), String> {
    let renderer = match thumbnail_renderer.as_mut() {
        Some(existing) => {
            existing
                .upload_model_immediate(context, loaded)
                .map_err(|err| format!("thumbnail upload failed: {err}"))?;
            existing
        }
        None => {
            let created = VulkanRenderer::new_immediate(context, loaded)
                .map_err(|err| format!("thumbnail renderer init failed: {err}"))?;
            *thumbnail_renderer = Some(created);
            thumbnail_renderer.as_mut().unwrap()
        }
    };

    let Some(bounds) = renderer.model().bounds else {
        return Err("thumbnail model has no bounds".to_string());
    };
    let selected_parts = renderer.model().selected_parts.clone();
    let size = viewer::cli::RenderSize {
        width: 256,
        height: 256,
    };
    let view_angle = viewer::cli::ViewAngle::default();
    let base_fov = viewer::camera::base_fov_from_deg(None);
    let mut transform = viewer::camera::Transform::default();
    let mut projection =
        viewer::camera::Projection::Perspective(viewer::camera::PerspectiveProjection {
            fov: base_fov,
            ..Default::default()
        });
    viewer::camera::reset_projection_zoom(&mut projection, base_fov);
    viewer::camera::frame_camera_for_rotation(
        &bounds,
        &mut transform,
        &mut projection,
        view_angle.camera_rotation(),
        size,
        None,
    );

    let aspect = size.width as f32 / size.height.max(1) as f32;
    let view_mat = transform.view_matrix();
    let view_proj = projection.matrix(aspect) * view_mat;
    let image = renderer
        .render_offscreen(
            context,
            size.width,
            size.height,
            viewer::cli::Msaa::Off,
            viewer::cli::RenderMode::default(),
            view_proj,
            view_mat,
            transform.translation,
            transform.rotation,
            None,
            false,
            viewer::lighting::LightingSettings::default(),
            1.0,
            &selected_parts,
            false,
            None,
            &[],
        )
        .map_err(|err| format!("thumbnail render failed: {err}"))?;

    if image.format != viewer::render::CaptureFormat::Rgba8UnormSrgb {
        return Err(format!("unsupported thumbnail format: {:?}", image.format));
    }
    Ok((image.width(), image.height(), image.data))
}

const THUMBNAIL_WORKER_STACK_BYTES: usize = 16 * 1024 * 1024;
const THUMBNAIL_COMPILE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

fn lower_current_thread_priority() {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    unsafe {
        unsafe extern "C" {
            fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        }
        // PRIO_PROCESS = 0, nice = +15 keeps the UI thread strictly prioritized
        // while still allowing full background throughput when idle.
        let _ = setpriority(0, 0, 15);
    }
}

fn record_failed_thumbnail(
    failed_models: &Arc<Mutex<Vec<(usize, String, String)>>>,
    logs_dir: &Path,
    source_bytes: usize,
    name: &str,
    reason: &str,
) {
    log::warn!("thumbnail_failed bytes={source_bytes} name={name} reason={reason}");
    if let Ok(mut guard) = failed_models.lock() {
        guard.retain(|(_bytes, existing_name, _reason)| existing_name != name);
        guard.push((source_bytes, name.to_string(), reason.to_string()));
        guard.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));

        let mut content = String::new();
        for (bytes, model_name, model_reason) in guard.iter() {
            content.push_str(&format!("{bytes:>7}  {model_name}  {model_reason}\n"));
        }
        let _ = std::fs::create_dir_all(logs_dir);
        let _ = std::fs::write(logs_dir.join("failed_thumbnails.txt"), content);
    }
}

fn spawn_thumbnail_loader(
    data_dir: PathBuf,
    mut items: Vec<String>,
    tx: mpsc::Sender<BackgroundEvent>,
    trigger: std::os::fd::OwnedFd,
) {
    let thumb_dir = data_dir.join("thumbnails");
    let logs_dir = data_dir.join("logs");
    let _ = std::fs::create_dir_all(&thumb_dir);
    let _ = std::fs::create_dir_all(&logs_dir);
    ensure_fresh_disk_cache(&data_dir);
    let _ = std::fs::remove_file(logs_dir.join("failed_thumbnails.txt"));
    let library = ExampleLibrary::new(Some(data_dir.clone()));

    let _ = library;
    THUMBNAIL_LOADER_ACTIVE.store(true, Ordering::Relaxed);
    if THUMBNAIL_LOADER_RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let worker_count = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(2);
    let data_dir_for_sort = data_dir.clone();
    std::thread::Builder::new()
        .name("thumbnail-dispatcher".to_string())
        .spawn(move || {
            lower_current_thread_priority();
            let sort_library = ExampleLibrary::new(Some(data_dir_for_sort.clone()));
            // Prioritize models that already have a cached GLB, then sort by total resolved
            // source size (including dependencies) so simple models pop in before complex assemblies.
            items.sort_by_key(|name| {
                let Some((resolved_name, source)) = sort_library.load_source(name) else {
                    return (2u8, usize::MAX);
                };
                let has_glb =
                    try_get_cached_glb(&data_dir_for_sort, &sort_library, &resolved_name, &source)
                        .is_some();
                let total_bytes = sort_library
                    .resolve_modules_in_memory(&resolved_name, &source)
                    .map(|modules| modules.iter().map(|(_m, s)| s.len()).sum())
                    .unwrap_or_else(|_| source.len());
                (if has_glb { 0u8 } else { 1u8 }, total_bytes)
            });

            if !THUMBNAIL_LOADER_ACTIVE.load(Ordering::Relaxed) {
                THUMBNAIL_LOADER_RUNNING.store(false, Ordering::Release);
                return;
            }

            let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(items)));
            let failed_models: Arc<Mutex<Vec<(usize, String, String)>>> =
                Arc::new(Mutex::new(Vec::new()));
            let remaining_workers = Arc::new(std::sync::atomic::AtomicUsize::new(worker_count));
            log::info!(
                "thumbnail loader starting with {worker_count} workers (16 MiB stack, {}s per-model timeout)",
                THUMBNAIL_COMPILE_TIMEOUT.as_secs()
            );

            let mmap_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let glb_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let failed_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            for worker_index in 0..worker_count {
                let queue = Arc::clone(&queue);
                let failed_models = Arc::clone(&failed_models);
                let mmap_hits = Arc::clone(&mmap_hits);
                let glb_hits = Arc::clone(&glb_hits);
                let failed_count = Arc::clone(&failed_count);
                let data_dir = data_dir.clone();
                let thumb_dir = thumb_dir.clone();
                let logs_dir = logs_dir.clone();
                let tx = tx.clone();
                let Ok(worker_trigger) = trigger.try_clone() else {
                    if remaining_workers.fetch_sub(1, Ordering::AcqRel) == 1 {
                        THUMBNAIL_LOADER_RUNNING.store(false, Ordering::Release);
                    }
                    continue;
                };

                let data_dir_for_cache = data_dir.clone();
                let remaining_workers = Arc::clone(&remaining_workers);
                let _ = std::thread::Builder::new()
                    .name(format!("thumbnail-worker-{worker_index}"))
                    .stack_size(THUMBNAIL_WORKER_STACK_BYTES)
                    .spawn(move || {
                        lower_current_thread_priority();
                        let library = ExampleLibrary::new(Some(data_dir));
                        loop {
                            if !THUMBNAIL_LOADER_ACTIVE.load(Ordering::Relaxed) {
                                break;
                            }
                            let next_name = queue.lock().ok().and_then(|mut guard| guard.pop_front());
                            let Some(name) = next_name else {
                                break;
                            };
                            if name == "common.ulam" {
                                continue;
                            }

                            let stem = Path::new(&name)
                                .file_stem()
                                .map(|value| value.to_string_lossy().into_owned())
                                .unwrap_or_else(|| name.clone());
                            let cache_path = thumb_dir.join(format!("{stem}.rgba"));
                            // Fast zero-copy mmap disk cache hit (invalidated by CACHE_VERSION stamp).
                            if let Ok(file) = std::fs::File::open(&cache_path)
                                && let Ok(mmap) = unsafe { memmap2::Mmap::map(&file) }
                                && mmap.len() >= 8
                            {
                                let width = u32::from_le_bytes([mmap[0], mmap[1], mmap[2], mmap[3]]);
                                let height = u32::from_le_bytes([mmap[4], mmap[5], mmap[6], mmap[7]]);
                                let expected = (width as usize)
                                    .saturating_mul(height as usize)
                                    .saturating_mul(4);
                                if width >= 256 && height >= 256 && mmap.len() == 8 + expected {
                                    mmap_hits.fetch_add(1, Ordering::Relaxed);
                                    let _ = tx.send(BackgroundEvent::ThumbnailMapped {
                                        name,
                                        width,
                                        height,
                                        mmap: Arc::new(mmap),
                                    });
                                    let _ = ui::trigger(&worker_trigger);
                                    continue;
                                }
                            }

                            let Some((resolved_name, source)) = library.load_source(&name) else {
                                let reason = "not found".to_string();
                                record_failed_thumbnail(&failed_models, &logs_dir, 0, &name, &reason);
                                let _ = tx.send(BackgroundEvent::ThumbnailFailed { name, reason });
                                let _ = ui::trigger(&worker_trigger);
                                continue;
                            };
                            let source_bytes = source.len();
                            let glb_cache_path = cached_glb_path(&data_dir_for_cache, &resolved_name);

                            if let Some(hit_glb) =
                                try_get_cached_glb(&data_dir_for_cache, &library, &resolved_name, &source)
                            {
                                match model::load_model(&hit_glb, &LoadOptions::default()) {
                                    Ok(loaded) => {
                                        glb_hits.fetch_add(1, Ordering::Relaxed);
                                        let _ = tx.send(BackgroundEvent::ThumbnailGlbReady {
                                            name,
                                            loaded: Box::new(loaded),
                                            cache_path,
                                        });
                                    }
                                    Err(err) => {
                                        let reason = format!("thumbnail load failed: {err}");
                                        record_failed_thumbnail(&failed_models, &logs_dir, source_bytes, &name, &reason);
                                        let _ = tx.send(BackgroundEvent::ThumbnailFailed { name, reason });
                                    }
                                }
                                let _ = ui::trigger(&worker_trigger);
                                continue;
                            }

                            let _ = tx.send(BackgroundEvent::ThumbnailCompiling { name: name.clone() });
                            let _ = ui::trigger(&worker_trigger);

                            let (done_tx, done_rx) = mpsc::channel();
                            let worker_library =
                                ExampleLibrary::new(library.script_directory().map(Path::to_path_buf));
                            let worker_name = resolved_name.clone();
                            let worker_source = source.clone();
                            let worker_glb = glb_cache_path.clone();
                            let spawn_result = std::thread::Builder::new()
                                .name(format!("thumb-eval-{worker_index}"))
                                .stack_size(THUMBNAIL_WORKER_STACK_BYTES)
                                .spawn(move || {
                                    lower_current_thread_priority();
                                    let outcome =
                                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                            compile_ulam_source_to_glb(
                                                &worker_library,
                                                &worker_name,
                                                &worker_source,
                                                &worker_glb,
                                            )
                                        }));
                                    let _ = done_tx.send(outcome);
                                });

                            if spawn_result.is_err() {
                                let reason = "failed to spawn compile thread".to_string();
                                record_failed_thumbnail(&failed_models, &logs_dir, source_bytes, &name, &reason);
                                let _ = tx.send(BackgroundEvent::ThumbnailFailed { name, reason });
                                let _ = ui::trigger(&worker_trigger);
                                continue;
                            }

                            match done_rx.recv_timeout(THUMBNAIL_COMPILE_TIMEOUT) {
                                Ok(Ok(Ok(()))) => {
                                    match model::load_model(&glb_cache_path, &LoadOptions::default()) {
                                        Ok(loaded) => {
                                            let _ = tx.send(BackgroundEvent::ThumbnailGlbReady {
                                                name,
                                                loaded: Box::new(loaded),
                                                cache_path,
                                            });
                                        }
                                        Err(err) => {
                                            let reason = format!("thumbnail load failed: {err}");
                                            record_failed_thumbnail(
                                                &failed_models,
                                                &logs_dir,
                                                source_bytes,
                                                &name,
                                                &reason,
                                            );
                                            let _ = tx.send(BackgroundEvent::ThumbnailFailed {
                                                name,
                                                reason,
                                            });
                                        }
                                    }
                                }
                                Ok(Ok(Err(err))) => {
                                    record_failed_thumbnail(
                                        &failed_models,
                                        &logs_dir,
                                        source_bytes,
                                        &name,
                                        &err,
                                    );
                                    let _ = std::fs::remove_file(&glb_cache_path);
                                    let _ = std::fs::remove_file(glb_hash_sidecar_path(&glb_cache_path));
                                    let _ = tx.send(BackgroundEvent::ThumbnailFailed {
                                        name,
                                        reason: err,
                                    });
                                }
                                Ok(Err(panic_payload)) => {
                                    let reason = panic_payload_message(panic_payload);
                                    record_failed_thumbnail(
                                        &failed_models,
                                        &logs_dir,
                                        source_bytes,
                                        &name,
                                        &reason,
                                    );
                                    let _ = std::fs::remove_file(&glb_cache_path);
                                    let _ = std::fs::remove_file(glb_hash_sidecar_path(&glb_cache_path));
                                    let _ = tx.send(BackgroundEvent::ThumbnailFailed { name, reason });
                                }
                                Err(_timeout) => {
                                    let reason = format!(
                                        "timeout (>{}s)",
                                        THUMBNAIL_COMPILE_TIMEOUT.as_secs()
                                    );
                                    record_failed_thumbnail(
                                        &failed_models,
                                        &logs_dir,
                                        source_bytes,
                                        &name,
                                        &reason,
                                    );
                                    let _ = std::fs::remove_file(&glb_cache_path);
                                    let _ = std::fs::remove_file(glb_hash_sidecar_path(&glb_cache_path));
                                    let _ = tx.send(BackgroundEvent::ThumbnailFailed { name, reason });
                                }
                            }
                            let _ = ui::trigger(&worker_trigger);
                        }
                        if remaining_workers.fetch_sub(1, Ordering::AcqRel) == 1 {
                            log::info!(
                                "thumbnail loader finished: mmap_hits={} glb_hits={} failed={}",
                                mmap_hits.load(Ordering::Relaxed),
                                glb_hits.load(Ordering::Relaxed),
                                failed_count.load(Ordering::Relaxed),
                            );
                            THUMBNAIL_LOADER_RUNNING.store(false, Ordering::Release);
                        }
                    });
            }
        })
        .ok();
}

fn spawn_examples_sync(
    data_dir: PathBuf,
    tx: mpsc::Sender<BackgroundEvent>,
    trigger: std::os::fd::OwnedFd,
) {
    std::thread::spawn(move || {
        match relay_examples::sync_examples(&data_dir, relay_examples::ORACLE_RELAY_BASE_URL) {
            Ok(summary) => {
                if summary.not_modified {
                    log::info!("examples sync: up to date (304)");
                } else {
                    log::info!(
                        "examples sync: version={} updated={} removed={}",
                        &summary.version[..summary.version.len().min(12)],
                        summary.updated.len(),
                        summary.removed.len()
                    );
                }
                if !summary.updated.is_empty() || !summary.removed.is_empty() {
                    let _ = tx.send(BackgroundEvent::ExamplesSynced {
                        updated: summary.updated,
                        removed: summary.removed,
                    });
                    let _ = ui::trigger(&trigger);
                }
            }
            Err(err) => {
                log::warn!("examples sync failed: {err}");
            }
        }
    });
}

fn spawn_example_submit(
    data_dir: PathBuf,
    script_path: PathBuf,
    source: String,
    tx: mpsc::Sender<BackgroundEvent>,
    trigger: std::os::fd::OwnedFd,
) {
    std::thread::spawn(move || {
        let name = script_path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "model.ulam".to_string());
        let base_sha256 = relay_examples::load_manifest_sha256(&data_dir, &name);
        match relay_examples::submit_example(
            relay_examples::ORACLE_RELAY_BASE_URL,
            &name,
            &source,
            base_sha256.as_deref(),
            None,
        ) {
            Ok(response) => {
                log::info!(
                    "submitted example id={} name={} kind={}",
                    response.id,
                    response.name,
                    response.kind
                );
                let _ = tx.send(BackgroundEvent::ExampleSubmitted {
                    ok: true,
                    message: format!("Submitted {} ({})", response.name, response.kind),
                });
            }
            Err(err) => {
                log::warn!("example submit failed: {err}");
                let _ = tx.send(BackgroundEvent::ExampleSubmitted {
                    ok: false,
                    message: format!("Submit failed: {err}"),
                });
            }
        }
        let _ = ui::trigger(&trigger);
    });
}

fn spawn_oracle_warmup(
    data_dir: PathBuf,
    script_path: PathBuf,
    tx: mpsc::Sender<BackgroundEvent>,
    trigger: std::os::fd::OwnedFd,
) {
    std::thread::spawn(move || {
        let replay_logger = harness::ReplayLogger::open(&data_dir.join("logs"), &script_path);
        let messages = harness::build_warmup_messages();
        replay_logger.record(serde_json::json!({
            "event": "turn_start",
            "script_path": script_path.to_string_lossy(),
            "prompt": "[startup warmup]",
            "has_image": false,
            "source_chars": 0,
        }));
        replay_logger.record(serde_json::json!({
            "event": "model_request",
            "step": 0,
            "provider": "oracle-relay-warmup",
            "message_count": messages.len(),
        }));
        let _ = tx.send(BackgroundEvent::ReplayLogUpdated);
        let _ = ui::trigger(&trigger);

        let (result, latency_ms) = harness::measure_duration(|| {
            openrouter::send_messages_via_oracle_relay_with_usage(&messages)
        });
        match result {
            Ok((content, used_model, usage)) => {
                log::info!(
                    "oracle warmup ok model={used_model} latency_ms={latency_ms} usage={usage:?}"
                );
                replay_logger.record(serde_json::json!({
                    "event": "model_response",
                    "step": 0,
                    "provider": "oracle-relay-warmup",
                    "model": used_model,
                    "ok": true,
                    "latency_ms": latency_ms,
                    "output_chars": content.len(),
                    "usage": usage,
                    "content": content,
                }));
            }
            Err(err) => {
                log::warn!("oracle warmup failed latency_ms={latency_ms}: {err}");
                replay_logger.record(serde_json::json!({
                    "event": "model_response",
                    "step": 0,
                    "provider": "oracle-relay-warmup",
                    "ok": false,
                    "latency_ms": latency_ms,
                    "error": err,
                }));
            }
        }
        let _ = tx.send(BackgroundEvent::ReplayLogUpdated);
        let _ = ui::trigger(&trigger);
    });
}

struct UllamaWidget {
    android_app: AndroidApp,
    data_dir: PathBuf,
    script_path: PathBuf,
    viewer: ViewerWidget,
    model_matches_script: bool,
    render_mode: cli::RenderMode,
    wireframe: bool,
    show_parts: bool,
    cached_runnable_names: Option<Vec<String>>,
    cached_part_assemblies: Option<std::collections::HashMap<String, String>>,
    thumbnail_renderer: Option<VulkanRenderer>,
    pending_thumbnail_glbs: std::collections::VecDeque<(String, Box<viewer::model::LoadedModel>, PathBuf)>,
    overlay: Option<CodeOverlay>,
    bg_tx: mpsc::Sender<BackgroundEvent>,
    bg_rx: mpsc::Receiver<BackgroundEvent>,
    trigger: std::os::fd::OwnedFd,
    api_key: Option<String>,
    gemini_api_key: Option<String>,
    speech_language: SpeechLanguage,
    conversation_histories: std::collections::HashMap<PathBuf, Vec<HarnessMessage>>,
    prompt: String,
    prompt_edit: ui::edit::Edit<'static, 'static>,
    prompt_focused: bool,
    rename_focused: bool,
    builtin_search_focused: bool,
    rename_text: String,
    rename_edit: ui::edit::Edit<'static, 'static>,
    ime_height_px: i32,
    llm_busy: bool,
    llm_wait_start: Option<Instant>,
    llm_round: usize,
    llm_round_start: Option<Instant>,
    llm_round_timings_ms: Vec<u64>,
    llm_estimated_round_ms: u64,
    celebration_start: Option<Instant>,
    celebrate_next_glb: bool,
    busy_model_path: Option<PathBuf>,
    last_llm_status: String,
    pending_model_slug: Option<String>,
    status: String,
    model_choice: openrouter::ModelChoice,
    log_detail_level: harness::LogDetailLevel,
    max_harness_steps: usize,
    last_submitted_sha256: std::collections::HashMap<PathBuf, String>,
    compiler_error_locked_sha256: std::collections::HashMap<PathBuf, String>,
    last_compile_error: Option<(String, String)>,
    open_progress: f32,
    target_open: f32,
    last_reported_drawer_open: bool,
    last_anim_time: Option<Instant>,
    scroll_y: i32,
    dragging_handle: bool,
    drag_start_x: i32,
    drag_start_progress: f32,
    drag_moved: bool,
    dragging_code: bool,
    last_touch_y: i32,
    scroll_velocity_y: f32,
    scroll_residual_y: f32,
    scroll_fling_active: bool,
    last_scroll_sample_time: Option<Instant>,
    code_swipe_start: Option<int2>,
    calm_guard_enabled: bool,
    calm_down_until: Option<Instant>,
    spin_energy: f32,
    last_viewer_motion: Option<(Instant, int2, f32)>,
}

impl UllamaWidget {
    fn start_openrouter_oauth(&mut self) {
        log::info!("Starting OpenRouter OAuth PKCE flow");
        let listener = match std::net::TcpListener::bind("127.0.0.1:0") {
            Ok(l) => l,
            Err(err) => {
                log::error!("OAuth callback bind failed: {err}");
                self.status = format!("ERR: callback bind failed: {err}");
                return;
            }
        };
        let port = match listener.local_addr() {
            Ok(addr) => addr.port(),
            Err(err) => {
                log::error!("OAuth callback addr failed: {err}");
                self.status = format!("ERR: callback addr failed: {err}");
                return;
            }
        };
        match openrouter::generate_pkce_challenge() {
            Ok(pkce) => {
                let url = openrouter::build_auth_url(port, &pkce.challenge);
                log::info!("Opening OpenRouter auth URL with callback port {port}");
                if let Err(err) = android_intent::open_url_in_browser(&self.android_app, &url) {
                    log::error!("Failed to open browser for OpenRouter OAuth: {err}");
                    self.status = format!("ERR: {err}");
                    return;
                }
                let tx = self.bg_tx.clone();
                let Ok(trigger) = self.trigger.try_clone() else {
                    return;
                };
                let dir = self.data_dir.clone();
                let verifier = pkce.verifier;
                std::thread::spawn(move || {
                    match openrouter::wait_for_oauth_callback(listener).and_then(|code| {
                        openrouter::exchange_code_with_retry(
                            &code,
                            &verifier,
                            60,
                            std::time::Duration::from_secs(1),
                        )
                    }) {
                        Ok(key) => {
                            if let Err(err) = openrouter::save_api_key(&dir, &key) {
                                let _ = tx.send(BackgroundEvent::Error(err));
                            } else {
                                let _ = tx.send(BackgroundEvent::ApiKeyReady(key));
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(BackgroundEvent::Error(err));
                        }
                    }
                    let _ = ui::trigger(&trigger);
                });
                self.status = "Authorize OpenRouter in browser...".to_string();
            }
            Err(err) => self.status = format!("ERR: {err}"),
        }
    }

    fn handle_incoming_intent(&mut self, intent: IncomingIntent) -> bool {
        match intent {
            IncomingIntent::OpenRouterCode(code) => {
                if let Ok(verifier) = openrouter::take_pkce_verifier(&self.data_dir) {
                    let tx = self.bg_tx.clone();
                    let Ok(trigger_clone) = self.trigger.try_clone() else {
                        return false;
                    };
                    let dir = self.data_dir.clone();
                    self.status = "Finishing OpenRouter sign-in...".to_string();
                    std::thread::spawn(move || {
                        match openrouter::exchange_code(&code, &verifier) {
                            Ok(key) => {
                                if let Err(err) = openrouter::save_api_key(&dir, &key) {
                                    let _ = tx.send(BackgroundEvent::Error(err));
                                } else {
                                    let _ = tx.send(BackgroundEvent::ApiKeyReady(key));
                                }
                            }
                            Err(err) => {
                                let _ = tx.send(BackgroundEvent::Error(err));
                            }
                        }
                        let _ = ui::trigger(&trigger_clone);
                    });
                    return true;
                }
            }
            IncomingIntent::File { name, bytes } => {
                let lower = name.to_ascii_lowercase();
                let dest = self.data_dir.join(&name);
                if std::fs::write(&dest, &bytes).is_ok() {
                    if lower.ends_with(".glb") || lower.ends_with(".gltf") {
                        let _ = self.bg_tx.send(BackgroundEvent::GlbReady(dest));
                        let _ = ui::trigger(&self.trigger);
                        self.status = format!("Loading {name}...");
                        return true;
                    } else if let Ok(text) = String::from_utf8(bytes) {
                        self.script_path = dest.clone();
                        let spans = ulam::highlight::highlight_to_spans(&text);
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_source(text, spans);
                        }
                        if let Ok(trigger_clone) = self.trigger.try_clone() {
                            spawn_jit_compile(
                                dest,
                                self.script_path.with_extension("glb"),
                                self.bg_tx.clone(),
                                trigger_clone,
                            );
                        }
                        self.status = format!("JIT compiling {name}...");
                        return true;
                    }
                }
            }
            IncomingIntent::SharedText(text) => {
                let trimmed = text.trim();
                if gemini::is_gemini_api_key(trimmed) {
                    match gemini::save_api_key(&self.data_dir, trimmed) {
                        Ok(()) => {
                            self.gemini_api_key = Some(trimmed.to_string());
                            self.status = "Gemini key saved!".to_string();
                        }
                        Err(err) => {
                            self.status = format!("ERR: {err}");
                        }
                    }
                    return true;
                }
                if trimmed.starts_with("sk-or-") && !trimmed.contains('\n') {
                    match openrouter::save_api_key(&self.data_dir, trimmed) {
                        Ok(()) => {
                            self.api_key = Some(trimmed.to_string());
                            self.status = "OpenRouter key saved!".to_string();
                        }
                        Err(err) => {
                            self.status = format!("ERR: {err}");
                        }
                    }
                    return true;
                }
                let dest = self.data_dir.join("shared.ulam");
                if std::fs::write(&dest, &text).is_ok() {
                    self.script_path = dest.clone();
                    let spans = ulam::highlight::highlight_to_spans(&text);
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.set_source(text, spans);
                    }
                    if let Ok(trigger_clone) = self.trigger.try_clone() {
                        spawn_jit_compile(
                            dest,
                            self.script_path.with_extension("glb"),
                            self.bg_tx.clone(),
                            trigger_clone,
                        );
                    }
                    self.status = "JIT compiling shared.ulam...".to_string();
                    return true;
                }
            }
        }
        false
    }

    fn submit_prompt(&mut self) {
        let prompt = self.prompt.trim().to_string();
        if prompt.is_empty() || self.llm_busy {
            return;
        }
        self.submit_request(prompt, None);
    }

    fn is_compiler_error(err: &str) -> bool {
        let lower = err.to_ascii_lowercase();
        lower.contains("failed to jit-compile")
            || lower.contains("cranelift")
            || lower.contains("panicked at")
    }

    fn is_llm_locked_for_active_script(&self) -> bool {
        let Some(locked_hash) = self.compiler_error_locked_sha256.get(&self.script_path) else {
            return false;
        };
        let Some(current_source) = self.overlay.as_ref().map(|o| o.source()) else {
            return false;
        };
        relay_examples::sha256_hex(current_source.as_bytes()) == *locked_hash
    }

    fn start_gemini_setup(&mut self) {
        log::info!("Opening Google AI Studio for Gemini API key setup");
        if let Err(err) =
            android_intent::open_url_in_browser(&self.android_app, "https://aistudio.google.com/apikey")
        {
            self.status = format!("ERR: {err}");
        } else {
            self.status = "Copy Gemini key, then return".to_string();
        }
    }

    fn try_import_api_key_from_clipboard(&mut self) -> bool {
        let Some(text) = android_intent::read_clipboard_text(&self.android_app) else {
            return false;
        };
        self.try_import_api_key_text(&text)
    }

    fn try_import_api_key_text(&mut self, text: &str) -> bool {
        let trimmed = text.trim();
        if gemini::is_gemini_api_key(trimmed)
            && self.gemini_api_key.as_deref() != Some(trimmed)
        {
            if gemini::save_api_key(&self.data_dir, trimmed).is_ok() {
                self.gemini_api_key = Some(trimmed.to_string());
                self.status = "Gemini connected!".to_string();
                log::info!("Imported Gemini API key from clipboard");
                return true;
            }
        } else if trimmed.starts_with("sk-or-")
            && !trimmed.contains('\n')
            && self.api_key.as_deref() != Some(trimmed)
        {
            if openrouter::save_api_key(&self.data_dir, trimmed).is_ok() {
                self.api_key = Some(trimmed.to_string());
                self.status = "OpenRouter connected!".to_string();
                log::info!("Imported OpenRouter API key from clipboard");
                return true;
            }
        }
        false
    }

    fn sync_submit_visibility(&mut self) {
        let Some(current_source) = self.overlay.as_ref().map(|o| o.source().to_string()) else {
            return;
        };
        let current_hash = relay_examples::sha256_hex(current_source.as_bytes());
        let known_hash = self
            .last_submitted_sha256
            .get(&self.script_path)
            .cloned()
            .or_else(|| {
                let name = self
                    .script_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())?;
                let manifest_hash = relay_examples::load_manifest_sha256(&self.data_dir, &name)?;
                self.last_submitted_sha256
                    .insert(self.script_path.clone(), manifest_hash.clone());
                Some(manifest_hash)
            });
        let changed = known_hash.as_deref() != Some(current_hash.as_str());
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_submit_visible(changed);
        }
    }

    fn cancel_model_rename(&mut self) {
        self.rename_focused = false;
        self.rename_text.clear();
        self.rename_edit.clear();
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_rename_text(None);
        }
        android_intent::hide_prompt_keyboard(&self.android_app);
    }

    fn rename_model_files(&mut self, old_path: &Path, new_path: &Path) -> std::io::Result<()> {
        std::fs::rename(old_path, new_path)?;
        let old_name = old_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let new_name = new_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut updated_active_source = None;
        if old_name != new_name {
            let directory = new_path.parent().unwrap_or(self.data_dir.as_path());
            if let Ok(entries) = std::fs::read_dir(directory) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file()
                        || path.extension().and_then(|extension| extension.to_str()) != Some("ulam")
                    {
                        continue;
                    }
                    let Ok(source) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    let updated =
                        ulam::rename_shebang_module_reference(&source, &old_name, &new_name);
                    if updated != source {
                        std::fs::write(&path, updated.clone())?;
                        if self.script_path == old_path && path == new_path {
                            updated_active_source = Some(updated);
                        }
                    }
                }
            }
        }
        for ext in ["glb", "glb.sha256"] {
            let old_sidecar = old_path.with_extension(ext);
            let new_sidecar = new_path.with_extension(ext);
            if old_sidecar.exists() {
                let _ = std::fs::rename(&old_sidecar, &new_sidecar);
            }
        }
        let thumb_dir = self.data_dir.join("thumbnails");
        if let (Some(old_stem), Some(new_stem)) = (
            old_path.file_stem().and_then(|s| s.to_str()),
            new_path.file_stem().and_then(|s| s.to_str()),
        ) {
            let old_thumb = thumb_dir.join(format!("{old_stem}.rgba"));
            let new_thumb = thumb_dir.join(format!("{new_stem}.rgba"));
            if old_thumb.exists() {
                let _ = std::fs::rename(&old_thumb, &new_thumb);
            }
        }
        if let Some(history) = self.conversation_histories.remove(old_path) {
            self.conversation_histories
                .insert(new_path.to_path_buf(), history);
        }
        if self.script_path == old_path {
            if let Some((err_model, _)) = self.last_compile_error.as_mut()
                && *err_model == old_name
            {
                *err_model = new_name.clone();
            }
            self.script_path = new_path.to_path_buf();
            if let Some(overlay) = self.overlay.as_mut() {
                overlay.rename_thumbnail(&old_name, &new_name);
                overlay.set_active_model_highlight(new_name);
                if let Some(updated_source) = updated_active_source {
                    let spans = ulam::highlight::highlight_to_spans(&updated_source);
                    overlay.set_source(updated_source, spans);
                }
            }
        } else if let Some(overlay) = self.overlay.as_mut() {
            overlay.rename_thumbnail(&old_name, &new_name);
        }
        self.cached_runnable_names = None;
        self.cached_part_assemblies = None;
        Ok(())
    }

    fn commit_model_rename(&mut self) {
        self.rename_focused = false;
        android_intent::hide_prompt_keyboard(&self.android_app);
        let raw = self.rename_text.trim().to_string();
        self.rename_text.clear();
        self.rename_edit.clear();
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_rename_text(None);
        }
        if raw.is_empty() {
            return;
        }
        let trimmed_stem = raw.strip_suffix(".ulam").unwrap_or(&raw);
        let slug = slug_from_prompt(trimmed_stem);
        let old_path = self.script_path.clone();
        let parent = old_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.data_dir.clone());
        let new_path = parent.join(format!("{slug}.ulam"));
        if new_path == old_path {
            return;
        }
        if new_path.exists() {
            self.status = format!("Name already exists: {slug}");
            return;
        }
        match self.rename_model_files(&old_path, &new_path) {
            Ok(()) => {
                if self.status.starts_with("Name already exists:") {
                    self.status.clear();
                }
                log::info!(
                    "Renamed model {} -> {}",
                    old_path.display(),
                    new_path.display()
                );
            }
            Err(err) => {
                log::warn!(
                    "Failed to rename {} -> {}: {err}",
                    old_path.display(),
                    new_path.display()
                );
                self.status = format!("Rename failed: {err}");
            }
        }
    }

    /// Moves the open model to `trash/` (recoverable from the Files app), which hides it
    /// from the picker, drops its cached GLB/thumbnail, and reopens the picker.
    fn trash_active_model(&mut self) {
        if self.llm_busy && self.busy_model_path.as_ref() == Some(&self.script_path) {
            self.status = "Busy: wait for the model to finish".to_string();
            return;
        }
        let Some(name) = self
            .script_path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
        else {
            return;
        };
        let trash_directory = self.data_dir.join(harness::TRASH_DIR_NAME);
        if let Err(err) = std::fs::create_dir_all(&trash_directory) {
            self.status = format!("Trash failed: {err}");
            return;
        }
        let trash_path = trash_directory.join(&name);
        let moved = if self.script_path.is_file() {
            std::fs::rename(&self.script_path, &trash_path)
        } else {
            // Bundled/relay example without a local copy: keep its source in the trash.
            let source = ExampleLibrary::new(Some(self.data_dir.clone()))
                .load_source(&name)
                .map(|(_resolved, source)| source)
                .unwrap_or_default();
            std::fs::write(&trash_path, source)
        };
        if let Err(err) = moved {
            log::warn!("Failed to trash {}: {err}", self.script_path.display());
            self.status = format!("Trash failed: {err}");
            return;
        }
        log::info!("Trashed model {} -> {}", self.script_path.display(), trash_path.display());
        for extension in ["glb", "glb.sha256"] {
            let _ = std::fs::remove_file(self.script_path.with_extension(extension));
        }
        let cached_glb = cached_glb_path(&self.data_dir, &name);
        let _ = std::fs::remove_file(glb_hash_sidecar_path(&cached_glb));
        let _ = std::fs::remove_file(&cached_glb);
        if let Some(stem) = self.script_path.file_stem().and_then(|stem| stem.to_str()) {
            let _ = std::fs::remove_file(self.data_dir.join("thumbnails").join(format!("{stem}.rgba")));
        }
        self.conversation_histories.remove(&self.script_path);
        self.cached_runnable_names = None;
        self.cached_part_assemblies = None;
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.remove_thumbnail(&name);
        }
        self.open_model_picker();
    }

    fn open_model_picker(&mut self) {
        if self.cached_runnable_names.is_none() || self.cached_part_assemblies.is_none() {
            let library = ExampleLibrary::new(Some(self.data_dir.clone()));
            self.cached_runnable_names = Some(library.list_runnable_names());
            self.cached_part_assemblies =
                Some(library.list_part_assemblies().into_iter().collect());
        }
        let runnable = self.cached_runnable_names.clone().unwrap_or_default();
        let part_assemblies = self.cached_part_assemblies.clone().unwrap_or_default();
        let items: Vec<String> = runnable
            .iter()
            .filter(|name| self.show_parts || !part_assemblies.contains_key(*name))
            .cloned()
            .collect();
        let active = self
            .script_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_model_picker_with_parts(
                true,
                items,
                part_assemblies,
                self.show_parts,
                active,
            );
        }
        MODEL_PICKER_OPEN.store(true, Ordering::Relaxed);
        self.open_progress = 1.0;
        self.target_open = 1.0;
        self.last_anim_time = None;
        if let Ok(thumb_trigger) = self.trigger.try_clone() {
            spawn_thumbnail_loader(
                self.data_dir.clone(),
                runnable,
                self.bg_tx.clone(),
                thumb_trigger,
            );
        }
    }

    fn format_bug_view_text(&self) -> (String, Option<String>) {
        let active_name = self
            .script_path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "model.ulam".to_string());
        let active_stem = self
            .script_path
            .file_stem()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "model".to_string());
        let mut sections = Vec::new();
        let mut retry_error: Option<String> = None;

        if let Some((model_name, error_message)) = &self.last_compile_error
            && *model_name == active_name
        {
            sections.push(format!(
                "=== COMPILE ERROR ({model_name}) ===\n{error_message}"
            ));
            retry_error = Some(error_message.clone());
        }

        let log_path = self.data_dir.join("logs/harness_replay.jsonl");
        let raw_log = std::fs::read_to_string(&log_path).unwrap_or_default();
        let model_errors = harness::format_model_errors_for_viewer(&raw_log, &active_stem, 200);
        if !model_errors.is_empty() {
            if retry_error.is_none() {
                retry_error = Some(model_errors.clone());
            }
            sections.push(model_errors);
        }

        if sections.is_empty() && self.status.starts_with("ERR: ") {
            let err_detail = self
                .status
                .strip_prefix("ERR: ")
                .unwrap_or(&self.status)
                .to_string();
            sections.push(format!(
                "=== COMPILE ERROR ({active_name}) ===\n{err_detail}"
            ));
            retry_error = Some(err_detail);
        }

        let conversation_log = harness::format_model_log_for_viewer(
            &raw_log,
            &active_stem,
            self.log_detail_level,
            200,
        );
        if !conversation_log.is_empty() {
            sections.push(format!("=== {active_name} ===\n{conversation_log}"));
        }

        if sections.is_empty() {
            (format!("// No errors or logs for {active_name}."), None)
        } else {
            (sections.join("\n\n"), retry_error)
        }
    }

    fn refresh_bug_view_if_open(&mut self) {
        if self
            .overlay
            .as_ref()
            .is_some_and(CodeOverlay::is_log_viewer_open)
        {
            let (formatted, retry_error) = self.format_bug_view_text();
            let llm_locked = self.is_llm_locked_for_active_script();
            if let Some(overlay) = self.overlay.as_mut() {
                overlay.set_log_has_error(retry_error.is_some() && !llm_locked);
                overlay.update_log_text(formatted);
            }
        }
    }

    fn has_api_key(&self) -> bool {
        // The Cloudflare Worker relay is always available as the zero-setup default.
        true
    }

    fn waiting_tip(&self, step: usize) -> &'static str {
        let _ = self.speech_language;
        match step {
            0 => "Round 1/6",
            1 => "Round 2/6",
            2 => "Round 3/6",
            3 => "Round 4/6",
            4 => "Round 5/6",
            _ => "Round 6/6",
        }
    }

    fn submit_request(&mut self, prompt: String, image_jpeg: Option<Vec<u8>>) {
        self.submit_request_with_options(prompt, image_jpeg, self.model_choice, None);
    }

    fn submit_request_with_options(
        &mut self,
        prompt: String,
        image_jpeg: Option<Vec<u8>>,
        model_choice: openrouter::ModelChoice,
        reasoning_effort: Option<&'static str>,
    ) {
        if self.llm_busy {
            return;
        }
        let gemini_api_key = self.gemini_api_key.clone();
        let openrouter_api_key = self.api_key.clone();
        let Some(current_source) = self.overlay.as_ref().map(|o| o.source().to_string()) else {
            return;
        };
        self.llm_busy = true;
        self.llm_wait_start = Some(Instant::now());
        self.llm_round = 1;
        self.llm_round_start = Some(Instant::now());
        self.llm_round_timings_ms.clear();
        let replay_raw =
            std::fs::read_to_string(self.data_dir.join("logs/harness_replay.jsonl"))
                .unwrap_or_default();
        self.llm_estimated_round_ms = harness::estimate_round_latency_ms(
            &replay_raw,
            model_choice.label(),
            reasoning_effort,
            current_source.len() + prompt.len(),
        );
        self.busy_model_path = Some(self.script_path.clone());
        if is_unnamed_new_model(&self.script_path) && self.pending_model_slug.is_none() {
            self.pending_model_slug = Some(slug_from_prompt(&prompt));
        }
        if let Some(overlay) = self.overlay.as_mut() {
            let busy_name = self
                .script_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            overlay.set_busy_model(busy_name);
        }
        self.prompt.clear();
        self.prompt_edit.clear();
        self.prompt_focused = false;
        android_intent::hide_prompt_keyboard(&self.android_app);
        self.status = self.waiting_tip(0).to_string();
        self.last_llm_status = self.status.clone();

        let tx = self.bg_tx.clone();
        let Ok(trigger) = self.trigger.try_clone() else {
            self.llm_busy = false;
            self.llm_wait_start = None;
            self.busy_model_path = None;
            if let Some(overlay) = self.overlay.as_mut() {
                overlay.set_busy_model(None);
            }
            return;
        };
        let data_dir = self.data_dir.clone();
        let max_harness_steps = self.max_harness_steps;
        let script_path = self.script_path.clone();
        let glb_path = script_path.with_extension("glb");
        let mut history = self
            .conversation_histories
            .get(&script_path)
            .cloned()
            .unwrap_or_default();
        let image_attachment = image_jpeg.map(|jpeg_bytes| {
            use base64::Engine as _;
            CapturedViewImage {
                mime_type: "image/jpeg".to_string(),
                base64_data: base64::engine::general_purpose::STANDARD.encode(jpeg_bytes),
            }
        });

        std::thread::spawn(move || {
            let library = ExampleLibrary::new(script_path.parent().map(|path| path.to_path_buf()));
            let replay_logger = harness::ReplayLogger::open(&data_dir.join("logs"), &script_path);
            let turn_start = Instant::now();
            replay_logger.record(serde_json::json!({
                "event": "turn_start",
                "script_path": script_path.to_string_lossy(),
                "prompt": prompt,
                "has_image": image_attachment.is_some(),
                "source_chars": current_source.len(),
            }));

            let last_compiled_source: std::cell::RefCell<Option<String>> =
                std::cell::RefCell::new(None);
            let step_counter = std::cell::Cell::new(0usize);
            let compile_succeeded = std::cell::Cell::new(false);

            let call_model = |messages: &[HarnessMessage]| -> Result<(String, String), String> {
                let step = step_counter.get();
                step_counter.set(step + 1);
                let replay_messages = harness::messages_to_replay_json(messages);

                let try_provider = |provider_name: &str,
                                    call: &dyn Fn() -> Result<
                    (String, String, Option<serde_json::Value>),
                    String,
                >|
                 -> Result<(String, String), String> {
                    replay_logger.record(serde_json::json!({
                        "event": "model_request",
                        "step": step,
                        "provider": provider_name,
                        "message_count": messages.len(),
                        "messages": replay_messages,
                    }));
                    let _ = tx.send(BackgroundEvent::ReplayLogUpdated);
                    let _ = ui::trigger(&trigger);
                    let (result, latency_ms) = harness::measure_duration(call);
                    let mapped = match result {
                        Ok((content, used_model, usage)) => {
                            log::info!(
                                "replay step={step} provider={provider_name} model={used_model} latency_ms={latency_ms} out_chars={} usage={usage:?}",
                                content.len()
                            );
                            replay_logger.record(serde_json::json!({
                                "event": "model_response",
                                "step": step,
                                "provider": provider_name,
                                "model": used_model,
                                "ok": true,
                                "latency_ms": latency_ms,
                                "output_chars": content.len(),
                                "usage": usage,
                                "content": content,
                            }));
                            Ok((content, used_model))
                        }
                        Err(err) => {
                            log::warn!(
                                "replay step={step} provider={provider_name} failed latency_ms={latency_ms}: {err}"
                            );
                            replay_logger.record(serde_json::json!({
                                "event": "model_response",
                                "step": step,
                                "provider": provider_name,
                                "ok": false,
                                "latency_ms": latency_ms,
                                "error": err,
                            }));
                            Err(err)
                        }
                    };
                    let _ = tx.send(BackgroundEvent::ReplayLogUpdated);
                    let _ = ui::trigger(&trigger);
                    mapped
                };

                let call_oracle = || {
                    try_provider("oracle-relay", &|| {
                        openrouter::send_messages_via_oracle_relay_with_options(
                            messages,
                            reasoning_effort,
                        )
                    })
                };
                let call_gemini = |key: &str| {
                    try_provider("gemini", &|| {
                        gemini::send_messages_with_options(
                            key,
                            messages,
                            reasoning_effort,
                            |status_message| {
                                let _ = tx.send(BackgroundEvent::Status(status_message));
                                let _ = ui::trigger(&trigger);
                            },
                        )
                        .map(|(content, model)| (content, model, None))
                    })
                };
                let call_openrouter = |key: &str| {
                    try_provider("openrouter", &|| {
                        openrouter::send_messages_with_options(key, messages, reasoning_effort)
                    })
                };
                let call_cf = |provider: &str| {
                    let label = match provider {
                        "gemini" => "cloudflare-gemini",
                        "openrouter" => "cloudflare-openrouter",
                        _ => "cloudflare-relay",
                    };
                    try_provider(label, &|| {
                        openrouter::send_messages_via_cloudflare_relay_with_options(
                            messages,
                            provider,
                            None,
                            reasoning_effort,
                        )
                    })
                };

                match model_choice {
                    openrouter::ModelChoice::Oracle => call_oracle(),
                    openrouter::ModelChoice::Gemini => {
                        if let Some(ref key) = gemini_api_key {
                            call_gemini(key)
                        } else {
                            call_cf("gemini")
                        }
                    }
                    openrouter::ModelChoice::OpenRouter => {
                        if let Some(ref key) = openrouter_api_key {
                            call_openrouter(key)
                        } else {
                            call_cf("openrouter")
                        }
                    }
                    openrouter::ModelChoice::CloudflareGemini => call_cf("gemini"),
                    openrouter::ModelChoice::CloudflareOpenRouter => call_cf("openrouter"),
                    openrouter::ModelChoice::Auto => {
                        // 1. Oracle LM Studio relay (Qwen) — first choice
                        let mut result = call_oracle();

                        // 2. Gemini fallback (if user configured a key)
                        if result.is_err()
                            && let Some(ref key) = gemini_api_key
                        {
                            let _ = tx.send(BackgroundEvent::Status(format!(
                                "Fallback: asking {}...",
                                gemini::PRIMARY_MODEL
                            )));
                            let _ = ui::trigger(&trigger);
                            result = call_gemini(key);
                        }

                        // 3. OpenRouter fallback (if user configured a key)
                        if result.is_err()
                            && let Some(ref key) = openrouter_api_key
                        {
                            let _ = tx.send(BackgroundEvent::Status(format!(
                                "Fallback: asking {}...",
                                openrouter::PRIMARY_MODEL
                            )));
                            let _ = ui::trigger(&trigger);
                            result = call_openrouter(key);
                        }

                        // 4. Cloudflare Worker relay (last resort)
                        if result.is_err() {
                            let _ = tx.send(BackgroundEvent::Status(
                                "Fallback: asking cloudflare-relay...".to_string(),
                            ));
                            let _ = ui::trigger(&trigger);
                            result = call_cf("auto");
                        }

                        result
                    }
                }
            };

            let render_view = |latest_source: &str| -> Result<CapturedViewImage, String> {
                let needs_compile = last_compiled_source.borrow().as_deref() != Some(latest_source)
                    || !glb_path.is_file();
                if needs_compile {
                    std::fs::write(&script_path, latest_source)
                        .map_err(|err| format!("write failed: {err}"))?;
                    let (compile_result, compile_latency_ms) =
                        harness::measure_duration(|| {
                            let entry_name = script_path
                                .file_name()
                                .map(|value| value.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "model.ulam".to_string());
                            let library =
                                ExampleLibrary::new(script_path.parent().map(Path::to_path_buf));
                            let progress_tx = tx.clone();
                            let progress_trigger = trigger.try_clone().ok();
                            compile_ulam_source_to_glb_with_progress(
                                &library,
                                &entry_name,
                                latest_source,
                                &glb_path,
                                move |progress| {
                                    let _ =
                                        progress_tx.send(BackgroundEvent::CompileProgress(progress));
                                    if let Some(ref trig) = progress_trigger {
                                        let _ = ui::trigger(trig);
                                    }
                                },
                            )
                        });
                    replay_logger.record(serde_json::json!({
                        "event": "jit_compile",
                        "reason": "view",
                        "ok": compile_result.is_ok(),
                        "latency_ms": compile_latency_ms,
                        "error": compile_result.as_ref().err(),
                    }));
                    compile_result?;
                    *last_compiled_source.borrow_mut() = Some(latest_source.to_string());
                    let _ = tx.send(BackgroundEvent::GlbReady(glb_path.clone()));
                    let _ = ui::trigger(&trigger);
                }
                let (view_result, view_latency_ms) =
                    harness::measure_duration(|| render_glb_to_webp(&glb_path));
                replay_logger.record(serde_json::json!({
                    "event": "view_rendered",
                    "ok": view_result.is_ok(),
                    "latency_ms": view_latency_ms,
                    "base64_len": view_result.as_ref().ok().map(|image| image.base64_data.len()),
                    "error": view_result.as_ref().err(),
                }));
                view_result
            };

            let on_event = |event: HarnessEvent| match event {
                HarnessEvent::Status(status) => {
                    let _ = tx.send(BackgroundEvent::Status(status));
                    let _ = ui::trigger(&trigger);
                }
                HarnessEvent::ScriptWritten(new_source) => {
                    if let Err(err) = std::fs::write(&script_path, &new_source) {
                        let _ = tx.send(BackgroundEvent::Error(format!("write failed: {err}")));
                        let _ = ui::trigger(&trigger);
                        return;
                    }
                    let _ = tx.send(BackgroundEvent::ScriptUpdated {
                        source: new_source.clone(),
                        path: script_path.clone(),
                    });
                    let _ = tx.send(BackgroundEvent::Status("building_3d".to_string()));
                    let _ = ui::trigger(&trigger);
                    let (compile_result, compile_latency_ms) =
                        harness::measure_duration(|| {
                            let entry_name = script_path
                                .file_name()
                                .map(|value| value.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "model.ulam".to_string());
                            let library =
                                ExampleLibrary::new(script_path.parent().map(Path::to_path_buf));
                            let progress_tx = tx.clone();
                            let progress_trigger = trigger.try_clone().ok();
                            compile_ulam_source_to_glb_with_progress(
                                &library,
                                &entry_name,
                                &new_source,
                                &glb_path,
                                move |progress| {
                                    let _ =
                                        progress_tx.send(BackgroundEvent::CompileProgress(progress));
                                    if let Some(ref trig) = progress_trigger {
                                        let _ = ui::trigger(trig);
                                    }
                                },
                            )
                        });
                    compile_succeeded.set(compile_result.is_ok());
                    replay_logger.record(serde_json::json!({
                        "event": "script_written",
                        "source_chars": new_source.len(),
                        "compile_ok": compile_result.is_ok(),
                        "compile_latency_ms": compile_latency_ms,
                        "error": compile_result.as_ref().err(),
                    }));
                    match compile_result {
                        Ok(()) => {
                            *last_compiled_source.borrow_mut() = Some(new_source);
                            let _ = tx.send(BackgroundEvent::GlbReady(glb_path.clone()));
                        }
                        Err(err) => {
                            let _ = tx.send(BackgroundEvent::Error(err));
                        }
                    }
                    let _ = ui::trigger(&trigger);
                }
                HarnessEvent::DependencyWritten {
                    path,
                    name,
                    content,
                } => {
                    let write_result = std::fs::write(&path, &content);
                    replay_logger.record(serde_json::json!({
                        "event": "dependency_written",
                        "name": name,
                        "path": path.to_string_lossy(),
                        "ok": write_result.is_ok(),
                        "chars": content.len(),
                    }));
                    if let Err(err) = write_result {
                        log::warn!("dependency write failed for {name}: {err}");
                    } else {
                        let _ = tx.send(BackgroundEvent::Status(format!(
                            "Updated shared {name}"
                        )));
                    }
                    let _ = ui::trigger(&trigger);
                }
                HarnessEvent::TodoWritten { path, content } => {
                    let write_result = std::fs::write(&path, &content);
                    replay_logger.record(serde_json::json!({
                        "event": "todo_written",
                        "path": path.to_string_lossy(),
                        "ok": write_result.is_ok(),
                        "chars": content.len(),
                    }));
                    match write_result {
                        Ok(()) => {
                            let _ = tx.send(BackgroundEvent::TodoUpdated { path });
                        }
                        Err(err) => {
                            log::warn!("TODO write failed: {err}");
                        }
                    }
                    let _ = ui::trigger(&trigger);
                }
            };

            let verify_dep = |working_library: &ExampleLibrary,
                              dependency_name: &str,
                              new_source: &str,
                              active_script_name: &str|
             -> Result<Vec<String>, String> {
                let (verify_result, verify_latency_ms) = harness::measure_duration(|| {
                    harness::verify_dependency_edit(
                        working_library,
                        dependency_name,
                        new_source,
                        active_script_name,
                        compile_model_glb_sha256,
                    )
                });
                replay_logger.record(serde_json::json!({
                    "event": "dependency_verified",
                    "dependency": dependency_name,
                    "ok": verify_result.is_ok(),
                    "latency_ms": verify_latency_ms,
                    "dependent_count": verify_result.as_ref().ok().map(Vec::len),
                    "error": verify_result.as_ref().err(),
                }));
                verify_result
            };

            let outcome = harness::run_turn_with_dep_verifier_and_steps(
                &mut history,
                &script_path,
                &current_source,
                &prompt,
                image_attachment,
                &library,
                max_harness_steps,
                call_model,
                render_view,
                verify_dep,
                on_event,
            );
            let total_latency_ms = turn_start.elapsed().as_millis() as u64;
            replay_logger.record(serde_json::json!({
                "event": "turn_end",
                "ok": outcome.is_ok(),
                "total_latency_ms": total_latency_ms,
                "steps": step_counter.get(),
                "wrote_script": outcome.as_ref().ok().map(|turn| turn.wrote_script),
                "last_model": outcome.as_ref().ok().map(|turn| turn.last_model.clone()),
                "error": outcome.as_ref().err(),
            }));
            log::info!(
                "replay turn_end total_latency_ms={total_latency_ms} steps={} log={}",
                step_counter.get(),
                replay_logger.path().display()
            );

            // Once the model writes a script that compiles successfully, drop
            // past error-feedback turns so they do not pollute later context.
            if outcome.is_ok()
                && outcome.as_ref().ok().is_some_and(|turn| turn.wrote_script)
                && compile_succeeded.get()
            {
                harness::drop_error_turns(&mut history);
            }

            let _ = tx.send(BackgroundEvent::ConversationUpdated {
                script_path: script_path.clone(),
                history,
            });
            let _ = tx.send(BackgroundEvent::TurnFinished);

            match outcome {
                Ok(_turn) => {
                    // No jargon status like "Updated (oracle-relay)"; the particle burst
                    // and live compilation progress communicate success visually.
                }
                Err(err) => {
                    let hint = if gemini_api_key.is_none() && err.contains("429") {
                        " (share a Gemini AIza... key as backup)"
                    } else {
                        ""
                    };
                    let _ = tx.send(BackgroundEvent::Error(format!("{err}{hint}")));
                }
            }
            let _ = ui::trigger(&trigger);
        });
    }
}

impl Widget for UllamaWidget {
    fn paint(
        &mut self,
        context: &Context,
        commands: &mut Commands,
        target: Arc<ImageView>,
        size: size,
        offset: int2,
    ) -> UiResult {
        if MODEL_PICKER_OPEN.load(Ordering::Relaxed)
            && let Some((name, loaded, cache_path)) = self.pending_thumbnail_glbs.pop_front()
        {
            match render_loaded_thumbnail_on_context(
                context,
                commands,
                &mut self.thumbnail_renderer,
                *loaded,
            ) {
                Ok((width, height, rgba)) => {
                    let mut cache_bytes = Vec::with_capacity(8 + rgba.len());
                    cache_bytes.extend_from_slice(&width.to_le_bytes());
                    cache_bytes.extend_from_slice(&height.to_le_bytes());
                    cache_bytes.extend_from_slice(&rgba);
                    let tmp_path = cache_path.with_extension("rgba.tmp");
                    if std::fs::write(&tmp_path, cache_bytes).is_ok() {
                        let _ = std::fs::rename(&tmp_path, &cache_path);
                    }
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.set_thumbnail(name, width, height, rgba);
                    }
                }
                Err(err) => {
                    log::warn!("thumbnail render failed for {name}: {err}");
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.set_thumbnail_failed(name, err);
                    }
                }
            }
            if !self.pending_thumbnail_glbs.is_empty() {
                let _ = ui::trigger(&self.trigger);
            }
        }
        if let Some(until) = self.calm_down_until {
            if Instant::now() >= until {
                self.calm_down_until = None;
                self.spin_energy = 0.0;
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.set_calm_down_active(false);
                }
            } else {
                let _ = ui::trigger(&self.trigger);
            }
        }
        if self.llm_busy {
            let start = *self.llm_wait_start.get_or_insert_with(Instant::now);
            let round_start = *self.llm_round_start.get_or_insert(start);
            let phase = (start.elapsed().as_secs_f32() / 1.8).fract();
            let round_elapsed_ms = round_start.elapsed().as_millis() as u64;
            let est_ms = self.llm_estimated_round_ms.max(1_500);
            let fraction = (round_elapsed_ms as f32 / est_ms as f32).clamp(0.03, 0.96);
            let mut label = format!(
                "Round {}/{}  {:.1}s / ~{:.1}s",
                self.llm_round.clamp(1, harness::MAX_HARNESS_STEPS),
                harness::MAX_HARNESS_STEPS,
                round_elapsed_ms as f32 / 1000.0,
                est_ms as f32 / 1000.0
            );
            if !self.llm_round_timings_ms.is_empty() {
                let prev: Vec<String> = self
                    .llm_round_timings_ms
                    .iter()
                    .enumerate()
                    .map(|(i, ms)| format!("{}: {:.1}s", i + 1, *ms as f32 / 1000.0))
                    .collect();
                label.push_str(&format!("  [{}]", prev.join(", ")));
            }
            if let Some(overlay) = self.overlay.as_mut() {
                overlay.set_llm_waiting_phase(Some(phase));
                overlay.set_llm_progress(Some(fraction), Some(label));
            }
            let _ = ui::trigger(&self.trigger);
        } else {
            self.llm_wait_start = None;
            self.llm_round_start = None;
            if let Some(overlay) = self.overlay.as_mut() {
                overlay.set_llm_waiting_phase(None);
                overlay.set_llm_progress(None, None);
            }
        }
        if let Some(start) = self.celebration_start {
            let elapsed = start.elapsed().as_secs_f32();
            if elapsed >= 1.15 {
                self.celebration_start = None;
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.set_celebration_phase(None);
                }
            } else {
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.set_celebration_phase(Some(elapsed / 1.15));
                }
                let _ = ui::trigger(&self.trigger);
            }
        }
        if !self.model_matches_script {
            if let Some(overlay) = self.overlay.as_mut() {
                overlay.set_clear_background(true);
            }
        } else if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_clear_background(false);
        }
        if self.model_matches_script {
            self.viewer
                .paint(context, commands, target.clone(), size, offset)?;
        }
        let has_key = self.has_api_key();
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.set_opaque_backdrop(!self.model_matches_script);
            overlay.paint(
                context,
                commands,
                target,
                size,
                self.open_progress,
                self.scroll_y,
                &self.status,
                &self.prompt,
                has_key,
                self.prompt_focused,
                self.ime_height_px,
            )?;
            if overlay.is_dirty() {
                let _ = ui::trigger(&self.trigger);
            }
        }
        Ok(())
    }

    fn event(
        &mut self,
        context: &Context,
        commands: &mut Commands,
        size: size,
        event_context: &mut EventContext,
        event: &Event,
    ) -> UiResult<bool> {
        let mut need_paint = false;

        if let Event::Idle = event {
            let drawer_animating =
                !self.dragging_handle && (self.open_progress - self.target_open).abs() > 0.002;
            let fling_animating = self.scroll_fling_active && !self.dragging_code;
            if drawer_animating || fling_animating {
                let now = Instant::now();
                let dt = self
                    .last_anim_time
                    .map_or(1.0 / 60.0, |prev| now.duration_since(prev).as_secs_f32())
                    .clamp(0.001, 0.05);
                self.last_anim_time = Some(now);
                let mut still_animating = false;

                if drawer_animating {
                    let factor = 1.0 - (-dt * 16.0).exp();
                    self.open_progress += (self.target_open - self.open_progress) * factor;
                    if (self.open_progress - self.target_open).abs() <= 0.002 {
                        self.open_progress = self.target_open;
                    } else {
                        still_animating = true;
                    }
                    need_paint = true;
                }

                if fling_animating {
                    let delta_f = self.scroll_velocity_y * dt + self.scroll_residual_y;
                    let delta_px = delta_f.round() as i32;
                    self.scroll_residual_y = delta_f - delta_px as f32;
                    let mut hit_boundary = false;
                    if delta_px != 0 {
                        let log_open = self
                            .overlay
                            .as_ref()
                            .is_some_and(CodeOverlay::is_log_viewer_open);
                        let model_picker_open = self
                            .overlay
                            .as_ref()
                            .is_some_and(CodeOverlay::is_model_picker_open);
                        if model_picker_open {
                            hit_boundary = true;
                        } else if log_open {
                            if let Some(overlay) = self.overlay.as_mut() {
                                if !overlay.scroll_log(delta_px, size.y) {
                                    hit_boundary = true;
                                }
                            } else {
                                hit_boundary = true;
                            }
                        } else {
                            let max_scroll =
                                self.overlay.as_ref().map_or(0, |o| o.max_scroll_y(size.y));
                            let next_scroll = (self.scroll_y + delta_px).clamp(0, max_scroll);
                            if next_scroll == self.scroll_y {
                                hit_boundary = true;
                            } else {
                                self.scroll_y = next_scroll;
                            }
                        }
                        need_paint = true;
                    }
                    self.scroll_velocity_y *= (-dt * 4.5).exp();
                    if hit_boundary || self.scroll_velocity_y.abs() < 35.0 {
                        self.scroll_fling_active = false;
                        self.scroll_velocity_y = 0.0;
                        self.scroll_residual_y = 0.0;
                    } else {
                        still_animating = true;
                    }
                }

                if !still_animating {
                    self.last_anim_time = None;
                }
                return Ok(need_paint);
            } else {
                self.last_anim_time = None;
            }
        }

        if let Event::Stale = event {
            if let Some(intent) = android_intent::consume_incoming_intent(&self.android_app) {
                need_paint |= self.handle_incoming_intent(intent);
            }
            need_paint |= self.try_import_api_key_from_clipboard();
        }

        if let Event::Trigger = event {
            while let Ok(msg) = self.bg_rx.try_recv() {
                match msg {
                    BackgroundEvent::GlbReady(glb_path) => {
                        let mut options = cli::parse([glb_path.clone().into_os_string()])?;
                        if size.x > 0 && size.y > 0 {
                            options.size = cli::RenderSize {
                                width: size.x,
                                height: size.y,
                            };
                        }
                        let load_options = LoadOptions::from(&options);
                        let loaded = model::load_model(&glb_path, &load_options)
                            .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;
                        let state = ViewerState::new(
                            options,
                            loaded.bounds,
                            loaded.selected_parts.clone(),
                        );
                        let renderer = VulkanRenderer::new(context, commands, loaded)?;

                        let (_tx, rx) = mpsc::channel();
                        let mut watcher =
                            notify::recommended_watcher(|_: notify::Result<notify::Event>| {}).ok();
                        if let Some(w) = watcher.as_mut() {
                            let _ = w.watch(&glb_path, RecursiveMode::NonRecursive);
                        }
                        self.viewer = ViewerWidget::new(renderer, state, glb_path, rx, watcher);
                        if let Some(key) = key_for_render_mode(self.render_mode) {
                            let _ = self.viewer.event(
                                context,
                                commands,
                                size,
                                event_context,
                                &Event::Key(key),
                            );
                        }
                        if self.wireframe {
                            let _ = self.viewer.event(
                                context,
                                commands,
                                size,
                                event_context,
                                &Event::Key('w'),
                            );
                        }
                        if !self.llm_busy {
                            self.status.clear();
                        }
                        if self.celebrate_next_glb {
                            self.celebrate_next_glb = false;
                            self.celebration_start = Some(Instant::now());
                            self.status.clear();
                        }
                        self.model_matches_script = true;
                        self.last_compile_error = None;
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_loading_model(None);
                            overlay.set_code_errors(Vec::new());
                        }
                        self.refresh_bug_view_if_open();
                        need_paint = true;
                    }
                    BackgroundEvent::CompileErrors { path, errors } => {
                        if path == self.script_path
                            && let Some(overlay) = self.overlay.as_mut()
                        {
                            overlay.set_code_errors(errors);
                            need_paint = true;
                        }
                    }
                    BackgroundEvent::CompileProgress(progress) => {
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_loading_progress(progress);
                            need_paint = true;
                        }
                    }
                    BackgroundEvent::ScriptHighlighted {
                        path,
                        source,
                        spans,
                    } => {
                        if path == self.script_path
                            && let Some(overlay) = self.overlay.as_mut()
                        {
                            overlay.set_source(source, spans);
                            need_paint = true;
                        }
                    }
                    BackgroundEvent::ScriptUpdated { source, path } => {
                        let model_name = path
                            .file_name()
                            .map(|value| value.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "model.ulam".to_string());
                        self.script_path = path;
                        self.celebrate_next_glb = true;
                        let spans = ulam::highlight::highlight_to_spans(&source);
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_active_model_highlight(model_name.clone());
                            overlay.set_source(source, spans);
                            overlay.set_loading_model(Some(model_name));
                            overlay.set_submit_state(SubmitButtonState::Idle);
                        }
                        self.sync_submit_visibility();
                        need_paint = true;
                    }
                    BackgroundEvent::TodoUpdated { path } => {
                        if let Some(name) = path.file_name() {
                            self.status = format!("Updated {}", name.to_string_lossy());
                        }
                        need_paint = true;
                    }
                    BackgroundEvent::ConversationUpdated {
                        script_path,
                        history,
                    } => {
                        self.conversation_histories.insert(script_path, history);
                    }
                    BackgroundEvent::TurnFinished => {
                        self.llm_busy = false;
                        self.llm_wait_start = None;
                        self.last_llm_status.clear();
                        if let Some(old_path) = self.busy_model_path.take()
                            && let Some(slug) = self.pending_model_slug.take()
                            && is_unnamed_new_model(&old_path)
                            && old_path.exists()
                        {
                            let new_path = unique_model_path(&self.data_dir, &slug);
                            let _ = self.rename_model_files(&old_path, &new_path);
                        }
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_busy_model(None);
                        }
                        self.refresh_bug_view_if_open();
                        need_paint = true;
                    }
                    BackgroundEvent::ReplayLogUpdated => {
                        if self
                            .overlay
                            .as_ref()
                            .is_some_and(CodeOverlay::is_log_viewer_open)
                        {
                            self.refresh_bug_view_if_open();
                            need_paint = true;
                        }
                    }
                    BackgroundEvent::ExamplesSynced { updated, removed } => {
                        let count = updated.len() + removed.len();
                        if count > 0 && !self.llm_busy {
                            self.status = format!(
                                "Synced {} example{}",
                                updated.len(),
                                if updated.len() == 1 { "" } else { "s" }
                            );
                        }
                        if self
                            .overlay
                            .as_ref()
                            .is_some_and(CodeOverlay::is_model_picker_open)
                        {
                            self.open_model_picker();
                        }
                        need_paint = true;
                    }
                    BackgroundEvent::ExampleSubmitted { ok, message } => {
                        if ok
                            && let Some(source) = self.overlay.as_ref().map(|o| o.source().to_string())
                        {
                            let hash = relay_examples::sha256_hex(source.as_bytes());
                            self.last_submitted_sha256
                                .insert(self.script_path.clone(), hash);
                        }
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_submit_state(if ok {
                                SubmitButtonState::Success
                            } else {
                                SubmitButtonState::Failed
                            });
                        }
                        self.sync_submit_visibility();
                        if !self.llm_busy {
                            self.status = message;
                        }
                        need_paint = true;
                    }
                    BackgroundEvent::ThumbnailGlbReady {
                        name,
                        loaded,
                        cache_path,
                    } => {
                        self.pending_thumbnail_glbs
                            .push_back((name, loaded, cache_path));
                        need_paint = true;
                    }
                    BackgroundEvent::ThumbnailReady {
                        name,
                        width,
                        height,
                        rgba,
                    } => {
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_thumbnail(name, width, height, rgba);
                            need_paint = true;
                        }
                        self.refresh_bug_view_if_open();
                    }
                    BackgroundEvent::ThumbnailMapped {
                        name,
                        width,
                        height,
                        mmap,
                    } => {
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_thumbnail_mapped(name, width, height, mmap);
                            need_paint = true;
                        }
                        self.refresh_bug_view_if_open();
                    }
                    BackgroundEvent::ThumbnailCompiling { name } => {
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_thumbnail_compiling(name);
                            need_paint = true;
                        }
                        self.refresh_bug_view_if_open();
                    }
                    BackgroundEvent::ThumbnailFailed { name, reason } => {
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_thumbnail_failed(name, reason);
                            need_paint = true;
                        }
                        self.refresh_bug_view_if_open();
                    }
                    BackgroundEvent::FontScale(font_scale) => {
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_font_scale(font_scale);
                            need_paint = true;
                        }
                    }
                    BackgroundEvent::ApiKeyReady(key) => {
                        self.api_key = Some(key);
                        self.status = "OpenRouter connected!".to_string();
                        need_paint = true;
                    }
                    BackgroundEvent::PromptText(text) => {
                        if self.builtin_search_focused {
                            if let Some(overlay) = self.overlay.as_mut() {
                                overlay.set_builtin_search(text);
                            }
                        } else if self.rename_focused {
                            self.rename_edit.set_text(text.clone());
                            self.rename_text = text;
                            if let Some(overlay) = self.overlay.as_mut() {
                                overlay.set_rename_text(Some(self.rename_text.clone()));
                            }
                        } else {
                            self.prompt_edit.set_text(text.clone());
                            self.prompt = text;
                        }
                        need_paint = true;
                    }
                    BackgroundEvent::PromptSubmit(text) => {
                        if self.builtin_search_focused {
                            if let Some(overlay) = self.overlay.as_mut() {
                                overlay.set_builtin_search(text);
                            }
                            self.builtin_search_focused = false;
                            android_intent::hide_prompt_keyboard(&self.android_app);
                        } else if self.rename_focused {
                            self.rename_edit.set_text(text.clone());
                            self.rename_text = text;
                            self.commit_model_rename();
                        } else {
                            self.prompt_edit.set_text(text.clone());
                            self.prompt = text;
                            self.prompt_focused = false;
                            self.submit_prompt();
                        }
                        need_paint = true;
                    }
                    BackgroundEvent::SpeechResult(text) => {
                        self.prompt_edit.set_text(text.clone());
                        self.prompt = text;
                        self.prompt_focused = true;
                        self.status = "Voice captured — press Enter or edit".to_string();
                        android_intent::show_prompt_keyboard(&self.android_app, &self.prompt);
                        need_paint = true;
                    }
                    BackgroundEvent::SpeechCancel => {
                        if self.status == "Listening..." {
                            self.status.clear();
                            need_paint = true;
                        }
                    }
                    BackgroundEvent::ImageCaptured(jpeg_bytes) => {
                        log::info!("Sending captured photo ({} bytes) to VLM", jpeg_bytes.len());
                        let prompt = if self.prompt.trim().is_empty() {
                            "Recreate the main object in this photo as a colorful procedural 3D ulam model."
                                .to_string()
                        } else {
                            self.prompt.trim().to_string()
                        };
                        self.submit_request(prompt, Some(jpeg_bytes));
                        need_paint = true;
                    }
                    BackgroundEvent::ImageCancel => {
                        if self.status == "Camera..." {
                            self.status.clear();
                            need_paint = true;
                        }
                    }
                    BackgroundEvent::ImeHeight(height_px) => {
                        if self.ime_height_px != height_px {
                            self.ime_height_px = height_px;
                            need_paint = true;
                        }
                    }
                    BackgroundEvent::ClipboardText(text) => {
                        need_paint |= self.try_import_api_key_text(&text);
                    }
                    BackgroundEvent::BackPressed => {
                        log::info!("handling BackPressed");
                        let log_open = self
                            .overlay
                            .as_ref()
                            .is_some_and(CodeOverlay::is_log_viewer_open);
                        if self.builtin_search_focused {
                            self.builtin_search_focused = false;
                            android_intent::hide_prompt_keyboard(&self.android_app);
                            need_paint = true;
                        } else if log_open {
                            if let Some(overlay) = self.overlay.as_mut() {
                                overlay.set_log_viewer(false, String::new());
                            }
                            need_paint = true;
                        } else if self.rename_focused {
                            self.cancel_model_rename();
                            need_paint = true;
                        } else if self.prompt_focused {
                            self.prompt_focused = false;
                            android_intent::hide_prompt_keyboard(&self.android_app);
                            need_paint = true;
                        } else {
                            self.open_model_picker();
                            need_paint = true;
                        }
                    }
                    BackgroundEvent::Status(msg) => {
                        if let Some(rest) = msg.strip_prefix("step:") {
                            let step_num = rest
                                .split('/')
                                .next()
                                .and_then(|s| s.parse::<usize>().ok())
                                .unwrap_or(1)
                                .clamp(1, harness::MAX_HARNESS_STEPS);
                            if let Some(prev_start) = self.llm_round_start.replace(Instant::now())
                                && step_num > self.llm_round
                            {
                                self.llm_round_timings_ms
                                    .push(prev_start.elapsed().as_millis() as u64);
                            }
                            self.llm_round = step_num;
                            let tip = self.waiting_tip(step_num.saturating_sub(1)).to_string();
                            self.last_llm_status = tip.clone();
                            self.status = tip;
                        } else if msg == "finishing" || msg == "building_3d" {
                            let tip = self.waiting_tip(5).to_string();
                            self.last_llm_status = tip.clone();
                            self.status = tip;
                        } else if msg.starts_with("Fallback: asking ") {
                            let tip = format!("{} (fallback)", self.waiting_tip(self.llm_round.saturating_sub(1)));
                            self.last_llm_status = tip.clone();
                            self.status = tip;
                        } else {
                            self.status = msg;
                        }
                        need_paint = true;
                    }
                    BackgroundEvent::Error(err) => {
                        log::error!("ullama background error: {err}");
                        let active_name = self
                            .script_path
                            .file_name()
                            .map(|value| value.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "model.ulam".to_string());
                        let code_errors = self
                            .overlay
                            .as_ref()
                            .map(|overlay| {
                                extract_code_errors_for_source(
                                    overlay.source(),
                                    &active_name,
                                    &err,
                                )
                            })
                            .unwrap_or_default();
                        self.last_compile_error = Some((active_name, err.clone()));
                        if Self::is_compiler_error(&err) {
                            let source_opt = self
                                .overlay
                                .as_ref()
                                .map(|overlay| overlay.source().to_string())
                                .or_else(|| std::fs::read_to_string(&self.script_path).ok());
                            if let Some(source) = source_opt {
                                let source_hash = relay_examples::sha256_hex(source.as_bytes());
                                self.compiler_error_locked_sha256
                                    .insert(self.script_path.clone(), source_hash.clone());
                                let already_submitted = self
                                    .last_submitted_sha256
                                    .get(&self.script_path)
                                    .map(String::as_str)
                                    == Some(source_hash.as_str());
                                if !already_submitted {
                                    self.last_submitted_sha256
                                        .insert(self.script_path.clone(), source_hash);
                                    if let Ok(trigger) = self.trigger.try_clone() {
                                        spawn_example_submit(
                                            self.data_dir.clone(),
                                            self.script_path.clone(),
                                            source,
                                            self.bg_tx.clone(),
                                            trigger,
                                        );
                                    }
                                }
                            }
                        }
                        self.llm_busy = false;
                        self.llm_wait_start = None;
                        self.busy_model_path = None;
                        self.last_llm_status.clear();
                        self.status = format!("ERR: {err}");
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_code_errors(code_errors);
                            overlay.set_busy_model(None);
                            overlay.set_loading_failed(true);
                        }
                        self.refresh_bug_view_if_open();
                        need_paint = true;
                    }
                }
            }
        }

        let is_open = self.open_progress > 0.5;
        if is_open != self.last_reported_drawer_open {
            self.last_reported_drawer_open = is_open;
            android_intent::set_drawer_open(&self.android_app, is_open);
        }
        if let Event::Key(ch) = event
            && self.builtin_search_focused
        {
            match ch {
                '\n' => {
                    self.builtin_search_focused = false;
                    android_intent::hide_prompt_keyboard(&self.android_app);
                    return Ok(true);
                }
                '⎋' | '\x1b' => {
                    self.builtin_search_focused = false;
                    android_intent::hide_prompt_keyboard(&self.android_app);
                    return Ok(true);
                }
                '\x08' | '\x7f' | '⌫' => {
                    let query = self
                        .overlay
                        .as_ref()
                        .map_or_else(String::new, |o| o.builtin_search_text().to_string());
                    let next = query
                        .chars()
                        .take(query.chars().count().saturating_sub(1))
                        .collect::<String>();
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.set_builtin_search(next.clone());
                    }
                    android_intent::sync_prompt_keyboard_text(&self.android_app, &next);
                    return Ok(true);
                }
                _ => return Ok(true),
            }
        }
        if let Event::Key(ch) = event
            && self.rename_focused
        {
            match ch {
                '\n' => {
                    self.commit_model_rename();
                    return Ok(true);
                }
                '⎋' | '\x1b' => {
                    self.cancel_model_rename();
                    return Ok(true);
                }
                '\x08' | '\x7f' | '⌫' => {
                    let _ = self.rename_edit.event(size, ui::vector::xy { x: 0, y: 0 }, event_context, &Event::Key('⌫'));
                    self.rename_text = self.rename_edit.text().to_string();
                    android_intent::sync_prompt_keyboard_text(&self.android_app, &self.rename_text);
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.set_rename_text(Some(self.rename_text.clone()));
                    }
                    return Ok(true);
                }
                _ => {
                    // Android's TextWatcher handles character and composition edits.
                    return Ok(true);
                }
            }
        }
        if let Event::Key(ch) = event
            && self.prompt_focused
        {
            match ch {
                '\n' => {
                    self.submit_prompt();
                    return Ok(true);
                }
                '⎋' | '\x1b' => {
                    self.prompt_focused = false;
                    android_intent::hide_prompt_keyboard(&self.android_app);
                    return Ok(true);
                }
                '\x08' | '\x7f' | '⌫' => {
                    let _ = self.prompt_edit.event(size, ui::vector::xy { x: 0, y: 0 }, event_context, &Event::Key('⌫'));
                    self.prompt = self.prompt_edit.text().to_string();
                    android_intent::sync_prompt_keyboard_text(&self.android_app, &self.prompt);
                    return Ok(true);
                }
                _ => {
                    // Android's TextWatcher handles character and composition edits.
                    return Ok(true);
                }
            }
        }

        if let Event::Button {
            position,
            button: 0,
            state,
        } = event
        {
            if *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_code_toggle_hit(position.x, position.y)
            {
                let next_open = !is_open;
                self.target_open = if next_open { 1.0 } else { 0.0 };
                if !next_open {
                    self.prompt_focused = false;
                    android_intent::hide_prompt_keyboard(&self.android_app);
                    if let Some(overlay) = self.overlay.as_mut()
                        && overlay.is_model_picker_open()
                    {
                        overlay.set_model_picker(false, Vec::new(), String::new());
                    }
                    MODEL_PICKER_OPEN.store(false, Ordering::Relaxed);
                    THUMBNAIL_LOADER_ACTIVE.store(false, Ordering::Relaxed);
                }
                self.last_anim_time = Some(Instant::now());
                return Ok(true);
            }
            if *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_language_hit(position.x, position.y)
            {
                self.speech_language = self.speech_language.next();
                let _ = std::fs::write(
                    self.data_dir.join("speech_language.txt"),
                    self.speech_language.bcp47(),
                );
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.set_speech_language(self.speech_language);
                }
                return Ok(true);
            }
            if *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_view_mode_hit(position.x, position.y)
            {
                let current_index = VIEW_MODES
                    .iter()
                    .position(|mode| *mode == self.render_mode)
                    .unwrap_or(0);
                let previous_mode = self.render_mode;
                let next_mode = VIEW_MODES[(current_index + 1) % VIEW_MODES.len()];
                self.render_mode = next_mode;
                let key_to_send =
                    key_for_render_mode(next_mode).or_else(|| key_for_render_mode(previous_mode));
                if let Some(key) = key_to_send {
                    let _ = self.viewer.event(
                        context,
                        commands,
                        size,
                        event_context,
                        &Event::Key(key),
                    );
                }
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.set_view_mode(self.render_mode, self.wireframe);
                }
                return Ok(true);
            }
            if *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_wireframe_hit(position.x, position.y)
            {
                self.wireframe = !self.wireframe;
                let _ = self.viewer.event(
                    context,
                    commands,
                    size,
                    event_context,
                    &Event::Key('w'),
                );
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.set_view_mode(self.render_mode, self.wireframe);
                }
                return Ok(true);
            }
            if *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_parts_hit(position.x, position.y)
            {
                self.show_parts = !self.show_parts;
                self.open_model_picker();
                return Ok(true);
            }
            if *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_models_hit(position.x, position.y)
            {
                let next_open = if !is_open {
                    true
                } else {
                    !overlay.is_model_picker_open()
                };
                if next_open {
                    self.open_model_picker();
                } else {
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.set_model_picker(false, Vec::new(), String::new());
                    }
                    MODEL_PICKER_OPEN.store(false, Ordering::Relaxed);
                    THUMBNAIL_LOADER_ACTIVE.store(false, Ordering::Relaxed);
                }
                return Ok(true);
            }
            if is_open
                && *state != 0
                && let Some(selected_name) = self.overlay.as_ref().and_then(|overlay| {
                    overlay.hit_test_model_item(size, self.open_progress, position.x, position.y)
                })
            {
                if selected_name == crate::code_overlay::NEW_MODEL_ITEM {
                    let new_path = next_new_model_path(&self.data_dir);
                    let new_name = new_path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let new_source = NEW_MODEL_TEMPLATE.replacen("model.ulam", &new_name, 1);
                    if std::fs::write(&new_path, &new_source).is_ok() {
                        self.script_path = new_path.clone();
                        self.cached_runnable_names = None;
                        self.cached_part_assemblies = None;
                        let source = new_source;
                        let spans = ulam::highlight::highlight_to_spans(&source);
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_active_model_highlight(new_name);
                            overlay.set_source(source, spans);
                            overlay.set_model_picker(false, Vec::new(), String::new());
                        }
                        MODEL_PICKER_OPEN.store(false, Ordering::Relaxed);
                        self.last_compile_error = None;
                        self.scroll_y = 0;
                        self.scroll_fling_active = false;
                        self.scroll_velocity_y = 0.0;
                        self.scroll_residual_y = 0.0;
                        self.prompt.clear();
                        self.status = "New model — JIT compiling starter sphere...".to_string();
                        if let Ok(trigger_clone) = self.trigger.try_clone() {
                            spawn_jit_compile(
                                new_path.clone(),
                                new_path.with_extension("glb"),
                                self.bg_tx.clone(),
                                trigger_clone,
                            );
                        }
                    }
                    return Ok(true);
                }
                let library = ExampleLibrary::new(Some(self.data_dir.clone()));
                if let Some((resolved_name, source)) = library.load_source(&selected_name) {
                    let target_path = self.data_dir.join(&resolved_name);
                    if !target_path.exists() {
                        let _ = write_pristine_example_copy(&self.data_dir, &resolved_name, &source);
                    }
                    self.script_path = target_path.clone();
                    self.model_matches_script = false;
                    self.last_compile_error = None;
                    self.scroll_y = 0;
                    self.scroll_fling_active = false;
                    self.scroll_velocity_y = 0.0;
                    self.scroll_residual_y = 0.0;
                    if self.llm_busy && self.busy_model_path.as_ref() == Some(&target_path) {
                        if !self.last_llm_status.is_empty() {
                            self.status = self.last_llm_status.clone();
                        }
                    } else {
                        self.status.clear();
                    }
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.set_active_model_highlight(resolved_name.clone());
                        overlay.set_code_errors(Vec::new());
                        overlay.set_model_picker(false, Vec::new(), String::new());
                        overlay.set_loading_model(Some(resolved_name.clone()));
                        overlay.set_submit_state(SubmitButtonState::Idle);
                    }
                    self.sync_submit_visibility();
                    MODEL_PICKER_OPEN.store(false, Ordering::Relaxed);
                    THUMBNAIL_LOADER_ACTIVE.store(false, Ordering::Relaxed);

                    // Highlight code off the tap frame so the highlight + thumbnail appear immediately.
                    if let Ok(hl_trigger) = self.trigger.try_clone() {
                        let hl_tx = self.bg_tx.clone();
                        let hl_path = target_path.clone();
                        let hl_source = source.clone();
                        std::thread::spawn(move || {
                            let spans = ulam::highlight::highlight_to_spans(&hl_source);
                            let _ = hl_tx.send(BackgroundEvent::ScriptHighlighted {
                                path: hl_path,
                                source: hl_source,
                                spans,
                            });
                            let _ = ui::trigger(&hl_trigger);
                        });
                    }

                    if let Some(cached_glb) =
                        try_get_cached_glb(&self.data_dir, &library, &resolved_name, &source)
                    {
                        let _ = self.bg_tx.send(BackgroundEvent::GlbReady(cached_glb));
                        let _ = ui::trigger(&self.trigger);
                    } else {
                        let output_glb = cached_glb_path(&self.data_dir, &resolved_name);
                        if let Ok(trigger_clone) = self.trigger.try_clone() {
                            spawn_jit_compile(
                                target_path,
                                output_glb,
                                self.bg_tx.clone(),
                                trigger_clone,
                            );
                        }
                    }
                }
                return Ok(true);
            }
            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_submit_hit(position.x, position.y)
            {
                if overlay.submit_state() != SubmitButtonState::Uploading {
                    let source = overlay.source().to_string();
                    let script_path = self.script_path.clone();
                    if let Ok(submit_trigger) = self.trigger.try_clone() {
                        if let Some(overlay_mut) = self.overlay.as_mut() {
                            overlay_mut.set_submit_state(SubmitButtonState::Uploading);
                        }
                        self.status = "Submitting model...".to_string();
                        spawn_example_submit(
                            self.data_dir.clone(),
                            script_path,
                            source,
                            self.bg_tx.clone(),
                            submit_trigger,
                        );
                    }
                }
                return Ok(true);
            }
            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_log_model_hit(position.x, position.y)
            {
                self.model_choice = self.model_choice.next();
                if let Some(overlay_mut) = self.overlay.as_mut() {
                    overlay_mut.set_log_model_label(self.model_choice.label());
                }
                return Ok(true);
            }
            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_log_steps_hit(position.x, position.y)
            {
                self.max_harness_steps = harness::next_harness_step_option(self.max_harness_steps);
                if let Err(err) =
                    harness::save_max_harness_steps(&self.data_dir, self.max_harness_steps)
                {
                    log::warn!("{err}");
                }
                if let Some(overlay_mut) = self.overlay.as_mut() {
                    overlay_mut.set_log_max_steps(self.max_harness_steps);
                }
                return Ok(true);
            }
            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_log_detail_hit(position.x, position.y)
            {
                self.log_detail_level = self.log_detail_level.next();
                let bars = match self.log_detail_level {
                    harness::LogDetailLevel::Errors => 1,
                    harness::LogDetailLevel::Summary => 2,
                    harness::LogDetailLevel::Full => 3,
                };
                let (formatted, retry_error) = self.format_bug_view_text();
                let llm_locked = self.is_llm_locked_for_active_script();
                if let Some(overlay_mut) = self.overlay.as_mut() {
                    overlay_mut.set_log_detail_bars(bars);
                    overlay_mut.set_log_has_error(retry_error.is_some() && !llm_locked);
                    overlay_mut.update_log_text(formatted);
                }
                return Ok(true);
            }
            if is_open
                && *state != 0
                && !self.llm_busy
                && !self.is_llm_locked_for_active_script()
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_log_high_retry_hit(position.x, position.y)
            {
                let (_formatted, retry_error) = self.format_bug_view_text();
                if let Some(error_detail) = retry_error {
                    let follow_up = format!(
                        "The previous code failed to compile/evaluate with this error:\n{error_detail}\n\n\
                         Think step by step carefully about the ulam syntax, types, variable scopes, and geometry before editing. \
                         Fix the root cause completely and make sure every variable and function call matches existing definitions."
                    );
                    self.submit_request_with_options(
                        follow_up,
                        None,
                        self.model_choice,
                        Some("high"),
                    );
                    self.refresh_bug_view_if_open();
                }
                return Ok(true);
            }
            if is_open
                && *state != 0
                && !self.llm_busy
                && !self.is_llm_locked_for_active_script()
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_log_retry_hit(position.x, position.y)
            {
                let (_formatted, retry_error) = self.format_bug_view_text();
                if let Some(error_detail) = retry_error {
                    let follow_up = format!(
                        "The previous code failed to compile/evaluate with this error:\n{error_detail}\nPlease fix it."
                    );
                    self.submit_request(follow_up, None);
                    self.refresh_bug_view_if_open();
                }
                return Ok(true);
            }
            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_builtin_search_hit(position.x, position.y)
            {
                self.builtin_search_focused = true;
                android_intent::show_prompt_keyboard(
                    &self.android_app,
                    overlay.builtin_search_text(),
                );
                return Ok(true);
            }
            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_builtins_hit(position.x, position.y)
            {
                let next_open = !overlay.is_builtin_docs_open();
                if !next_open && self.builtin_search_focused {
                    self.builtin_search_focused = false;
                    android_intent::hide_prompt_keyboard(&self.android_app);
                }
                let formatted = if next_open {
                    harness::format_builtin_docs(DocDetailLevel::Signatures)
                } else {
                    String::new()
                };
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.set_builtin_docs_viewer(next_open, formatted);
                }
                if next_open {
                    MODEL_PICKER_OPEN.store(false, Ordering::Relaxed);
                    THUMBNAIL_LOADER_ACTIVE.store(false, Ordering::Relaxed);
                }
                return Ok(true);
            }
            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_bug_hit(position.x, position.y)
            {
                let next_open = !overlay.is_log_viewer_open();
                let (formatted, retry_error) = if next_open {
                    self.format_bug_view_text()
                } else {
                    (String::new(), None)
                };
                let llm_locked = self.is_llm_locked_for_active_script();
                let max_harness_steps = self.max_harness_steps;
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.set_log_max_steps(max_harness_steps);
                    overlay.set_log_has_error(retry_error.is_some() && !llm_locked);
                    overlay.set_log_viewer(next_open, formatted);
                }
                if next_open {
                    MODEL_PICKER_OPEN.store(false, Ordering::Relaxed);
                    THUMBNAIL_LOADER_ACTIVE.store(false, Ordering::Relaxed);
                }
                return Ok(true);
            }

            if is_open
                && *state != 0
                && self.gemini_api_key.is_none()
                && self.status.contains("429")
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_status_hit(size, self.open_progress, position.x, position.y)
            {
                self.start_gemini_setup();
                return Ok(true);
            }

            if is_open
                && *state != 0
                && !self.llm_busy
                && !self.is_llm_locked_for_active_script()
                && self.status.starts_with("ERR: ")
                && !self.status.contains("429")
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_status_hit(size, self.open_progress, position.x, position.y)
            {
                let error_detail = self
                    .status
                    .strip_prefix("ERR: ")
                    .unwrap_or(&self.status)
                    .to_string();
                let follow_up = format!(
                    "The previous code failed to compile/evaluate with this error:\n{error_detail}\nPlease fix it."
                );
                self.submit_request(follow_up, None);
                return Ok(true);
            }

            if *state != 0
                && self.has_api_key()
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_camera_hit(size, self.open_progress, position.x, position.y)
            {
                if let Err(err) = android_intent::start_camera_capture(&self.android_app) {
                    self.status = format!("Camera unavailable: {err}");
                } else {
                    self.status = "Camera...".to_string();
                }
                return Ok(true);
            }

            if *state != 0
                && self.has_api_key()
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_mic_hit(size, self.open_progress, position.x, position.y)
            {
                if let Err(err) = android_intent::start_speech_recognition(
                    &self.android_app,
                    "Describe the ulam edit",
                    self.speech_language.bcp47(),
                ) {
                    self.status = format!("Speech unavailable: {err}");
                } else {
                    self.status = "Listening...".to_string();
                }
                return Ok(true);
            }

            if *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_prompt_hit(size, self.open_progress, position.x, position.y)
            {
                if !self.has_api_key() {
                    self.start_openrouter_oauth();
                } else if !self.prompt_focused {
                    self.target_open = 1.0;
                    self.open_progress = 1.0;
                    self.prompt_focused = true;
                    android_intent::show_prompt_keyboard(&self.android_app, &self.prompt);
                }
                return Ok(true);
            }

            if !self.prompt_focused
                && let Some(overlay) = self.overlay.as_ref()
            {
                let near_right_edge = !is_open && position.x >= size.x as i32 - 80;
                let near_left_edge = is_open && position.x <= 120;
                let on_handle =
                    overlay.is_handle_hit(size, self.open_progress, position.x, position.y);
                if *state != 0 && (on_handle || near_right_edge || near_left_edge) {
                    self.dragging_handle = true;
                    self.drag_start_x = position.x;
                    self.drag_start_progress = self.open_progress;
                    self.drag_moved = false;
                    self.last_anim_time = None;
                    return Ok(need_paint);
                }
            }
            if self.dragging_handle && *state == 0 {
                self.dragging_handle = false;
                if !self.drag_moved {
                    self.target_open = if self.target_open < 0.5 { 1.0 } else { 0.0 };
                } else {
                    let threshold = if self.drag_start_progress < 0.5 {
                        0.25
                    } else {
                        0.80
                    };
                    self.target_open = if self.open_progress >= threshold { 1.0 } else { 0.0 };
                }
                if self.target_open < 0.5 {
                    self.prompt_focused = false;
                    android_intent::hide_prompt_keyboard(&self.android_app);
                    if let Some(overlay) = self.overlay.as_mut()
                        && overlay.is_model_picker_open()
                    {
                        overlay.set_model_picker(false, Vec::new(), String::new());
                    }
                    MODEL_PICKER_OPEN.store(false, Ordering::Relaxed);
                    THUMBNAIL_LOADER_ACTIVE.store(false, Ordering::Relaxed);
                }
                self.last_anim_time = Some(Instant::now());
                return Ok(true);
            }
            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_trash_hit(size, self.open_progress, position.x, position.y)
            {
                self.trash_active_model();
                return Ok(true);
            }
            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_model_name_hit(size, self.open_progress, position.x, position.y)
            {
                if self.prompt_focused {
                    self.prompt_focused = false;
                }
                if !self.rename_focused {
                    let stem = self
                        .script_path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.rename_text = stem.clone();
                    self.rename_edit.set_text(stem);
                    self.rename_focused = true;
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.set_rename_text(Some(self.rename_text.clone()));
                    }
                    android_intent::show_prompt_keyboard(&self.android_app, &self.rename_text);
                }
                return Ok(true);
            }

            if is_open {
                if *state != 0 {
                    if self.rename_focused {
                        self.cancel_model_rename();
                        need_paint = true;
                    }
                    if self.prompt_focused {
                        self.prompt_focused = false;
                        android_intent::hide_prompt_keyboard(&self.android_app);
                        need_paint = true;
                    }
                    self.dragging_code = true;
                    self.last_touch_y = position.y;
                    self.code_swipe_start = Some(*position);
                    self.scroll_fling_active = false;
                    self.scroll_velocity_y = 0.0;
                    self.scroll_residual_y = 0.0;
                    self.last_scroll_sample_time = Some(Instant::now());
                } else {
                    if let Some(start) = self.code_swipe_start.take()
                        && (position.x - start.x).abs() <= 24
                        && (position.y - start.y).abs() <= 24
                        && let Some(overlay) = self.overlay.as_mut()
                        && overlay.handle_code_tap(size, self.open_progress, position.x, position.y)
                    {
                        need_paint = true;
                    } else if self.dragging_code {
                        let now = Instant::now();
                        let stale_sample = self
                            .last_scroll_sample_time
                            .is_none_or(|prev| now.duration_since(prev).as_secs_f32() > 0.12);
                        if !stale_sample && self.scroll_velocity_y.abs() > 120.0 {
                            self.scroll_fling_active = true;
                            self.scroll_residual_y = 0.0;
                            self.last_anim_time = Some(now);
                            need_paint = true;
                        } else {
                            self.scroll_velocity_y = 0.0;
                            self.scroll_residual_y = 0.0;
                        }
                    }
                    self.dragging_code = false;
                    self.last_scroll_sample_time = None;
                }
                return Ok(need_paint);
            }
        }

        if self.dragging_handle
            && let Event::Motion { position, buttons } = event
        {
            if (buttons & 1) != 0 {
                let dx = self.drag_start_x - position.x;
                if dx.abs() > 10 {
                    self.drag_moved = true;
                }
                let span = self
                    .overlay
                    .as_ref()
                    .map_or(size.x as f32, |o| (size.x as i32 - o.handle_width()).max(1) as f32);
                self.open_progress = (self.drag_start_progress + dx as f32 / span).clamp(0.0, 1.0);
                return Ok(true);
            }
            self.dragging_handle = false;
            let threshold = if self.drag_start_progress < 0.5 {
                0.25
            } else {
                0.80
            };
            self.target_open = if self.open_progress >= threshold { 1.0 } else { 0.0 };
            self.last_anim_time = Some(Instant::now());
            return Ok(true);
        }

        if is_open
            && let Event::Motion { position, buttons } = event
        {
            if self.dragging_code && (buttons & 1) != 0 {
                if let Some(start) = self.code_swipe_start
                    && position.x - start.x > 90
                    && (position.x - start.x).abs() * 2 > (position.y - start.y).abs() * 3
                {
                    self.target_open = 0.0;
                    self.prompt_focused = false;
                    android_intent::hide_prompt_keyboard(&self.android_app);
                    if let Some(overlay) = self.overlay.as_mut()
                        && overlay.is_model_picker_open()
                    {
                        overlay.set_model_picker(false, Vec::new(), String::new());
                    }
                    MODEL_PICKER_OPEN.store(false, Ordering::Relaxed);
                    THUMBNAIL_LOADER_ACTIVE.store(false, Ordering::Relaxed);
                    self.dragging_code = false;
                    self.code_swipe_start = None;
                    self.last_anim_time = Some(Instant::now());
                    return Ok(true);
                }
                let now = Instant::now();
                let dy = position.y - self.last_touch_y;
                self.last_touch_y = position.y;
                if let Some(prev) = self.last_scroll_sample_time {
                    let dt = now.duration_since(prev).as_secs_f32();
                    if dt > 0.001 && dt < 0.25 {
                        let inst_velocity = (-dy as f32) / dt;
                        self.scroll_velocity_y = (self.scroll_velocity_y * 0.4
                            + inst_velocity * 0.6)
                            .clamp(-6000.0, 6000.0);
                    }
                }
                self.last_scroll_sample_time = Some(now);
                if let Some(overlay) = self.overlay.as_mut()
                    && overlay.is_model_picker_open()
                {
                    overlay.scroll_models(-dy, size.y);
                } else if let Some(overlay) = self.overlay.as_mut()
                    && overlay.is_log_viewer_open()
                {
                    let _ = overlay.scroll_log(-dy, size.y);
                } else {
                    let max_scroll = self.overlay.as_ref().map_or(0, |o| o.max_scroll_y(size.y));
                    self.scroll_y = (self.scroll_y - dy).clamp(0, max_scroll);
                }
                return Ok(true);
            }
            return Ok(need_paint);
        }

        if let Some(until) = self.calm_down_until {
            if Instant::now() >= until {
                self.calm_down_until = None;
                self.spin_energy = 0.0;
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.set_calm_down_active(false);
                }
            }
        }
        if self.calm_guard_enabled && !is_open && let Event::CrowdTouch { pointer_count, max_touch_major } = event {
            // Lenient check: only pause on 4+ fingers (two kids) or a large palm press.
            if *pointer_count >= 4 || *max_touch_major > 260.0 {
                self.calm_down_until = Some(Instant::now() + std::time::Duration::from_millis(1200));
                self.spin_energy = 0.0;
                self.last_viewer_motion = None;
                self.viewer.reset_view();
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.set_calm_down_active(true);
                }
                return Ok(true);
            }
        }
        if self.calm_guard_enabled && !is_open && let Some(until) = self.calm_down_until && Instant::now() < until {
            // Smoothly block wild viewer drags while calming down.
            if matches!(event, Event::Motion { .. } | Event::Pinch { .. }) {
                return Ok(false);
            }
        }
        if self.calm_guard_enabled && !is_open && let Event::Motion { position, buttons } = event && (buttons & 1) != 0 {
            let now = Instant::now();
            if let Some((prev_time, prev_pos, prev_dx)) = self.last_viewer_motion {
                let dt = now.duration_since(prev_time).as_secs_f32().max(0.004);
                let dx = (position.x - prev_pos.x) as f32;
                let dy = (position.y - prev_pos.y) as f32;
                let speed = (dx * dx + dy * dy).sqrt() / dt;
                // Lenient decay/thresholds so normal fast spinning never triggers pause.
                self.spin_energy = (self.spin_energy - dt * 3.0).max(0.0);
                if speed > 5000.0 {
                    self.spin_energy += (speed - 5000.0) / 2500.0 * dt * 4.0;
                }
                if prev_dx * dx < 0.0 && dx.abs() > 80.0 {
                    self.spin_energy += 0.25;
                }
                self.last_viewer_motion = Some((now, *position, dx));
                if self.spin_energy >= 6.0 {
                    self.calm_down_until = Some(now + std::time::Duration::from_millis(1200));
                    self.spin_energy = 0.0;
                    self.last_viewer_motion = None;
                    self.viewer.reset_view();
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.set_calm_down_active(true);
                    }
                    return Ok(true);
                }
            } else {
                self.last_viewer_motion = Some((now, *position, 0.0));
            }
        } else if !is_open && matches!(event, Event::Button { state: 0, .. }) {
            self.last_viewer_motion = None;
        }

        need_paint |= self
            .viewer
            .event(context, commands, size, event_context, event)?;
        Ok(need_paint)
    }
}

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_filter(
                android_logger::FilterBuilder::new()
                    .filter_level(log::LevelFilter::Info)
                    .filter_module("cranelift_jit", log::LevelFilter::Warn)
                    .filter_module("cranelift_codegen", log::LevelFilter::Warn)
                    .build(),
            ),
    );

    if let Err(err) = run(app) {
        log::error!("ullama exited with error: {err}");
    }
}

fn run(app: AndroidApp) -> Result<(), Box<dyn std::error::Error>> {
    let (data_dir, cube_path, mut script_path) = prepare_data_directory(&app)?;
    ensure_fresh_disk_cache(&data_dir);
    let mut initial_model_path = cube_path.clone();
    let mut initial_source = ExampleLibrary::new(Some(data_dir.clone()))
        .load_source("dna.ulam")
        .map(|(_name, source)| source)
        .unwrap_or_default();
    let mut should_jit_initial = true;
    let mut initial_status = "JIT compiling dna.ulam...".to_string();

    let trigger = ui::new_trigger()?;
    let trigger_for_watch = trigger.try_clone()?;
    let trigger_for_bg = trigger.try_clone()?;
    let trigger_for_widget = trigger.try_clone()?;
    let trigger_for_jni = trigger.try_clone()?;
    let (bg_tx, bg_rx) = mpsc::channel();
    set_jni_bridge(bg_tx.clone(), trigger_for_jni);

    let mut api_key = openrouter::load_api_key(&data_dir);
    let mut gemini_api_key = gemini::load_api_key(&data_dir);

    if let Some(intent) = android_intent::consume_incoming_intent(&app) {
        match intent {
            IncomingIntent::OpenRouterCode(code) => {
                if let Ok(verifier) = openrouter::take_pkce_verifier(&data_dir) {
                    let tx = bg_tx.clone();
                    let trigger_clone = trigger_for_bg.try_clone()?;
                    let dir = data_dir.clone();
                    initial_status = "Finishing OpenRouter sign-in...".to_string();
                    std::thread::spawn(move || {
                        match openrouter::exchange_code(&code, &verifier) {
                            Ok(key) => {
                                if let Err(err) = openrouter::save_api_key(&dir, &key) {
                                    let _ = tx.send(BackgroundEvent::Error(err));
                                } else {
                                    let _ = tx.send(BackgroundEvent::ApiKeyReady(key));
                                }
                            }
                            Err(err) => {
                                let _ = tx.send(BackgroundEvent::Error(err));
                            }
                        }
                        let _ = ui::trigger(&trigger_clone);
                    });
                    api_key = None;
                }
            }
            IncomingIntent::File { name, bytes } => {
                let lower = name.to_ascii_lowercase();
                let dest = data_dir.join(&name);
                if std::fs::write(&dest, &bytes).is_ok() {
                    if lower.ends_with(".glb") || lower.ends_with(".gltf") {
                        initial_model_path = dest;
                        should_jit_initial = false;
                        initial_status = format!("Loaded {name}");
                    } else if let Ok(text) = String::from_utf8(bytes) {
                        script_path = dest;
                        initial_source = text;
                        initial_status = format!("JIT compiling {name}...");
                    }
                }
            }
            IncomingIntent::SharedText(text) => {
                let trimmed = text.trim();
                if gemini::is_gemini_api_key(trimmed) {
                    if gemini::save_api_key(&data_dir, trimmed).is_ok() {
                        gemini_api_key = Some(trimmed.to_string());
                        initial_status = "Gemini key saved!".to_string();
                    }
                } else if trimmed.starts_with("sk-or-") && !trimmed.contains('\n') {
                    if openrouter::save_api_key(&data_dir, trimmed).is_ok() {
                        api_key = Some(trimmed.to_string());
                        initial_status = "OpenRouter key saved!".to_string();
                    }
                } else {
                    let dest = data_dir.join("shared.ulam");
                    if std::fs::write(&dest, &text).is_ok() {
                        script_path = dest;
                        initial_source = text;
                        initial_status = "JIT compiling shared.ulam...".to_string();
                    }
                }
            }
        }
    }

    let options = cli::parse([initial_model_path.clone().into_os_string()])?;

    let (watch_tx, watch_rx) = mpsc::channel();
    let watch_path = initial_model_path.clone();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(event) = res
            && matches!(event.kind, EventKind::Modify(_) | EventKind::Create(_))
        {
            let _ = watch_tx.send(());
            let _ = ui::trigger(&trigger_for_watch);
        }
    })
    .ok();
    if let Some(w) = watcher.as_mut() {
        let _ = w.watch(&watch_path, RecursiveMode::NonRecursive);
    }

    if should_jit_initial {
        spawn_jit_compile(
            script_path.clone(),
            script_path.with_extension("glb"),
            bg_tx.clone(),
            trigger_for_bg.try_clone().expect("trigger clone failed"),
        );
    }

    if let Ok(warmup_trigger) = trigger_for_bg.try_clone() {
        spawn_oracle_warmup(
            data_dir.clone(),
            script_path.clone(),
            bg_tx.clone(),
            warmup_trigger,
        );
    }

    if let Ok(sync_trigger) = trigger_for_bg.try_clone() {
        spawn_examples_sync(data_dir.clone(), bg_tx.clone(), sync_trigger);
    }

    // Thumbnails only compile while the model grid is open so startup and the UI thread stay snappy.
    let _ = trigger_for_bg;

    let highlighted_spans = ulam::highlight::highlight_to_spans(&initial_source);
    let initial_speech_language = std::fs::read_to_string(data_dir.join("speech_language.txt"))
        .ok()
        .map(|s| SpeechLanguage::from_bcp47(&s))
        .unwrap_or(SpeechLanguage::English);
    let calm_guard_enabled = std::fs::read_to_string(data_dir.join("calm_mode.txt"))
        .ok()
        .is_some_and(|s| matches!(s.trim(), "1" | "true" | "on"));
    let mut overlay_value = CodeOverlay::new(initial_source, highlighted_spans, true);
    overlay_value.set_speech_language(initial_speech_language);
    if let Some(initial_name) = script_path.file_name().map(|n| n.to_string_lossy().into_owned()) {
        overlay_value.set_active_model_highlight(initial_name);
    }
    let overlay = Some(overlay_value);

    let app_for_widget = app.clone();
    let title = "ullama".to_string();
    ui::run_android_with_trigger(
        app,
        trigger,
        &title,
        Box::new(move |context, commands| {
            let load_options = LoadOptions::from(&options);
            let loaded = model::load_model(&initial_model_path, &load_options)
                .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;
            let state = ViewerState::new(
                options,
                loaded.bounds,
                loaded.selected_parts.clone(),
            );
            let renderer = VulkanRenderer::new(context, commands, loaded)?;
            let viewer_widget =
                ViewerWidget::new(renderer, state, initial_model_path, watch_rx, watcher);
            let max_harness_steps = harness::load_max_harness_steps(&data_dir);
            Ok(Box::new(UllamaWidget {
                android_app: app_for_widget,
                data_dir,
                script_path,
                viewer: viewer_widget,
                model_matches_script: !should_jit_initial,
                render_mode: cli::RenderMode::Lit,
                wireframe: false,
                show_parts: false,
                cached_runnable_names: None,
                cached_part_assemblies: None,
                thumbnail_renderer: None,
                pending_thumbnail_glbs: std::collections::VecDeque::new(),
                overlay,
                bg_tx,
                bg_rx,
                trigger: trigger_for_widget,
                api_key,
                gemini_api_key,
                speech_language: initial_speech_language,
                conversation_histories: std::collections::HashMap::new(),
                prompt: String::new(),
                prompt_edit: ui::edit::Edit::new(
                    ui::text::default_font(),
                    ui::edit::Cow::Owned(ui::edit::Owned {
                        text: String::new(),
                        style: Vec::new(),
                    }),
                ),
                prompt_focused: false,
                rename_focused: false,
                builtin_search_focused: false,
                rename_text: String::new(),
                rename_edit: ui::edit::Edit::new(
                    ui::text::default_font(),
                    ui::edit::Cow::Owned(ui::edit::Owned {
                        text: String::new(),
                        style: Vec::new(),
                    }),
                ),
                ime_height_px: 0,
                llm_busy: false,
                llm_wait_start: None,
                llm_round: 1,
                llm_round_start: None,
                llm_round_timings_ms: Vec::new(),
                llm_estimated_round_ms: 8_000,
                celebration_start: None,
                celebrate_next_glb: false,
                busy_model_path: None,
                last_llm_status: String::new(),
                pending_model_slug: None,
                status: initial_status,
                model_choice: openrouter::ModelChoice::Auto,
                log_detail_level: harness::LogDetailLevel::Summary,
                max_harness_steps,
                last_submitted_sha256: std::collections::HashMap::new(),
                compiler_error_locked_sha256: std::collections::HashMap::new(),
                last_compile_error: None,
                open_progress: 1.0,
                target_open: 1.0,
                last_reported_drawer_open: true,
                last_anim_time: None,
                scroll_y: 0,
                dragging_handle: false,
                drag_start_x: 0,
                drag_start_progress: 0.0,
                drag_moved: false,
                dragging_code: false,
                last_touch_y: 0,
                scroll_velocity_y: 0.0,
                scroll_residual_y: 0.0,
                scroll_fling_active: false,
                last_scroll_sample_time: None,
                code_swipe_start: None,
                calm_guard_enabled,
                calm_down_until: None,
                spin_energy: 0.0,
                last_viewer_motion: None,
            }))
        }),
    )
}
