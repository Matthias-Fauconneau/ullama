use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, mpsc},
    time::Instant,
};

use android_activity::AndroidApp;
use notify::{EventKind, RecursiveMode, Watcher};
use ui::{Commands, Context, Event, EventContext, ImageView, Result as UiResult, Widget, int2, size};
use viewer::{LoadOptions, ViewerState, ViewerWidget, VulkanRenderer, cli, model};

use crate::android_intent::{self, IncomingIntent};
use crate::code_overlay::CodeOverlay;
use crate::harness::{
    self, CapturedViewImage, ExampleLibrary, HarnessEvent, HarnessMessage,
};
use crate::{gemini, openrouter};

const CUBE_GLTF: &[u8] = include_bytes!("examples/cube.gltf");
const COMMON_ULAM: &str = include_str!("examples/common.ulam");
const DNA_ULAM: &str = include_str!("examples/dna.ulam");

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

enum BackgroundEvent {
    GlbReady(PathBuf),
    ScriptUpdated {
        source: String,
        path: PathBuf,
    },
    TodoUpdated {
        path: PathBuf,
    },
    ConversationUpdated {
        script_path: PathBuf,
        history: Vec<HarnessMessage>,
    },
    TurnFinished,
    ApiKeyReady(String),
    PromptText(String),
    PromptSubmit(String),
    SpeechResult(String),
    SpeechCancel,
    ImageCaptured(Vec<u8>),
    ImageCancel,
    ImeHeight(i32),
    ClipboardText(String),
    Status(String),
    Error(String),
}

fn write_embedded_files(app: &AndroidApp) -> Result<(PathBuf, PathBuf, PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let dir = app
        .internal_data_path()
        .ok_or("Android internal data path is unavailable")?;
    std::fs::create_dir_all(&dir)?;

    let cube_path = dir.join("cube.gltf");
    if !cube_path.exists() {
        std::fs::write(&cube_path, CUBE_GLTF)?;
    }

    let common_path = dir.join("common.ulam");
    std::fs::write(&common_path, COMMON_ULAM)?;

    let dna_path = dir.join("dna.ulam");
    std::fs::write(&dna_path, DNA_ULAM)?;

    Ok((dir, cube_path, common_path, dna_path))
}

fn compile_ulam_to_glb(
    common_path: &Path,
    script_path: &Path,
    glb_path: &Path,
) -> Result<(), String> {
    use ulam::parser::Parser as _;

    let source_map = ulam::load_modules(&[common_path.to_path_buf(), script_path.to_path_buf()])?;
    let (program, parse_errors) = ulam::parser().parse(source_map.combined()).into_output_errors();
    if !parse_errors.is_empty() {
        return Err(format!("{} parse error(s) in {}", parse_errors.len(), script_path.display()));
    }
    let program = program.ok_or_else(|| "parse returned no program".to_string())?;

    let mut env = ulam::eval::Environment::new_root();
    env.load_program(&program)
        .map_err(|err| format!("load_program failed: {err:?}"))?;
    ulam::builtins::register_std_builtins(&mut env);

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
        .map_err(|err| format!("eval failed: {err:?}"))?;
    let ulam::eval::Value::Surface(surface) = result else {
        return Err(format!("expected Surface, got {}", result.type_name()));
    };

    let tmp_path = glb_path.with_extension("glb.tmp");
    ulam::glb::export_surface_glb_with_metadata(&tmp_path, &surface, None)
        .map_err(|err| format!("glb export failed: {err}"))?;
    std::fs::rename(&tmp_path, glb_path).map_err(|err| format!("rename failed: {err}"))?;
    log::info!(
        "JIT compiled {} -> {} ({} verts, {} tris)",
        script_path.display(),
        glb_path.display(),
        surface.vertex_count(),
        surface.triangle_count()
    );
    Ok(())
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

fn spawn_jit_compile(
    common_path: PathBuf,
    script_path: PathBuf,
    glb_path: PathBuf,
    tx: mpsc::Sender<BackgroundEvent>,
    trigger: std::os::fd::OwnedFd,
) {
    std::thread::spawn(move || {
        let ev = match compile_ulam_to_glb(&common_path, &script_path, &glb_path) {
            Ok(()) => BackgroundEvent::GlbReady(glb_path),
            Err(err) => BackgroundEvent::Error(err),
        };
        let _ = tx.send(ev);
        let _ = ui::trigger(&trigger);
    });
}

struct UllamaWidget {
    android_app: AndroidApp,
    data_dir: PathBuf,
    common_path: PathBuf,
    script_path: PathBuf,
    viewer: ViewerWidget,
    overlay: Option<CodeOverlay>,
    bg_tx: mpsc::Sender<BackgroundEvent>,
    bg_rx: mpsc::Receiver<BackgroundEvent>,
    trigger: std::os::fd::OwnedFd,
    api_key: Option<String>,
    gemini_api_key: Option<String>,
    conversation_histories: std::collections::HashMap<PathBuf, Vec<HarnessMessage>>,
    prompt: String,
    prompt_focused: bool,
    ime_height_px: i32,
    llm_busy: bool,
    status: String,
    open_progress: f32,
    target_open: f32,
    last_anim_time: Option<Instant>,
    scroll_y: i32,
    dragging_handle: bool,
    drag_start_x: i32,
    drag_start_progress: f32,
    drag_moved: bool,
    dragging_code: bool,
    last_touch_y: i32,
    code_swipe_start: Option<int2>,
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
                                self.common_path.clone(),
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
                            self.common_path.clone(),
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

    fn has_api_key(&self) -> bool {
        // The Cloudflare Worker relay is always available as the zero-setup default.
        true
    }

    fn submit_request(&mut self, prompt: String, image_jpeg: Option<Vec<u8>>) {
        if self.llm_busy {
            return;
        }
        let gemini_api_key = self.gemini_api_key.clone();
        let openrouter_api_key = self.api_key.clone();
        let Some(current_source) = self.overlay.as_ref().map(|o| o.source().to_string()) else {
            return;
        };
        self.llm_busy = true;
        self.prompt.clear();
        self.prompt_focused = false;
        android_intent::hide_prompt_keyboard(&self.android_app);
        let initial_model = if gemini_api_key.is_some() {
            gemini::PRIMARY_MODEL
        } else if openrouter_api_key.is_some() {
            openrouter::PRIMARY_MODEL
        } else {
            "cloudflare-relay"
        };
        self.status = format!("Asking {initial_model}...");

        let tx = self.bg_tx.clone();
        let Ok(trigger) = self.trigger.try_clone() else {
            self.llm_busy = false;
            return;
        };
        let data_dir = self.data_dir.clone();
        let common_path = self.common_path.clone();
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

            let call_model = |messages: &[HarnessMessage]| -> Result<(String, String), String> {
                let step = step_counter.get();
                step_counter.set(step + 1);
                let replay_messages = harness::messages_to_replay_json(messages);

                let try_provider = |provider_name: &str,
                                    call: &dyn Fn() -> Result<(String, String), String>|
                 -> Result<(String, String), String> {
                    replay_logger.record(serde_json::json!({
                        "event": "model_request",
                        "step": step,
                        "provider": provider_name,
                        "message_count": messages.len(),
                        "messages": replay_messages,
                    }));
                    let (result, latency_ms) = harness::measure_duration(call);
                    match &result {
                        Ok((content, used_model)) => {
                            log::info!(
                                "replay step={step} provider={provider_name} model={used_model} latency_ms={latency_ms} out_chars={}",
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
                                "content": content,
                            }));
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
                        }
                    }
                    result
                };

                let mut result: Result<(String, String), String> =
                    Err("no provider configured".to_string());

                // 1. Gemini (if user configured a key)
                if let Some(ref key) = gemini_api_key {
                    result = try_provider("gemini", &|| gemini::send_messages(key, messages));
                }

                // 2. OpenRouter (if user configured a key)
                if result.is_err()
                    && let Some(ref key) = openrouter_api_key
                {
                    if gemini_api_key.is_some() {
                        let _ = tx.send(BackgroundEvent::Status(format!(
                            "Fallback: asking {}...",
                            openrouter::PRIMARY_MODEL
                        )));
                        let _ = ui::trigger(&trigger);
                    }
                    result = try_provider("openrouter", &|| {
                        openrouter::send_messages(key, messages)
                    });
                }

                // 3. Cloudflare Worker relay (fast zero-setup default)
                if result.is_err() {
                    if gemini_api_key.is_some() || openrouter_api_key.is_some() {
                        let _ = tx.send(BackgroundEvent::Status(
                            "Fallback: asking cloudflare-relay...".to_string(),
                        ));
                        let _ = ui::trigger(&trigger);
                    }
                    result = try_provider("cloudflare-relay", &|| {
                        openrouter::send_messages_via_cloudflare_relay(messages)
                    });
                }

                // 4. Oracle LM Studio relay (last fallback — slower local inference)
                if result.is_err() {
                    let _ = tx.send(BackgroundEvent::Status(
                        "Fallback: asking oracle-relay...".to_string(),
                    ));
                    let _ = ui::trigger(&trigger);
                    result = try_provider("oracle-relay", &|| {
                        openrouter::send_messages_via_oracle_relay(messages)
                    });
                }

                result
            };

            let render_view = |latest_source: &str| -> Result<CapturedViewImage, String> {
                let needs_compile = last_compiled_source.borrow().as_deref() != Some(latest_source)
                    || !glb_path.is_file();
                if needs_compile {
                    std::fs::write(&script_path, latest_source)
                        .map_err(|err| format!("write failed: {err}"))?;
                    let (compile_result, compile_latency_ms) =
                        harness::measure_duration(|| {
                            compile_ulam_to_glb(&common_path, &script_path, &glb_path)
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
                    let _ = tx.send(BackgroundEvent::Status("JIT compiling...".to_string()));
                    let _ = ui::trigger(&trigger);
                    let (compile_result, compile_latency_ms) =
                        harness::measure_duration(|| {
                            compile_ulam_to_glb(&common_path, &script_path, &glb_path)
                        });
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

            let outcome = harness::run_turn(
                &mut history,
                &script_path,
                &current_source,
                &prompt,
                image_attachment,
                &library,
                call_model,
                render_view,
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

            let _ = tx.send(BackgroundEvent::ConversationUpdated {
                script_path: script_path.clone(),
                history,
            });
            let _ = tx.send(BackgroundEvent::TurnFinished);

            match outcome {
                Ok(turn) => {
                    let message = if turn.wrote_script {
                        format!("Updated ({})", turn.last_model)
                    } else {
                        format!("Done ({})", turn.last_model)
                    };
                    let _ = tx.send(BackgroundEvent::Status(message));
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
        self.viewer
            .paint(context, commands, target.clone(), size, offset)?;
        let has_key = self.has_api_key();
        if let Some(overlay) = self.overlay.as_mut() {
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
            if !self.dragging_handle && (self.open_progress - self.target_open).abs() > 0.002 {
                let now = Instant::now();
                let dt = self
                    .last_anim_time
                    .map_or(1.0 / 60.0, |prev| now.duration_since(prev).as_secs_f32());
                self.last_anim_time = Some(now);
                let factor = 1.0 - (-dt * 16.0).exp();
                self.open_progress += (self.target_open - self.open_progress) * factor;
                if (self.open_progress - self.target_open).abs() <= 0.002 {
                    self.open_progress = self.target_open;
                    self.last_anim_time = None;
                }
                return Ok(true);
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
                        let options = cli::parse([glb_path.clone().into_os_string()])?;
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
                        if !self.llm_busy {
                            self.status.clear();
                        }
                        need_paint = true;
                    }
                    BackgroundEvent::ScriptUpdated { source, path } => {
                        self.script_path = path;
                        let spans = ulam::highlight::highlight_to_spans(&source);
                        if let Some(overlay) = self.overlay.as_mut() {
                            overlay.set_source(source, spans);
                        }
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
                        need_paint = true;
                    }
                    BackgroundEvent::ApiKeyReady(key) => {
                        self.api_key = Some(key);
                        self.status = "OpenRouter connected!".to_string();
                        need_paint = true;
                    }
                    BackgroundEvent::PromptText(text) => {
                        self.prompt = text;
                        need_paint = true;
                    }
                    BackgroundEvent::PromptSubmit(text) => {
                        self.prompt = text;
                        self.prompt_focused = false;
                        self.submit_prompt();
                        need_paint = true;
                    }
                    BackgroundEvent::SpeechResult(text) => {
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
                    BackgroundEvent::Status(msg) => {
                        self.status = msg;
                        need_paint = true;
                    }
                    BackgroundEvent::Error(err) => {
                        log::error!("ullama background error: {err}");
                        self.llm_busy = false;
                        self.status = format!("ERR: {err}");
                        need_paint = true;
                    }
                }
            }
        }

        let is_open = self.open_progress > 0.5;
        if let Event::Key(ch) = event
            && self.prompt_focused
        {
            match ch {
                '\n' => {
                    self.submit_prompt();
                    return Ok(true);
                }
                '⌫' => {
                    self.prompt.pop();
                    return Ok(true);
                }
                '⎋' => {
                    self.prompt_focused = false;
                    android_intent::hide_prompt_keyboard(&self.android_app);
                    return Ok(true);
                }
                c if !c.is_control() => {
                    self.prompt.push(*c);
                    return Ok(true);
                }
                _ => {}
            }
        }

        if let Event::Button {
            position,
            button: 0,
            state,
        } = event
        {
            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_new_hit(size, self.open_progress, position.x, position.y)
            {
                let new_path = self.data_dir.join("model.ulam");
                if std::fs::write(&new_path, NEW_MODEL_TEMPLATE).is_ok() {
                    self.script_path = new_path.clone();
                    let source = NEW_MODEL_TEMPLATE.to_string();
                    let spans = ulam::highlight::highlight_to_spans(&source);
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.set_source(source, spans);
                    }
                    self.scroll_y = 0;
                    self.prompt.clear();
                    self.status = "New model — JIT compiling starter sphere...".to_string();
                    if let Ok(trigger_clone) = self.trigger.try_clone() {
                        spawn_jit_compile(
                            self.common_path.clone(),
                            new_path.clone(),
                            new_path.with_extension("glb"),
                            self.bg_tx.clone(),
                            trigger_clone,
                        );
                    }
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

            if is_open
                && *state != 0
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

            if is_open
                && *state != 0
                && self.has_api_key()
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_mic_hit(size, self.open_progress, position.x, position.y)
            {
                if let Err(err) = android_intent::start_speech_recognition(
                    &self.android_app,
                    "Describe the ulam edit",
                ) {
                    self.status = format!("Speech unavailable: {err}");
                } else {
                    self.status = "Listening...".to_string();
                }
                return Ok(true);
            }

            if is_open
                && *state != 0
                && let Some(overlay) = self.overlay.as_ref()
                && overlay.is_prompt_hit(size, self.open_progress, position.x, position.y)
            {
                if !self.has_api_key() {
                    self.start_openrouter_oauth();
                } else if !self.prompt_focused {
                    self.prompt_focused = true;
                    android_intent::show_prompt_keyboard(&self.android_app, &self.prompt);
                }
                return Ok(true);
            }

            if !self.prompt_focused
                && let Some(overlay) = self.overlay.as_ref()
            {
                let near_right_edge = !is_open && position.x >= size.x as i32 - 80;
                let on_handle =
                    overlay.is_handle_hit(size, self.open_progress, position.x, position.y);
                if *state != 0 && (on_handle || near_right_edge) {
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
                    self.target_open = if self.open_progress > 0.35 { 1.0 } else { 0.0 };
                }
                if self.target_open < 0.5 {
                    self.prompt_focused = false;
                    android_intent::hide_prompt_keyboard(&self.android_app);
                }
                self.last_anim_time = Some(Instant::now());
                return Ok(true);
            }
            if is_open {
                if *state != 0 {
                    if self.prompt_focused {
                        self.prompt_focused = false;
                        android_intent::hide_prompt_keyboard(&self.android_app);
                        need_paint = true;
                    }
                    self.dragging_code = true;
                    self.last_touch_y = position.y;
                    self.code_swipe_start = Some(*position);
                } else {
                    self.dragging_code = false;
                    self.code_swipe_start = None;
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
            self.target_open = if self.open_progress > 0.35 { 1.0 } else { 0.0 };
            self.last_anim_time = Some(Instant::now());
            return Ok(true);
        }

        if is_open
            && let Event::Motion { position, buttons } = event
        {
            if self.dragging_code && (buttons & 1) != 0 {
                if let Some(start) = self.code_swipe_start
                    && position.x - start.x > 120
                    && (position.x - start.x).abs() > (position.y - start.y).abs() * 2
                {
                    self.target_open = 0.0;
                    self.prompt_focused = false;
                    android_intent::hide_prompt_keyboard(&self.android_app);
                    self.dragging_code = false;
                    self.code_swipe_start = None;
                    self.last_anim_time = Some(Instant::now());
                    return Ok(true);
                }
                let dy = position.y - self.last_touch_y;
                self.last_touch_y = position.y;
                let max_scroll = self.overlay.as_ref().map_or(0, |o| o.max_scroll_y(size.y));
                self.scroll_y = (self.scroll_y - dy).clamp(0, max_scroll);
                return Ok(true);
            }
            return Ok(need_paint);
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
        android_logger::Config::default().with_max_level(log::LevelFilter::Info),
    );

    if let Err(err) = run(app) {
        log::error!("ullama exited with error: {err}");
    }
}

fn run(app: AndroidApp) -> Result<(), Box<dyn std::error::Error>> {
    let (data_dir, cube_path, common_path, mut script_path) = write_embedded_files(&app)?;
    let mut initial_model_path = cube_path.clone();
    let mut initial_source = DNA_ULAM.to_string();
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
            common_path.clone(),
            script_path.clone(),
            script_path.with_extension("glb"),
            bg_tx.clone(),
            trigger_for_bg,
        );
    }

    let highlighted_spans = ulam::highlight::highlight_to_spans(&initial_source);
    let overlay = Some(CodeOverlay::new(initial_source, highlighted_spans, true));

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
            Ok(Box::new(UllamaWidget {
                android_app: app_for_widget,
                data_dir,
                common_path,
                script_path,
                viewer: viewer_widget,
                overlay,
                bg_tx,
                bg_rx,
                trigger: trigger_for_widget,
                api_key,
                gemini_api_key,
                conversation_histories: std::collections::HashMap::new(),
                prompt: String::new(),
                prompt_focused: false,
                ime_height_px: 0,
                llm_busy: false,
                status: initial_status,
                open_progress: 1.0,
                target_open: 1.0,
                last_anim_time: None,
                scroll_y: 0,
                dragging_handle: false,
                drag_start_x: 0,
                drag_start_progress: 0.0,
                drag_moved: false,
                dragging_code: false,
                last_touch_y: 0,
                code_swipe_start: None,
            }))
        }),
    )
}
