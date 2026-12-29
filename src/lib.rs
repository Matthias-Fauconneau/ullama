use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::Instant,
};

use android_activity::AndroidApp;
use notify::{EventKind, RecursiveMode, Watcher};
use ui::{Commands, Context, Event, EventContext, ImageView, Result as UiResult, Widget, int2, size};
use viewer::{LoadOptions, ViewerState, ViewerWidget, VulkanRenderer, cli, model};

mod code_overlay;
use code_overlay::CodeOverlay;

const CUBE_GLTF: &[u8] =
    include_bytes!("/srv/code/iso-hex-renderer/ulam/viewer/examples/cube.gltf");
const COMMON_ULAM: &str =
    include_str!("/srv/code/iso-hex-renderer/ulam/examples/common.ulam");
const DNA_ULAM: &str = include_str!("/srv/code/iso-hex-renderer/ulam/examples/dna.ulam");

enum CompileStatus {
    Ready(PathBuf),
    Error(String),
}

fn write_embedded_files(app: &AndroidApp) -> Result<(PathBuf, PathBuf, PathBuf), Box<dyn std::error::Error>> {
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

    Ok((cube_path, common_path, dna_path))
}

fn compile_ulam_to_glb(
    common_path: &Path,
    dna_path: &Path,
    glb_path: &Path,
) -> Result<(), String> {
    use ulam::parser::Parser as _;

    let source_map = ulam::load_modules(&[common_path.to_path_buf(), dna_path.to_path_buf()])?;
    let (program, parse_errors) = ulam::parser().parse(source_map.combined()).into_output_errors();
    if !parse_errors.is_empty() {
        return Err(format!("{} parse error(s) in dna.ulam", parse_errors.len()));
    }
    let program = program.ok_or_else(|| "parse returned no program".to_string())?;

    let mut env = ulam::eval::Environment::new_root();
    env.load_program(&program)
        .map_err(|err| format!("load_program failed: {err:?}"))?;
    ulam::builtins::register_std_builtins(&mut env);

    let seed_arg = ulam::eval::call::EvaluatedArg {
        name: None,
        value: ulam::ast::span::nospan(ulam::eval::Value::Integer(47)),
        span: program.span,
    };
    let result = env
        .invoke_entry("main", program.span, &[seed_arg])
        .map_err(|err| format!("eval failed: {err:?}"))?;
    let ulam::eval::Value::Surface(surface) = result else {
        return Err(format!("expected Surface, got {}", result.type_name()));
    };

    let tmp_path = glb_path.with_extension("glb.tmp");
    ulam::glb::export_surface_glb_with_metadata(&tmp_path, &surface, None)
        .map_err(|err| format!("glb export failed: {err}"))?;
    std::fs::rename(&tmp_path, glb_path).map_err(|err| format!("rename failed: {err}"))?;
    log::info!(
        "JIT compiled dna.ulam -> {} ({} verts, {} tris)",
        glb_path.display(),
        surface.vertex_count(),
        surface.triangle_count()
    );
    Ok(())
}

struct UllamaWidget {
    viewer: ViewerWidget,
    overlay: Option<CodeOverlay>,
    compile_rx: mpsc::Receiver<CompileStatus>,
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

impl Widget for UllamaWidget {
    fn paint(
        &mut self,
        context: &Context,
        commands: &mut Commands,
        target: Arc<ImageView>,
        size: size,
        offset: int2,
    ) -> UiResult {
        self.viewer.paint(context, commands, target.clone(), size, offset)?;
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.paint(
                context,
                commands,
                target,
                size,
                self.open_progress,
                self.scroll_y,
                &self.status,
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
                    .map_or(1.0 / 60.0, |prev| now.duration_since(prev).as_secs_f32().min(0.05));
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

        if let Event::Trigger = event {
            while let Ok(msg) = self.compile_rx.try_recv() {
                match msg {
                    CompileStatus::Ready(glb_path) => {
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
                        self.status.clear();
                        need_paint = true;
                    }
                    CompileStatus::Error(err) => {
                        log::error!("dna.ulam compile error: {err}");
                        self.status = format!("ERR: {err}");
                        need_paint = true;
                    }
                }
            }
        }

        let is_open = self.open_progress > 0.5;
        if let Event::Button {
            position,
            button: 0,
            state,
        } = event
        {
            if let Some(overlay) = self.overlay.as_ref() {
                let near_right_edge = !is_open && position.x >= size.x as i32 - 80;
                let on_handle = overlay.is_handle_hit(size, self.open_progress, position.x, position.y);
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
                    // Tap on handle toggles open/closed.
                    self.target_open = if self.target_open < 0.5 { 1.0 } else { 0.0 };
                } else {
                    self.target_open = if self.open_progress > 0.35 { 1.0 } else { 0.0 };
                }
                self.last_anim_time = Some(Instant::now());
                return Ok(true);
            }
            if is_open {
                if *state != 0 {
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
                    self.dragging_code = false;
                    self.code_swipe_start = None;
                    self.last_anim_time = Some(Instant::now());
                    return Ok(true);
                }
                let dy = position.y - self.last_touch_y;
                self.last_touch_y = position.y;
                let max_scroll = self
                    .overlay
                    .as_ref()
                    .map_or(0, |o| o.max_scroll_y(size.y));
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
    let (cube_path, common_path, dna_path) = write_embedded_files(&app)?;
    let glb_path = dna_path.with_extension("glb");
    let options = cli::parse([cube_path.clone().into_os_string()])?;

    let trigger = ui::new_trigger()?;
    let trigger_for_watch = trigger.try_clone()?;
    let trigger_for_jit = trigger.try_clone()?;

    let (watch_tx, watch_rx) = mpsc::channel();
    let watch_path = cube_path.clone();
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

    let (compile_tx, compile_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let status = match compile_ulam_to_glb(&common_path, &dna_path, &glb_path) {
            Ok(()) => CompileStatus::Ready(glb_path),
            Err(err) => CompileStatus::Error(err),
        };
        let _ = compile_tx.send(status);
        let _ = ui::trigger(&trigger_for_jit);
    });

    let highlighted_spans = ulam::highlight::highlight_to_spans(DNA_ULAM);
    let overlay = Some(CodeOverlay::new(DNA_ULAM, highlighted_spans));

    let title = "ullama - dna.ulam".to_string();
    ui::run_android_with_trigger(
        app,
        trigger,
        &title,
        Box::new(move |context, commands| {
            let load_options = LoadOptions::from(&options);
            let loaded = model::load_model(&cube_path, &load_options)
                .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;
            let state = ViewerState::new(
                options,
                loaded.bounds,
                loaded.selected_parts.clone(),
            );
            let renderer = VulkanRenderer::new(context, commands, loaded)?;
            let viewer_widget = ViewerWidget::new(renderer, state, cube_path, watch_rx, watcher);
            Ok(Box::new(UllamaWidget {
                viewer: viewer_widget,
                overlay,
                compile_rx,
                status: "JIT compiling dna.ulam...".to_string(),
                open_progress: 0.0,
                target_open: 0.0,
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
