use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ulam::highlight::HighlightSpan;
use viewer::cli::RenderMode;
use ui::{
    Commands, Context, Image, ImageView, Result as UiResult,
    image::{rgb, rgba8, sRGB8_EOTF},
    size,
    canvas::{Canvas, rgba8_to_linear},
    text::{self, Attribute, Borrowed, FontStyle, Style, View},
    vector::{num::Ratio, xy},
};

#[inline]
fn srgb_to_linear(channel: u8) -> f32 {
    sRGB8_EOTF[channel as usize]
}

fn spans_to_styles(spans: Vec<HighlightSpan>) -> Vec<Attribute<Style>> {
    spans
        .into_iter()
        .map(|span| Attribute {
            range: span.range,
            attribute: Style {
                color: rgb {
                    r: srgb_to_linear(span.color[0]),
                    g: srgb_to_linear(span.color[1]),
                    b: srgb_to_linear(span.color[2]),
                },
                style: FontStyle::Normal,
            },
        })
        .collect()
}

pub const NEW_MODEL_ITEM: &str = "__new_model__";

pub enum ThumbnailData {
    Owned(Vec<u8>),
    Mapped(Arc<memmap2::Mmap>),
}

impl std::ops::Deref for ThumbnailData {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            ThumbnailData::Owned(bytes) => bytes.as_slice(),
            ThumbnailData::Mapped(mmap) => &mmap[8..],
        }
    }
}

pub struct ModelThumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: ThumbnailData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechLanguage {
    English,
    French,
    German,
    Spanish,
}

impl SpeechLanguage {
    pub fn bcp47(self) -> &'static str {
        match self {
            SpeechLanguage::English => "en-US",
            SpeechLanguage::French => "fr-FR",
            SpeechLanguage::German => "de-DE",
            SpeechLanguage::Spanish => "es-ES",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            SpeechLanguage::English => "EN",
            SpeechLanguage::French => "FR",
            SpeechLanguage::German => "DE",
            SpeechLanguage::Spanish => "ES",
        }
    }

    pub fn next(self) -> Self {
        match self {
            SpeechLanguage::English => SpeechLanguage::French,
            SpeechLanguage::French => SpeechLanguage::German,
            SpeechLanguage::German => SpeechLanguage::Spanish,
            SpeechLanguage::Spanish => SpeechLanguage::English,
        }
    }

    pub fn from_bcp47(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "fr" | "fr-fr" => SpeechLanguage::French,
            "de" | "de-de" => SpeechLanguage::German,
            "es" | "es-es" => SpeechLanguage::Spanish,
            _ => SpeechLanguage::English,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitButtonState {
    Idle,
    Uploading,
    Success,
    Failed,
}

struct QueuedText {
    text: String,
    style: Vec<Attribute<Style>>,
    color: rgb<f32>,
    scale: Ratio,
    offset_px: [f32; 2],
    clip_rect: [f32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SpriteKey {
    Key { radius: i32, color: [u8; 4] },
    Cog { radius_bits: u32, color: [u8; 4] },
    Mic { radius: i32 },
    Sparkles { radius: i32 },
    Retry { radius: i32, color: [u8; 4] },
    Lightning { radius: i32, color: [u8; 4] },
    ViewModeSphere { radius: i32, mode: u8 },
}

enum OverlayCommand {
    RoundedRect {
        rect: [f32; 4],
        radius: f32,
        color: [f32; 4],
        clip: [f32; 4],
    },
    Line {
        start: [f32; 2],
        end: [f32; 2],
        thickness: f32,
        color: [f32; 4],
        clip: [f32; 4],
    },
    Thumbnail {
        name: String,
        rect: [f32; 4],
        clip: [f32; 4],
    },
    Sprite {
        key: SpriteKey,
        rect: [f32; 4],
        clip: [f32; 4],
    },
    Text(QueuedText),
}

struct OverlaySurface {
    size: size,
    commands: Vec<OverlayCommand>,
}

impl OverlaySurface {
    fn new(size: size) -> Self {
        Self {
            size,
            commands: Vec::new(),
        }
    }

    fn as_mut(&mut self) -> &mut Self {
        self
    }

    fn full_clip(&self) -> [f32; 4] {
        [0.0, 0.0, self.size.x as f32, self.size.y as f32]
    }
}

fn premultiply_sprite(img: &mut Image<Box<[rgba8]>>) {
    for px in img.data.iter_mut() {
        let a = px.a as u16;
        if a == 0 {
            px.r = 0;
            px.g = 0;
            px.b = 0;
        } else if a < 255 {
            px.r = ((px.r as u16 * a + 127) / 255) as u8;
            px.g = ((px.g as u16 * a + 127) / 255) as u8;
            px.b = ((px.b as u16 * a + 127) / 255) as u8;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeError {
    pub span: std::ops::Range<usize>,
    pub message: String,
}

pub struct CodeOverlay {
    source: String,
    style: Vec<Attribute<Style>>,
    line_count: i32,
    wrapped_source: String,
    wrapped_style: Vec<Attribute<Style>>,
    wrapped_line_count: i32,
    cached_wrap_width_px: i32,
    cached_wrap_scale_num: u32,
    code_errors: Vec<CodeError>,
    cached_squiggles: Vec<(i32, i32, i32, usize)>, // (wrapped_line, x0_px, x1_px, error_index) relative to text_left
    selected_error_index: Option<usize>,
    selected_error_popup_rect: [i32; 4], // [x0, y0, x1, y1] in panel coordinates
    cached_code_top: i32,
    cached_text_left: i32,
    model_name_rect: [i32; 4], // [x0, y0, x1, y1] in panel coordinates
    trash_rect: [i32; 4],      // [x0, y0, x1, y1] in panel coordinates
    rename_text: Option<String>,
    cached_size: size,
    cached_scroll_y: i32,
    cached_status: String,
    cached_prompt: String,
    cached_has_key: bool,
    cached_prompt_focused: bool,
    cached_ime_height_px: i32,
    dirty: bool,
    last_thumb_rebuild: Option<std::time::Instant>,
    hud_dirty: bool,
    cached_hud_overlay_open: bool,
    canvas: Option<Canvas>,
    panel_commands: Vec<OverlayCommand>,
    hud_commands: Vec<OverlayCommand>,
    panel_ready: bool,
    hud_ready: bool,
    thumbnail_slots: HashMap<String, (u32, u32, u32)>,
    dirty_thumbnails: HashSet<String>,
    sprite_slots: HashMap<SpriteKey, u32>,
    line_height_px: i32,
    font_scale: f32,
    handle_width: i32,
    prompt_rect: [i32; 4], // [x0, y0, x1, y1] in panel coordinates
    mic_rect: [i32; 4],    // [x0, y0, x1, y1] in panel coordinates
    camera_rect: [i32; 4], // [x0, y0, x1, y1] in panel coordinates
    hud_prompt_rect: [i32; 4], // [x0, y0, x1, y1] in screen coordinates (3D-only mode)
    hud_mic_rect: [i32; 4],    // [x0, y0, x1, y1] in screen coordinates (3D-only mode)
    hud_camera_rect: [i32; 4], // [x0, y0, x1, y1] in screen coordinates (3D-only mode)
    bug_rect: [i32; 4],       // [x0, y0, x1, y1] in screen coordinates
    builtins_rect: [i32; 4],  // [x0, y0, x1, y1] in screen coordinates
    builtin_search_rect: [i32; 4], // [x0, y0, x1, y1] in screen coordinates
    models_rect: [i32; 4],    // [x0, y0, x1, y1] in screen coordinates
    parts_rect: [i32; 4],     // [x0, y0, x1, y1] in screen coordinates
    view_mode_rect: [i32; 4], // [x0, y0, x1, y1] in screen coordinates
    wireframe_rect: [i32; 4], // [x0, y0, x1, y1] in screen coordinates
    submit_rect: [i32; 4],    // [x0, y0, x1, y1] in screen coordinates
    language_rect: [i32; 4],  // [x0, y0, x1, y1] in screen coordinates
    code_toggle_rect: [i32; 4], // [x0, y0, x1, y1] in screen coordinates
    speech_language: SpeechLanguage,
    submit_state: SubmitButtonState,
    submit_visible: bool,
    status_rect: [i32; 4],    // [x0, y0, x1, y1] in panel coordinates
    render_mode: RenderMode,
    wireframe: bool,
    log_viewer_open: bool,
    builtin_docs_open: bool,
    builtin_docs_text: String,
    builtin_search_text: String,
    builtin_raw_styles: Vec<Attribute<Style>>,
    log_has_error: bool,
    log_retry_rect: [i32; 4], // [x0, y0, x1, y1] in screen coordinates
    log_high_retry_rect: [i32; 4], // [x0, y0, x1, y1] in screen coordinates
    log_model_rect: [i32; 4], // [x0, y0, x1, y1] in screen coordinates
    log_detail_rect: [i32; 4], // [x0, y0, x1, y1] in screen coordinates
    log_detail_bars: u8,       // 1 = errors, 2 = summary, 3 = full
    log_steps_rect: [i32; 4],  // [x0, y0, x1, y1] in screen coordinates
    log_max_steps: usize,
    log_model_label: &'static str,
    log_text: String,
    log_wrapped_text: String,
    log_wrapped_max_chars: usize,
    log_style: Vec<Attribute<Style>>,
    log_line_count: i32,
    log_scroll_y: i32,
    model_picker_open: bool,
    model_items: Vec<String>,
    part_assemblies: HashMap<String, String>,
    show_parts: bool,
    active_model_name: String,
    model_scroll_y: i32,
    model_grid_rect: [i32; 4], // [x0, y0, x1, y1]
    model_grid_cols: usize,
    model_grid_rows: usize,
    model_thumbnails: HashMap<String, ModelThumbnail>,
    compiling_thumbnails: HashSet<String>,
    failed_thumbnails: HashSet<String>,
    failed_thumbnail_reasons: HashMap<String, String>,
    assembly_colors: HashMap<String, rgba8>,
    assembly_roots: HashSet<String>,
    loading_model_name: Option<String>,
    loading_progress: f32,
    loading_failed: bool,
    busy_model_name: Option<String>,
    calm_down_active: bool,
    opaque_backdrop: bool,
    clear_background: bool,
    llm_waiting_phase: Option<f32>,
    llm_progress_fraction: Option<f32>,
    llm_progress_label: Option<String>,
    celebration_phase: Option<f32>,
    speech_available: bool,
}

impl CodeOverlay {
    pub fn new(source: String, spans: Vec<HighlightSpan>, speech_available: bool) -> Self {
        let line_count = source.lines().count() as i32;
        Self {
            source,
            style: spans_to_styles(spans),
            line_count,
            wrapped_source: String::new(),
            wrapped_style: Vec::new(),
            wrapped_line_count: line_count,
            cached_wrap_width_px: 0,
            cached_wrap_scale_num: 0,
            code_errors: Vec::new(),
            cached_squiggles: Vec::new(),
            selected_error_index: None,
            selected_error_popup_rect: [0, 0, 0, 0],
            cached_code_top: 0,
            cached_text_left: 0,
            model_name_rect: [0, 0, 0, 0],
            trash_rect: [0, 0, 0, 0],
            rename_text: None,
            cached_size: xy { x: 0, y: 0 },
            cached_scroll_y: 0,
            cached_status: String::new(),
            cached_prompt: String::new(),
            cached_has_key: false,
            cached_prompt_focused: false,
            cached_ime_height_px: 0,
            dirty: true,
            last_thumb_rebuild: None,
            hud_dirty: true,
            cached_hud_overlay_open: true,
            canvas: None,
            panel_commands: Vec::new(),
            hud_commands: Vec::new(),
            panel_ready: false,
            hud_ready: false,
            thumbnail_slots: HashMap::new(),
            dirty_thumbnails: HashSet::new(),
            sprite_slots: HashMap::new(),
            line_height_px: 28,
            font_scale: 1.0,
            handle_width: 48,
            prompt_rect: [0, 0, 0, 0],
            mic_rect: [0, 0, 0, 0],
            camera_rect: [0, 0, 0, 0],
            hud_prompt_rect: [0, 0, 0, 0],
            hud_mic_rect: [0, 0, 0, 0],
            hud_camera_rect: [0, 0, 0, 0],
            bug_rect: [0, 0, 0, 0],
            builtins_rect: [0, 0, 0, 0],
            builtin_search_rect: [0, 0, 0, 0],
            models_rect: [0, 0, 0, 0],
            parts_rect: [0, 0, 0, 0],
            view_mode_rect: [0, 0, 0, 0],
            wireframe_rect: [0, 0, 0, 0],
            submit_rect: [0, 0, 0, 0],
            language_rect: [0, 0, 0, 0],
            code_toggle_rect: [0, 0, 0, 0],
            speech_language: SpeechLanguage::English,
            submit_state: SubmitButtonState::Idle,
            submit_visible: false,
            status_rect: [0, 0, 0, 0],
            render_mode: RenderMode::Lit,
            wireframe: false,
            log_viewer_open: false,
            builtin_docs_open: false,
            builtin_docs_text: String::new(),
            builtin_search_text: String::new(),
            builtin_raw_styles: Vec::new(),
            log_has_error: false,
            log_retry_rect: [0, 0, 0, 0],
            log_high_retry_rect: [0, 0, 0, 0],
            log_model_rect: [0, 0, 0, 0],
            log_detail_rect: [0, 0, 0, 0],
            log_detail_bars: 2,
            log_steps_rect: [0, 0, 0, 0],
            log_max_steps: crate::harness::MAX_HARNESS_STEPS,
            log_model_label: "Auto",
            log_text: String::new(),
            log_wrapped_text: String::new(),
            log_wrapped_max_chars: 0,
            log_style: Vec::new(),
            log_line_count: 0,
            log_scroll_y: 0,
            model_picker_open: false,
            model_items: Vec::new(),
            part_assemblies: HashMap::new(),
            show_parts: false,
            active_model_name: String::new(),
            model_scroll_y: 0,
            model_grid_rect: [0, 0, 0, 0],
            model_grid_cols: 1,
            model_grid_rows: 1,
            model_thumbnails: HashMap::new(),
            compiling_thumbnails: HashSet::new(),
            failed_thumbnails: HashSet::new(),
            failed_thumbnail_reasons: HashMap::new(),
            assembly_colors: HashMap::new(),
            assembly_roots: HashSet::new(),
            loading_model_name: None,
            loading_progress: 0.0,
            loading_failed: false,
            busy_model_name: None,
            calm_down_active: false,
            opaque_backdrop: false,
            clear_background: false,
            llm_waiting_phase: None,
            llm_progress_fraction: None,
            llm_progress_label: None,
            celebration_phase: None,
            speech_available,
        }
    }

    pub fn set_source(&mut self, source: String, spans: Vec<HighlightSpan>) {
        self.line_count = source.lines().count() as i32;
        self.source = source;
        self.style = spans_to_styles(spans);
        self.wrapped_source.clear();
        self.wrapped_style.clear();
        self.wrapped_line_count = self.line_count;
        self.cached_wrap_width_px = 0;
        self.cached_wrap_scale_num = 0;
        self.cached_squiggles.clear();
        self.selected_error_index = None;
        self.selected_error_popup_rect = [0, 0, 0, 0];
        self.dirty = true;
    }

    pub fn set_code_errors(&mut self, errors: Vec<CodeError>) {
        if self.code_errors != errors {
            self.code_errors = errors;
            self.selected_error_index = None;
            self.selected_error_popup_rect = [0, 0, 0, 0];
            self.cached_wrap_width_px = 0;
            self.cached_squiggles.clear();
            self.dirty = true;
        }
    }

    pub fn set_rename_text(&mut self, text: Option<String>) {
        if self.rename_text != text {
            self.rename_text = text;
            self.dirty = true;
        }
    }

    pub fn is_model_name_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
        if open_progress <= 0.5
            || self.model_picker_open
            || self.log_viewer_open
            || self.model_name_rect[2] <= self.model_name_rect[0]
        {
            return false;
        }
        let local_x = x - self.panel_offset_x(view_size, open_progress) as i32;
        let pad = 12;
        local_x >= self.model_name_rect[0] - pad
            && local_x <= self.model_name_rect[2] + pad
            && y >= self.model_name_rect[1] - pad
            && y <= self.model_name_rect[3] + pad
    }

    pub fn is_trash_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
        if open_progress <= 0.5
            || self.model_picker_open
            || self.log_viewer_open
            || self.rename_text.is_some()
            || self.trash_rect[2] <= self.trash_rect[0]
        {
            return false;
        }
        let local_x = x - self.panel_offset_x(view_size, open_progress) as i32;
        let pad = 12;
        local_x >= self.trash_rect[0] - pad
            && local_x <= self.trash_rect[2] + pad
            && y >= self.trash_rect[1] - pad
            && y <= self.trash_rect[3] + pad
    }

    pub fn remove_thumbnail(&mut self, name: &str) {
        self.model_thumbnails.remove(name);
        self.thumbnail_slots.remove(name);
        self.dirty_thumbnails.remove(name);
        self.compiling_thumbnails.remove(name);
        self.failed_thumbnails.remove(name);
        self.failed_thumbnail_reasons.remove(name);
        self.model_items.retain(|item| item != name);
        self.dirty = true;
    }

    pub fn rename_thumbnail(&mut self, old_name: &str, new_name: &str) {
        if let Some(thumb) = self.model_thumbnails.remove(old_name) {
            self.model_thumbnails.insert(new_name.to_string(), thumb);
        }
        if let Some(slot) = self.thumbnail_slots.remove(old_name) {
            self.thumbnail_slots.insert(new_name.to_string(), slot);
        }
        if self.dirty_thumbnails.remove(old_name) {
            self.dirty_thumbnails.insert(new_name.to_string());
        }
        if self.compiling_thumbnails.remove(old_name) {
            self.compiling_thumbnails.insert(new_name.to_string());
        }
        if self.failed_thumbnails.remove(old_name) {
            self.failed_thumbnails.insert(new_name.to_string());
        }
        if let Some(reason) = self.failed_thumbnail_reasons.remove(old_name) {
            self.failed_thumbnail_reasons
                .insert(new_name.to_string(), reason);
        }
        self.dirty = true;
    }

    pub fn handle_code_tap(
        &mut self,
        view_size: size,
        open_progress: f32,
        x: i32,
        y: i32,
    ) -> bool {
        if open_progress <= 0.5
            || self.model_picker_open
            || self.log_viewer_open
            || self.cached_code_top <= 0
        {
            return false;
        }
        let local_x = x - self.panel_offset_x(view_size, open_progress) as i32;
        if self.selected_error_index.is_some()
            && self.selected_error_popup_rect[2] > self.selected_error_popup_rect[0]
        {
            let [px0, py0, px1, py1] = self.selected_error_popup_rect;
            if local_x >= px0 && local_x <= px1 && y >= py0 && y <= py1 {
                self.selected_error_index = None;
                self.selected_error_popup_rect = [0, 0, 0, 0];
                self.dirty = true;
                return true;
            }
        }
        if local_x < self.handle_width || y < self.cached_code_top {
            if self.selected_error_index.is_some() {
                self.selected_error_index = None;
                self.selected_error_popup_rect = [0, 0, 0, 0];
                self.dirty = true;
                return true;
            }
            return false;
        }
        let mut best_hit: Option<(i32, usize)> = None;
        for &(line_idx, sx0, sx1, err_idx) in &self.cached_squiggles {
            let line_y0 = self.cached_code_top - self.cached_scroll_y + line_idx * self.line_height_px;
            let line_y1 = line_y0 + self.line_height_px;
            if y < line_y0 - 6 || y > line_y1 + 6 {
                continue;
            }
            let abs_x0 = self.cached_text_left + sx0;
            let abs_x1 = self.cached_text_left + sx1;
            let horiz_dist = if local_x < abs_x0 {
                abs_x0 - local_x
            } else if local_x > abs_x1 {
                local_x - abs_x1
            } else {
                0
            };
            if best_hit.is_none_or(|(best_dist, _)| horiz_dist < best_dist) {
                best_hit = Some((horiz_dist, err_idx));
            }
        }
        if let Some((_, err_idx)) = best_hit {
            if self.selected_error_index == Some(err_idx) {
                self.selected_error_index = None;
            } else {
                self.selected_error_index = Some(err_idx);
            }
            self.dirty = true;
            return true;
        }
        if self.selected_error_index.is_some() {
            self.selected_error_index = None;
            self.selected_error_popup_rect = [0, 0, 0, 0];
            self.dirty = true;
            return true;
        }
        false
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn handle_width(&self) -> i32 {
        self.handle_width
    }

    pub fn is_handle_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
        let handle_x = self.panel_offset_x(view_size, open_progress) as i32;
        let tab_h = (view_size.y as i32 / 4).clamp(200, 420);
        let tab_y0 = (view_size.y as i32 - tab_h) / 2;
        let tab_y1 = tab_y0 + tab_h;
        let hit_pad = 48;
        x >= handle_x - hit_pad
            && x <= handle_x + self.handle_width + hit_pad
            && y >= tab_y0 - 48
            && y <= tab_y1 + 48
    }

    pub fn is_prompt_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
        if open_progress <= 0.5 {
            if self.hud_prompt_rect[2] <= self.hud_prompt_rect[0] {
                return false;
            }
            let pad = 20;
            return x >= self.hud_prompt_rect[0] - pad
                && x <= self.hud_prompt_rect[2] + pad
                && y >= self.hud_prompt_rect[1] - pad
                && y <= self.hud_prompt_rect[3] + pad;
        }
        let local_x = x - self.panel_offset_x(view_size, open_progress) as i32;
        let pad = 24;
        local_x >= self.prompt_rect[0] - pad
            && local_x <= self.prompt_rect[2] + pad
            && y >= self.prompt_rect[1] - pad
            && y <= self.prompt_rect[3] + pad
    }

    pub fn is_mic_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
        if open_progress <= 0.5 {
            if self.hud_mic_rect[2] <= self.hud_mic_rect[0] {
                return false;
            }
            let pad = 20;
            return x >= self.hud_mic_rect[0] - pad
                && x <= self.hud_mic_rect[2] + pad
                && y >= self.hud_mic_rect[1] - pad
                && y <= self.hud_mic_rect[3] + pad;
        }
        if self.mic_rect[2] <= self.mic_rect[0] {
            return false;
        }
        let local_x = x - self.panel_offset_x(view_size, open_progress) as i32;
        let pad = 20;
        local_x >= self.mic_rect[0] - pad
            && local_x <= self.mic_rect[2] + pad
            && y >= self.mic_rect[1] - pad
            && y <= self.mic_rect[3] + pad
    }

    pub fn is_camera_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
        if open_progress <= 0.5 {
            if self.hud_camera_rect[2] <= self.hud_camera_rect[0] {
                return false;
            }
            let pad = 20;
            return x >= self.hud_camera_rect[0] - pad
                && x <= self.hud_camera_rect[2] + pad
                && y >= self.hud_camera_rect[1] - pad
                && y <= self.hud_camera_rect[3] + pad;
        }
        if self.camera_rect[2] <= self.camera_rect[0] {
            return false;
        }
        let local_x = x - self.panel_offset_x(view_size, open_progress) as i32;
        let pad = 20;
        local_x >= self.camera_rect[0] - pad
            && local_x <= self.camera_rect[2] + pad
            && y >= self.camera_rect[1] - pad
            && y <= self.camera_rect[3] + pad
    }

    pub fn is_bug_hit(&self, x: i32, y: i32) -> bool {
        if self.bug_rect[2] <= self.bug_rect[0] {
            return false;
        }
        let pad = 20;
        x >= self.bug_rect[0] - pad
            && x <= self.bug_rect[2] + pad
            && y >= self.bug_rect[1] - pad
            && y <= self.bug_rect[3] + pad
    }

    pub fn is_builtins_hit(&self, x: i32, y: i32) -> bool {
        let [x0, y0, x1, y1] = self.builtins_rect;
        x1 > x0 && x >= x0 - 20 && x <= x1 + 20 && y >= y0 - 20 && y <= y1 + 20
    }

    pub fn is_builtin_docs_open(&self) -> bool {
        self.builtin_docs_open
    }

    pub fn is_builtin_search_hit(&self, x: i32, y: i32) -> bool {
        let [x0, y0, x1, y1] = self.builtin_search_rect;
        self.builtin_docs_open
            && x1 > x0
            && x >= x0 - 16
            && x <= x1 + 16
            && y >= y0 - 16
            && y <= y1 + 16
    }

    pub fn builtin_search_text(&self) -> &str {
        &self.builtin_search_text
    }

    pub fn is_models_hit(&self, x: i32, y: i32) -> bool {
        if self.models_rect[2] <= self.models_rect[0] {
            return false;
        }
        let pad = 20;
        x >= self.models_rect[0] - pad
            && x <= self.models_rect[2] + pad
            && y >= self.models_rect[1] - pad
            && y <= self.models_rect[3] + pad
    }

    pub fn is_parts_hit(&self, x: i32, y: i32) -> bool {
        if self.parts_rect[2] <= self.parts_rect[0] {
            return false;
        }
        let pad = 20;
        x >= self.parts_rect[0] - pad
            && x <= self.parts_rect[2] + pad
            && y >= self.parts_rect[1] - pad
            && y <= self.parts_rect[3] + pad
    }

    pub fn is_view_mode_hit(&self, x: i32, y: i32) -> bool {
        if self.view_mode_rect[2] <= self.view_mode_rect[0] {
            return false;
        }
        let pad = 20;
        x >= self.view_mode_rect[0] - pad
            && x <= self.view_mode_rect[2] + pad
            && y >= self.view_mode_rect[1] - pad
            && y <= self.view_mode_rect[3] + pad
    }

    pub fn is_code_toggle_hit(&self, x: i32, y: i32) -> bool {
        if self.code_toggle_rect[2] <= self.code_toggle_rect[0] {
            return false;
        }
        let pad = 20;
        x >= self.code_toggle_rect[0] - pad
            && x <= self.code_toggle_rect[2] + pad
            && y >= self.code_toggle_rect[1] - pad
            && y <= self.code_toggle_rect[3] + pad
    }

    pub fn is_language_hit(&self, x: i32, y: i32) -> bool {
        if self.language_rect[2] <= self.language_rect[0] {
            return false;
        }
        let pad = 20;
        x >= self.language_rect[0] - pad
            && x <= self.language_rect[2] + pad
            && y >= self.language_rect[1] - pad
            && y <= self.language_rect[3] + pad
    }

    pub fn set_speech_language(&mut self, language: SpeechLanguage) {
        if self.speech_language != language {
            self.speech_language = language;
            self.hud_dirty = true;
        }
    }

    pub fn is_wireframe_hit(&self, x: i32, y: i32) -> bool {
        if self.wireframe_rect[2] <= self.wireframe_rect[0] {
            return false;
        }
        let pad = 20;
        x >= self.wireframe_rect[0] - pad
            && x <= self.wireframe_rect[2] + pad
            && y >= self.wireframe_rect[1] - pad
            && y <= self.wireframe_rect[3] + pad
    }

    pub fn is_submit_hit(&self, x: i32, y: i32) -> bool {
        if !self.submit_visible || self.submit_rect[2] <= self.submit_rect[0] {
            return false;
        }
        let pad = 20;
        x >= self.submit_rect[0] - pad
            && x <= self.submit_rect[2] + pad
            && y >= self.submit_rect[1] - pad
            && y <= self.submit_rect[3] + pad
    }

    pub fn set_submit_visible(&mut self, visible: bool) {
        if self.submit_visible != visible {
            self.submit_visible = visible;
            self.hud_dirty = true;
            self.dirty = true;
        }
    }

    pub fn set_submit_state(&mut self, state: SubmitButtonState) {
        if self.submit_state != state {
            self.submit_state = state;
            self.hud_dirty = true;
        }
    }

    pub fn submit_state(&self) -> SubmitButtonState {
        self.submit_state
    }

    pub fn set_view_mode(&mut self, render_mode: RenderMode, wireframe: bool) {
        if self.render_mode != render_mode || self.wireframe != wireframe {
            self.render_mode = render_mode;
            self.wireframe = wireframe;
            self.hud_dirty = true;
        }
    }

    pub fn is_model_picker_open(&self) -> bool {
        self.model_picker_open
    }

    pub fn set_model_picker(
        &mut self,
        open: bool,
        items: Vec<String>,
        active_model_name: String,
    ) {
        self.set_model_picker_with_parts(
            open,
            items,
            HashMap::new(),
            self.show_parts,
            active_model_name,
        );
    }

    pub fn set_model_picker_with_parts(
        &mut self,
        open: bool,
        items: Vec<String>,
        part_assemblies: HashMap<String, String>,
        show_parts: bool,
        active_model_name: String,
    ) {
        self.model_picker_open = open;
        self.show_parts = show_parts;
        if open {
            self.log_viewer_open = false;
            self.builtin_docs_open = false;
            self.model_items = items;
            self.assembly_roots = part_assemblies.values().cloned().collect();
            self.assembly_colors = build_assembly_color_map(&self.assembly_roots);
            self.part_assemblies = part_assemblies;
            if !self.model_items.iter().any(|item| item == NEW_MODEL_ITEM) {
                self.model_items.push(NEW_MODEL_ITEM.to_string());
            }
            self.active_model_name = active_model_name;
            self.model_scroll_y = 0;
        }
        self.last_thumb_rebuild = None;
        self.dirty = true;
        self.hud_dirty = true;
    }

    pub fn set_opaque_backdrop(&mut self, opaque: bool) {
        if self.opaque_backdrop != opaque {
            self.opaque_backdrop = opaque;
            self.dirty = true;
        }
    }

    pub fn set_clear_background(&mut self, clear: bool) {
        self.clear_background = clear;
    }

    pub fn set_llm_waiting_phase(&mut self, phase: Option<f32>) {
        let changed = match (self.llm_waiting_phase, phase) {
            (None, None) => false,
            (Some(a), Some(b)) => (a - b).abs() > 0.01,
            _ => true,
        };
        if changed {
            self.llm_waiting_phase = phase;
            self.hud_dirty = true;
        }
    }

    pub fn set_llm_progress(&mut self, fraction: Option<f32>, label: Option<String>) {
        let frac_changed = match (self.llm_progress_fraction, fraction) {
            (None, None) => false,
            (Some(a), Some(b)) => (a - b).abs() > 0.005,
            _ => true,
        };
        if frac_changed || self.llm_progress_label != label {
            self.llm_progress_fraction = fraction;
            self.llm_progress_label = label;
            self.hud_dirty = true;
        }
    }

    pub fn set_celebration_phase(&mut self, phase: Option<f32>) {
        let changed = match (self.celebration_phase, phase) {
            (None, None) => false,
            (Some(a), Some(b)) => (a - b).abs() > 0.01,
            _ => true,
        };
        if changed {
            self.celebration_phase = phase;
            self.hud_dirty = true;
        }
    }

    pub fn set_calm_down_active(&mut self, active: bool) {
        if self.calm_down_active != active {
            self.calm_down_active = active;
            self.hud_dirty = true;
        }
    }

    pub fn set_busy_model(&mut self, name: Option<String>) {
        if self.busy_model_name != name {
            self.busy_model_name = name;
            self.dirty = true;
        }
    }

    pub fn set_loading_model(&mut self, name: Option<String>) {
        if self.loading_model_name != name {
            self.loading_model_name = name;
            self.loading_progress = if self.loading_model_name.is_some() {
                0.08
            } else {
                0.0
            };
            self.loading_failed = false;
            self.dirty = true;
        }
    }

    pub fn set_loading_failed(&mut self, failed: bool) {
        if self.loading_failed != failed {
            self.loading_failed = failed;
            if self.loading_model_name.is_some() {
                self.dirty = true;
            }
        }
    }

    pub fn set_loading_progress(&mut self, progress: f32) {
        let clamped = progress.clamp(0.0, 1.0);
        if (self.loading_progress - clamped).abs() > 0.01 {
            self.loading_progress = clamped;
            if self.loading_model_name.is_some() {
                self.dirty = true;
            }
        }
    }

    pub fn set_active_model_highlight(&mut self, name: String) {
        if self.active_model_name != name {
            self.active_model_name = name;
            self.dirty = true;
        }
    }

    pub fn set_thumbnail(&mut self, name: String, width: u32, height: u32, rgba: Vec<u8>) {
        self.compiling_thumbnails.remove(&name);
        self.failed_thumbnails.remove(&name);
        self.failed_thumbnail_reasons.remove(&name);
        self.dirty_thumbnails.insert(name.clone());
        self.model_thumbnails.insert(
            name,
            ModelThumbnail {
                width,
                height,
                rgba: ThumbnailData::Owned(rgba),
            },
        );
        if self.model_picker_open || self.log_viewer_open {
            self.dirty = true;
        }
    }

    pub fn set_thumbnail_mapped(
        &mut self,
        name: String,
        width: u32,
        height: u32,
        mmap: Arc<memmap2::Mmap>,
    ) {
        self.compiling_thumbnails.remove(&name);
        self.failed_thumbnails.remove(&name);
        self.failed_thumbnail_reasons.remove(&name);
        self.dirty_thumbnails.insert(name.clone());
        self.model_thumbnails.insert(
            name,
            ModelThumbnail {
                width,
                height,
                rgba: ThumbnailData::Mapped(mmap),
            },
        );
        if self.model_picker_open || self.log_viewer_open {
            self.dirty = true;
        }
    }

    pub fn set_thumbnail_compiling(&mut self, name: String) {
        self.failed_thumbnails.remove(&name);
        self.failed_thumbnail_reasons.remove(&name);
        self.compiling_thumbnails.insert(name);
        if self.model_picker_open || self.log_viewer_open {
            self.dirty = true;
        }
    }

    pub fn set_thumbnail_failed(&mut self, name: String, reason: String) {
        self.compiling_thumbnails.remove(&name);
        self.failed_thumbnails.insert(name.clone());
        self.failed_thumbnail_reasons.insert(name, reason);
        if self.model_picker_open || self.log_viewer_open {
            self.dirty = true;
        }
    }

    pub fn format_thumbnail_status(&self) -> String {
        let mut lines = Vec::new();
        let mut ongoing: Vec<&String> = self.compiling_thumbnails.iter().collect();
        ongoing.sort();
        let mut failed: Vec<(&String, String)> = self
            .failed_thumbnails
            .iter()
            .map(|name| {
                let reason = self
                    .failed_thumbnail_reasons
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| "failed".to_string());
                (name, reason)
            })
            .collect();
        failed.sort_by(|left, right| left.0.cmp(right.0));

        if ongoing.is_empty() && failed.is_empty() {
            return String::new();
        }
        lines.push("=== THUMBNAILS ===".to_string());
        if !ongoing.is_empty() {
            let names: Vec<&str> = ongoing.iter().map(|s| s.as_str()).collect();
            lines.push(format!("ongoing ({}): {}", ongoing.len(), names.join(", ")));
        }
        if !failed.is_empty() {
            lines.push(format!("failed ({}):", failed.len()));
            for (name, reason) in failed {
                let short_reason = if reason.chars().count() > 96 {
                    let prefix: String = reason.chars().take(96).collect();
                    format!("{prefix}...")
                } else {
                    reason
                };
                lines.push(format!("  {name}: {short_reason}"));
            }
        }
        lines.join("\n")
    }

    pub fn has_thumbnail(&self, name: &str) -> bool {
        self.model_thumbnails.contains_key(name)
    }

    pub fn scroll_models(&mut self, _delta_y: i32, _view_height: u32) {
        // All model thumbnails are sized to fit on screen without scrolling.
    }

    pub fn hit_test_model_item(
        &self,
        view_size: size,
        open_progress: f32,
        x: i32,
        y: i32,
    ) -> Option<String> {
        if !self.model_picker_open || self.model_items.is_empty() {
            return None;
        }
        let local_x = x - self.panel_offset_x(view_size, open_progress) as i32;
        let [gx0, gy0, gx1, gy1] = self.model_grid_rect;
        if local_x < gx0 || local_x >= gx1 || y < gy0 || y >= gy1 {
            return None;
        }
        let cols = self.model_grid_cols.max(1) as i32;
        let rows = self.model_grid_rows.max(1) as i32;
        let col = ((local_x - gx0) * cols / (gx1 - gx0).max(1)).clamp(0, cols - 1);
        let row = ((y - gy0) * rows / (gy1 - gy0).max(1)).clamp(0, rows - 1);
        let index = (row * cols + col) as usize;
        self.model_items.get(index).cloned()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn is_log_viewer_open(&self) -> bool {
        self.log_viewer_open
    }

    pub fn is_log_retry_hit(&self, x: i32, y: i32) -> bool {
        if !self.log_viewer_open || self.builtin_docs_open || !self.log_has_error || self.log_retry_rect[2] <= self.log_retry_rect[0] {
            return false;
        }
        let pad = 20;
        x >= self.log_retry_rect[0] - pad
            && x <= self.log_retry_rect[2] + pad
            && y >= self.log_retry_rect[1] - pad
            && y <= self.log_retry_rect[3] + pad
    }

    pub fn is_log_high_retry_hit(&self, x: i32, y: i32) -> bool {
        if !self.log_viewer_open
            || self.builtin_docs_open
            || !self.log_has_error
            || self.log_high_retry_rect[2] <= self.log_high_retry_rect[0]
        {
            return false;
        }
        let pad = 20;
        x >= self.log_high_retry_rect[0] - pad
            && x <= self.log_high_retry_rect[2] + pad
            && y >= self.log_high_retry_rect[1] - pad
            && y <= self.log_high_retry_rect[3] + pad
    }

    pub fn is_log_model_hit(&self, x: i32, y: i32) -> bool {
        if !self.log_viewer_open || self.builtin_docs_open || self.log_model_rect[2] <= self.log_model_rect[0] {
            return false;
        }
        let pad = 16;
        x >= self.log_model_rect[0] - pad
            && x <= self.log_model_rect[2] + pad
            && y >= self.log_model_rect[1] - pad
            && y <= self.log_model_rect[3] + pad
    }

    pub fn is_log_detail_hit(&self, x: i32, y: i32) -> bool {
        if !self.log_viewer_open || self.builtin_docs_open || self.log_detail_rect[2] <= self.log_detail_rect[0] {
            return false;
        }
        let pad = 16;
        x >= self.log_detail_rect[0] - pad
            && x <= self.log_detail_rect[2] + pad
            && y >= self.log_detail_rect[1] - pad
            && y <= self.log_detail_rect[3] + pad
    }

    pub fn set_log_detail_bars(&mut self, bars: u8) {
        let clamped = bars.clamp(1, 3);
        if self.log_detail_bars != clamped {
            self.log_detail_bars = clamped;
            self.dirty = true;
        }
    }

    pub fn is_log_steps_hit(&self, x: i32, y: i32) -> bool {
        if !self.log_viewer_open || self.builtin_docs_open || self.log_steps_rect[2] <= self.log_steps_rect[0] {
            return false;
        }
        let pad = 12;
        x >= self.log_steps_rect[0] - pad
            && x <= self.log_steps_rect[2] + pad
            && y >= self.log_steps_rect[1] - pad
            && y <= self.log_steps_rect[3] + pad
    }

    pub fn set_log_max_steps(&mut self, max_steps: usize) {
        if self.log_max_steps != max_steps {
            self.log_max_steps = max_steps;
            self.dirty = true;
        }
    }

    pub fn set_log_model_label(&mut self, label: &'static str) {
        if self.log_model_label != label {
            self.log_model_label = label;
            self.dirty = true;
        }
    }

    pub fn set_log_has_error(&mut self, has_error: bool) {
        if self.log_has_error != has_error {
            self.log_has_error = has_error;
            self.dirty = true;
            self.hud_dirty = true;
        }
    }

    pub fn set_font_scale(&mut self, font_scale: f32) {
        let clamped = font_scale.clamp(0.7, 2.5);
        if (self.font_scale - clamped).abs() > 0.01 {
            self.font_scale = clamped;
            self.dirty = true;
        }
    }

    pub fn set_log_viewer(&mut self, open: bool, formatted_text: String) {
        self.log_viewer_open = open;
        self.builtin_docs_open = false;
        if open {
            self.model_picker_open = false;
            self.update_log_text(formatted_text);
            self.log_scroll_y = 0;
        }
        self.dirty = true;
        self.hud_dirty = true;
    }

    pub fn set_builtin_docs_viewer(&mut self, open: bool, formatted_text: String) {
        self.builtin_docs_open = open;
        self.log_viewer_open = open;
        self.builtin_search_rect = [0, 0, 0, 0];
        if open {
            self.model_picker_open = false;
            self.log_has_error = false;
            self.builtin_docs_text = formatted_text;
            self.builtin_search_text.clear();
            self.refresh_builtin_docs_text();
            self.log_scroll_y = 0;
        }
        self.dirty = true;
        self.hud_dirty = true;
    }

    pub fn set_builtin_search(&mut self, query: String) {
        if self.builtin_search_text == query {
            return;
        }
        self.builtin_search_text = query;
        self.refresh_builtin_docs_text();
        self.log_scroll_y = 0;
        self.dirty = true;
    }

    fn refresh_builtin_docs_text(&mut self) {
        let query = self.builtin_search_text.trim().to_lowercase();
        let filtered = if query.is_empty() {
            self.builtin_docs_text.clone()
        } else {
            let matches: Vec<&str> = self
                .builtin_docs_text
                .lines()
                .filter(|line| {
                    line.trim_start().starts_with("fn ") && line.to_lowercase().contains(&query)
                })
                .collect();
            let suffix = if matches.len() == 1 { "" } else { "es" };
            let mut out = format!(
                "# Builtin Functions — {} match{}\n\n```ulam\n",
                matches.len(),
                suffix
            );
            if matches.is_empty() {
                out.push_str("// No matching builtins\n");
            } else {
                out.push_str(&matches.join("\n"));
                out.push('\n');
            }
            out.push_str("```\n");
            out
        };
        self.update_log_text(filtered.clone());
        self.builtin_raw_styles = spans_to_styles(ulam::highlight::highlight_to_spans(&filtered));
    }

    pub fn update_log_text(&mut self, formatted_text: String) {
        self.log_text = formatted_text;
        self.log_wrapped_max_chars = 0;
        self.log_wrapped_text.clear();
        self.log_line_count = self.log_text.lines().count() as i32;
        let text_len = self.log_text.len();
        self.log_style = if text_len > 0 {
            vec![Attribute {
                range: 0..text_len,
                attribute: Style {
                    color: rgb {
                        r: srgb_to_linear(222),
                        g: srgb_to_linear(230),
                        b: srgb_to_linear(240),
                    },
                    style: FontStyle::Normal,
                },
            }]
        } else {
            Vec::new()
        };
        self.dirty = true;
    }

    pub fn scroll_log(&mut self, delta_y: i32, view_height: u32) -> bool {
        let content_height = (self.log_line_count + 6) * self.line_height_px;
        let max_scroll = (content_height - view_height as i32).max(0);
        let next_scroll = (self.log_scroll_y + delta_y).clamp(0, max_scroll);
        if next_scroll != self.log_scroll_y {
            self.log_scroll_y = next_scroll;
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn is_status_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
        if self.status_rect[2] <= self.status_rect[0] {
            return false;
        }
        let local_x = x - self.panel_offset_x(view_size, open_progress) as i32;
        let pad = 20;
        local_x >= self.status_rect[0] - pad
            && local_x <= self.status_rect[2] + pad
            && y >= self.status_rect[1] - pad
            && y <= self.status_rect[3] + pad
    }

    pub fn panel_offset_x(&self, view_size: size, open_progress: f32) -> f32 {
        let closed_x = (view_size.x as i32 - self.handle_width).max(0) as f32;
        (1.0 - open_progress.clamp(0.0, 1.0)) * closed_x
    }

    pub fn max_scroll_y(&self, view_height: u32) -> i32 {
        let lines = if self.cached_wrap_width_px > 0 {
            self.wrapped_line_count
        } else {
            self.line_count
        };
        let content_height = (lines + 10) * self.line_height_px;
        (content_height - view_height as i32).max(0)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        context: &Context,
        commands: &mut Commands,
        target: Arc<ImageView>,
        view_size: size,
        open_progress: f32,
        scroll_y: i32,
        status: &str,
        prompt: &str,
        has_key: bool,
        prompt_focused: bool,
        ime_height_px: i32,
    ) -> UiResult {
        let expanded_prompt = prompt_focused && has_key;
        let overlay_open = open_progress > 0.5;
        let need_rebuild = self.dirty
            || !self.panel_ready
            || self.cached_size != view_size
            || self.cached_scroll_y != scroll_y
            || self.cached_status != status
            || self.cached_prompt != prompt
            || self.cached_has_key != has_key
            || self.cached_prompt_focused != prompt_focused
            || self.cached_ime_height_px != ime_height_px;

        let need_hud_rebuild = self.hud_dirty
            || !self.hud_ready
            || self.cached_size != view_size
            || self.cached_prompt_focused != prompt_focused
            || self.cached_has_key != has_key
            || self.cached_hud_overlay_open != overlay_open;

        if need_rebuild {
            self.rebuild_image(
                view_size,
                scroll_y,
                status,
                prompt,
                has_key,
                prompt_focused,
                ime_height_px,
            );
            if self.model_picker_open {
                self.last_thumb_rebuild = Some(std::time::Instant::now());
            }
            self.panel_ready = true;
            self.dirty = false;
        }

        if need_hud_rebuild {
            self.rebuild_hud_image(view_size, expanded_prompt, overlay_open, has_key);
            self.cached_hud_overlay_open = overlay_open;
            self.hud_ready = true;
            self.hud_dirty = false;
        }

        if self.canvas.is_none() {
            self.canvas = Some(Canvas::new(context)?);
        }
        let offset_x = if expanded_prompt {
            0.0
        } else {
            self.panel_offset_x(view_size, open_progress)
        };
        let canvas = self.canvas.as_mut().unwrap();

        // Upload any newly loaded or updated thumbnails to bindless color texture slots.
        if !self.dirty_thumbnails.is_empty() {
            let names: Vec<String> = self.dirty_thumbnails.drain().collect();
            for name in names {
                if let Some(thumb) = self.model_thumbnails.get(&name)
                    && thumb.width > 0
                    && thumb.height > 0
                {
                    let raw_bytes: &[u8] = match &thumb.rgba {
                        ThumbnailData::Owned(v) => v.as_slice(),
                        ThumbnailData::Mapped(m) => m.as_ref(),
                    };
                    let pixels: Vec<rgba8> = raw_bytes
                        .chunks_exact(4)
                        .map(|c| {
                            let a = c[3] as u16;
                            rgba8 {
                                r: ((c[0] as u16 * a + 127) / 255) as u8,
                                g: ((c[1] as u16 * a + 127) / 255) as u8,
                                b: ((c[2] as u16 * a + 127) / 255) as u8,
                                a: c[3],
                            }
                        })
                        .collect();
                    let img = Image::new(
                        xy {
                            x: thumb.width,
                            y: thumb.height,
                        },
                        pixels.as_slice(),
                    );
                    if let Some(&(slot, _, _)) = self.thumbnail_slots.get(&name) {
                        canvas.update_color_image(context, slot, img)?;
                        self.thumbnail_slots
                            .insert(name, (slot, thumb.width, thumb.height));
                    } else {
                        let slot = canvas.register_color_image(context, img)?;
                        self.thumbnail_slots
                            .insert(name, (slot, thumb.width, thumb.height));
                    }
                }
            }
        }

        // Pre-upload any procedural icon sprites referenced by panel or HUD commands.
        for cmd in self.panel_commands.iter().chain(self.hud_commands.iter()) {
            if let OverlayCommand::Sprite { key, .. } = cmd
                && !self.sprite_slots.contains_key(key)
            {
                let mut sprite = rasterize_icon_sprite(*key);
                premultiply_sprite(&mut sprite);
                let slot = canvas.register_color_image(context, sprite.as_ref())?;
                self.sprite_slots.insert(*key, slot);
            }
        }

        // Panel layer (single instanced bindless draw call, clears target when viewer skipped).
        canvas.begin_frame();
        emit_overlay_commands(
            context,
            canvas,
            &self.panel_commands,
            &self.thumbnail_slots,
            &self.sprite_slots,
            view_size,
            offset_x,
        )?;
        canvas.flush(context, commands, target.clone(), self.clear_background)?;

        // HUD layer (single instanced bindless draw call at x = 0).
        if !self.hud_commands.is_empty() {
            canvas.begin_frame();
            emit_overlay_commands(
                context,
                canvas,
                &self.hud_commands,
                &self.thumbnail_slots,
                &self.sprite_slots,
                view_size,
                0.0,
            )?;
            canvas.flush(context, commands, target, false)?;
        }

        Ok(())
    }

    fn rebuild_hud_image(
        &mut self,
        view_size: size,
        expanded_prompt: bool,
        overlay_open: bool,
        has_key: bool,
    ) {
        let mut hud_img = OverlaySurface::new(view_size);
        self.bug_rect = [0, 0, 0, 0];
        self.builtins_rect = [0, 0, 0, 0];
        self.builtin_search_rect = [0, 0, 0, 0];
        self.models_rect = [0, 0, 0, 0];
        self.parts_rect = [0, 0, 0, 0];
        self.view_mode_rect = [0, 0, 0, 0];
        self.wireframe_rect = [0, 0, 0, 0];
        self.submit_rect = [0, 0, 0, 0];
        self.language_rect = [0, 0, 0, 0];
        self.code_toggle_rect = [0, 0, 0, 0];
        self.hud_prompt_rect = [0, 0, 0, 0];
        self.hud_mic_rect = [0, 0, 0, 0];
        self.hud_camera_rect = [0, 0, 0, 0];

        if !expanded_prompt {
            let top_inset = (view_size.y as i32 / 18).clamp(96, 192);
            let button_size = (view_size.x.min(view_size.y) as i32 / 10).clamp(112, 160);
            let button_radius = button_size / 2;
            let gap = 20;
            let mut right_edge = view_size.x as i32 - 36;
            let by0 = top_inset;
            let by1 = by0 + button_size;

            if self.log_viewer_open {
                let x0 = 36;
                let x1 = x0 + button_size;
                self.builtins_rect = [x0, by0, x1, by1];
                draw_builtins_button(&mut hud_img.as_mut(), x0, by0, x1, by1, button_radius, true);
            }

            // Language selector pill and one-tap code overlay toggle in top-left corner.
            if !self.log_viewer_open {
                let lang_x0 = 36;
                let lang_x1 = lang_x0 + button_size;
                self.language_rect = [lang_x0, by0, lang_x1, by1];
                draw_language_button(
                    &mut hud_img.as_mut(),
                    view_size,
                    lang_x0,
                    by0,
                    lang_x1,
                    by1,
                    button_radius,
                    self.speech_language,
                );
                if !self.model_picker_open {
                    let code_x0 = lang_x1 + gap;
                    let code_x1 = code_x0 + button_size;
                    self.code_toggle_rect = [code_x0, by0, code_x1, by1];
                    draw_code_toggle_button(
                        &mut hud_img.as_mut(),
                            view_size,
                        code_x0,
                        by0,
                        code_x1,
                        by1,
                        button_radius,
                        overlay_open,
                    );
                }
            }

            // Bug icon button appears when the code overlay is open (not in model grid mode).
            if overlay_open && !self.model_picker_open {
                let bx1 = right_edge;
                let bx0 = (bx1 - button_size).max(0);
                self.bug_rect = [bx0, by0, bx1, by1];
                draw_bug_button(
                    &mut hud_img.as_mut(),
                    bx0,
                    by0,
                    bx1,
                    by1,
                    button_radius,
                    self.log_viewer_open,
                );
                right_edge = bx0 - gap;
            }

            // Model drawer button is always accessible (with or without code overlay).
            let lx1 = right_edge;
            let lx0 = (lx1 - button_size).max(0);
            self.models_rect = [lx0, by0, lx1, by1];
            draw_models_button(
                &mut hud_img.as_mut(),
                lx0,
                by0,
                lx1,
                by1,
                button_radius,
                self.model_picker_open,
            );
            right_edge = lx0 - gap;

            // Wireframe toggle and render-mode cycle buttons are always accessible
            // outside the model grid and log viewer. Inside the model grid, show
            // the parts visibility toggle button instead.
            if self.model_picker_open {
                let px1 = right_edge;
                let px0 = (px1 - button_size).max(0);
                self.parts_rect = [px0, by0, px1, by1];
                draw_parts_button(
                    &mut hud_img.as_mut(),
                    px0,
                    by0,
                    px1,
                    by1,
                    button_radius,
                    self.show_parts,
                );
            } else if !self.log_viewer_open {
                let wx1 = right_edge;
                let wx0 = (wx1 - button_size).max(0);
                self.wireframe_rect = [wx0, by0, wx1, by1];
                draw_wireframe_button(
                    &mut hud_img.as_mut(),
                    wx0,
                    by0,
                    wx1,
                    by1,
                    button_radius,
                    self.wireframe,
                );
                right_edge = wx0 - gap;

                let vx1 = right_edge;
                let vx0 = (vx1 - button_size).max(0);
                self.view_mode_rect = [vx0, by0, vx1, by1];
                draw_view_mode_button(
                    &mut hud_img.as_mut(),
                    vx0,
                    by0,
                    vx1,
                    by1,
                    button_radius,
                    self.render_mode,
                );
                right_edge = vx0 - gap;

                if overlay_open && self.submit_visible {
                    let sx1 = right_edge;
                    let sx0 = (sx1 - button_size).max(0);
                    self.submit_rect = [sx0, by0, sx1, by1];
                    draw_upload_button(
                        &mut hud_img.as_mut(),
                        sx0,
                        by0,
                        sx1,
                        by1,
                        button_radius,
                        self.submit_state,
                    );
                } else {
                    self.submit_rect = [0, 0, 0, 0];
                }
            }

            // Compact floating edit pill in 3D-only mode.
            if !overlay_open && !self.model_picker_open && !self.log_viewer_open {
                let bottom_inset = (view_size.y as i32 / 12).clamp(72, 140);
                let pill_h = (view_size.x.min(view_size.y) as i32 / 11).clamp(96, 136);
                let radius = pill_h / 2;
                let py1 = view_size.y as i32 - bottom_inset;
                let py0 = (py1 - pill_h).max(0);
                if !has_key {
                    let pill_w = pill_h * 2 + 24;
                    let px0 = (view_size.x as i32 - pill_w) / 2;
                    let px1 = px0 + pill_w;
                    self.hud_prompt_rect = [px0, py0, px1, py1];
                    fill_rounded_rect(
                        &mut hud_img.as_mut(),
                        px0,
                        py0,
                        px1,
                        py1,
                        radius,
                        rgba8 {
                            r: 56,
                            g: 132,
                            b: 244,
                            a: 245,
                        },
                    );
                    draw_sparkles_icon(
                        &mut hud_img.as_mut(),
                        (px0 + px1) / 2,
                        (py0 + py1) / 2,
                        radius,
                    );
                } else {
                    let gap = 16;
                    let prompt_w = (view_size.x as i32 / 3).clamp(220, 420);
                    let total_w = prompt_w + gap + pill_h + gap + pill_h;
                    let start_x = ((view_size.x as i32 - total_w) / 2).max(20);
                    let px0 = start_x;
                    let px1 = px0 + prompt_w;
                    let cx0 = px1 + gap;
                    let cx1 = cx0 + pill_h;
                    let mx0 = cx1 + gap;
                    let mx1 = mx0 + pill_h;
                    self.hud_prompt_rect = [px0, py0, px1, py1];
                    self.hud_camera_rect = [cx0, py0, cx1, py1];
                    self.hud_mic_rect = [mx0, py0, mx1, py1];
                    fill_rounded_rect(
                        &mut hud_img.as_mut(),
                        px0,
                        py0,
                        px1,
                        py1,
                        radius,
                        rgba8 {
                            r: 24,
                            g: 32,
                            b: 44,
                            a: 230,
                        },
                    );
                    draw_sparkles_icon(
                        &mut hud_img.as_mut(),
                        px0 + radius + 12,
                        (py0 + py1) / 2,
                        (radius * 3) / 4,
                    );
                    draw_camera_button(&mut hud_img.as_mut(), cx0, py0, cx1, py1, pill_h);
                    draw_mic_button(&mut hud_img.as_mut(), mx0, py0, mx1, py1, pill_h, self.speech_available);
                }
            }
        }

        if let Some(phase) = self.llm_waiting_phase {
            let top_inset = (view_size.y as i32 / 18).clamp(96, 192);
            let button_size = (view_size.x.min(view_size.y) as i32 / 10).clamp(112, 160);
            let bar_h = 16;
            let bar_y0 = top_inset + button_size + 14;
            let bar_y1 = bar_y0 + bar_h;
            let margin = 48;
            let bar_x0 = margin;
            let bar_x1 = (view_size.x as i32 - margin).max(bar_x0 + 1);
            let track_w = bar_x1 - bar_x0;
            // Backdrop pill when over bug panel so progress stays legible.
            if self.log_viewer_open {
                let extra_h = if self.llm_progress_label.is_some() { 44 } else { 0 };
                fill_rounded_rect(
                    &mut hud_img.as_mut(),
                    bar_x0 - 16,
                    bar_y0 - 12,
                    bar_x1 + 16,
                    bar_y1 + 12 + extra_h,
                    20,
                    rgba8 {
                        r: 10,
                        g: 16,
                        b: 28,
                        a: 232,
                    },
                );
            }
            // Track background
            fill_rounded_rect(
                &mut hud_img.as_mut(),
                bar_x0,
                bar_y0,
                bar_x1,
                bar_y1,
                bar_h / 2,
                rgba8 {
                    r: 32,
                    g: 44,
                    b: 64,
                    a: 235,
                },
            );
            if let Some(fraction) = self.llm_progress_fraction {
                let clamped = fraction.clamp(0.03, 1.0);
                let fill_w = (track_w as f32 * clamped).round() as i32;
                let fx1 = (bar_x0 + fill_w.max(bar_h)).min(bar_x1);
                fill_rounded_rect(
                    &mut hud_img.as_mut(),
                    bar_x0,
                    bar_y0,
                    fx1,
                    bar_y1,
                    bar_h / 2,
                    rgba8 {
                        r: 92,
                        g: 175,
                        b: 255,
                        a: 255,
                    },
                );
            } else {
                // Smooth ping-pong gliding indicator when no latency estimate is available.
                let seg_w = (track_w / 3).max(bar_h * 2).min(track_w);
                let travel = (track_w - seg_w).max(0) as f32;
                let t = 0.5 - 0.5 * (phase * std::f32::consts::TAU).cos();
                let sx0 = bar_x0 + (travel * t).round() as i32;
                let sx1 = (sx0 + seg_w).min(bar_x1);
                fill_rounded_rect(
                    &mut hud_img.as_mut(),
                    sx0,
                    bar_y0,
                    sx1,
                    bar_y1,
                    bar_h / 2,
                    rgba8 {
                        r: 92,
                        g: 175,
                        b: 255,
                        a: 255,
                    },
                );
            }
            if let Some(label) = &self.llm_progress_label {
                let font = text::default_font();
                let label_scale = Ratio {
                    num: (font[0].units_per_em() as u32).max(1),
                    div: (font[0].units_per_em() as u32).max(1) * 4,
                };
                hud_img.commands.push(OverlayCommand::Text(QueuedText {
                    text: label.clone(),
                    style: Vec::new(),
                    color: rgb {
                        r: srgb_to_linear(220),
                        g: srgb_to_linear(236),
                        b: srgb_to_linear(255),
                    },
                    scale: label_scale,
                    offset_px: [bar_x0 as f32, (bar_y1 + 8) as f32],
                    clip_rect: [
                        bar_x0 as f32,
                        (bar_y1 + 2) as f32,
                        bar_x1 as f32,
                        (bar_y1 + 56) as f32,
                    ],
                }));
            }
        }

        if let Some(t) = self.celebration_phase {
            draw_celebration_particles(&mut hud_img.as_mut(), view_size, t);
        }

        if self.calm_down_active {
            let cx = view_size.x as i32 / 2;
            let cy = view_size.y as i32 / 2;
            let r = (view_size.x.min(view_size.y) as i32 / 8).clamp(72, 140);
            fill_rounded_rect(
                &mut hud_img.as_mut(),
                cx - r,
                cy - r,
                cx + r,
                cy + r,
                r,
                rgba8 {
                    r: 32,
                    g: 96,
                    b: 168,
                    a: 185,
                },
            );
            let inner = (r * 3) / 4;
            fill_rounded_rect(
                &mut hud_img.as_mut(),
                cx - inner,
                cy - inner,
                cx + inner,
                cy + inner,
                inner,
                rgba8 {
                    r: 132,
                    g: 196,
                    b: 255,
                    a: 140,
                },
            );
            let bar_w = (r / 5).max(10);
            let bar_h = (r * 3) / 4;
            let bar_gap = (r / 4).max(14);
            let white = rgba8 {
                r: 245,
                g: 250,
                b: 255,
                a: 245,
            };
            fill_rounded_rect(
                &mut hud_img.as_mut(),
                cx - bar_gap - bar_w / 2,
                cy - bar_h / 2,
                cx - bar_gap + bar_w / 2,
                cy + bar_h / 2,
                bar_w / 2,
                white,
            );
            fill_rounded_rect(
                &mut hud_img.as_mut(),
                cx + bar_gap - bar_w / 2,
                cy - bar_h / 2,
                cx + bar_gap + bar_w / 2,
                cy + bar_h / 2,
                bar_w / 2,
                white,
            );
        }

        self.hud_commands = hud_img.commands;
    }

    #[allow(clippy::too_many_arguments)]
    fn rebuild_image(
        &mut self,
        view_size: size,
        scroll_y: i32,
        status: &str,
        prompt: &str,
        has_key: bool,
        prompt_focused: bool,
        ime_height_px: i32,
    ) {
        let font = text::default_font();
        let base_pixel_height = (view_size.y / 56).clamp(24, 56) as f32;
        let target_pixel_height = (base_pixel_height * self.font_scale)
            .round()
            .clamp(18.0, 128.0) as u32;
        let scale = Ratio {
            num: target_pixel_height,
            div: font[0].units_per_em() as u32,
        };
        let line_height_px = scale
            .iceil(font[0].height() as i32)
            .max(target_pixel_height as i32 + 4);
        self.line_height_px = line_height_px;

        let handle_w = (view_size.x / 40).clamp(44, 72) as i32;
        self.handle_width = handle_w;
        let top_inset = (view_size.y as i32 / 18).clamp(96, 192);
        let bottom_inset = (view_size.y as i32 / 10).clamp(112, 180);
        let expanded_prompt = prompt_focused && has_key;
        let text_left = if expanded_prompt { 28 } else { handle_w + 28 };
        let approx_char_w = (target_pixel_height as i32 * 3) / 5;
        let cap_center_fix = scale.iceil(font[0].ascender() as i32) / 2;

        let mut img = OverlaySurface::new(view_size);
        if self.opaque_backdrop {
            fill_rect(
                &mut img,
                0,
                0,
                view_size.x as i32,
                view_size.y as i32,
                rgba8 {
                    r: 22,
                    g: 27,
                    b: 34,
                    a: 255,
                },
            );
        }

        let expanded_content_top = top_inset;
        let mut code_view_top: i32 = 0;
        self.status_rect = [0, 0, 0, 0];
        self.selected_error_popup_rect = [0, 0, 0, 0];
        self.model_name_rect = [0, 0, 0, 0];
        self.trash_rect = [0, 0, 0, 0];
        if expanded_prompt {
            // Full-screen clean dark backdrop replacing the code panel, handle tab, and "+" button.
            // The 3D viewer remains slightly visible underneath.
            fill_rect(
                &mut img.as_mut(),
                0,
                0,
                view_size.x as i32,
                view_size.y as i32,
                rgba8 {
                    r: 10,
                    g: 14,
                    b: 20,
                    a: 215,
                },
            );
            let bar_h = (target_pixel_height as i32 * 2 + 24).clamp(76, 108);
            let button_y0 = top_inset;
            let button_y1 = button_y0 + bar_h;
            let right_edge = view_size.x as i32 - 28;
            let mx1 = right_edge;
            let mx0 = mx1 - bar_h;
            let cx1 = mx0 - 16;
            let cx0 = cx1 - bar_h;
            self.camera_rect = [cx0, button_y0, cx1, button_y1];
            self.mic_rect = [mx0, button_y0, mx1, button_y1];

            // Camera and mic buttons sit cleanly at the top-right.
            draw_camera_button(&mut img.as_mut(), cx0, button_y0, cx1, button_y1, bar_h);
            draw_mic_button(
                &mut img.as_mut(),
                mx0,
                button_y0,
                mx1,
                button_y1,
                bar_h,
                self.speech_available,
            );

            // Optional status label / icon button on the top-left beside the buttons.
            if !status.is_empty() {
                let status_h = (target_pixel_height as i32 * 2).clamp(48, 72);
                let sy0 = button_y0 + (bar_h - status_h) / 2;
                let sy1 = sy0 + status_h;
                let max_sx1 = cx0 - 16;
                self.status_rect = draw_status_pill(
                    &mut img.as_mut(),
                    view_size,
                    scale,
                    line_height_px,
                    text_left,
                    sy0,
                    sy1,
                    max_sx1,
                    approx_char_w,
                    status,
                );
            }

            // Full-screen borderless prompt text flowing directly below the top buttons down to the keyboard.
            let keyboard_offset = if ime_height_px > 0 {
                ime_height_px + 20
            } else {
                (view_size.y as i32 * 45) / 100
            };
            let py0 = button_y1 + 28;
            let py1 = (view_size.y as i32 - keyboard_offset).max(py0 + bar_h);
            let px0 = 28;
            let px1 = view_size.x as i32 - 28;
            self.prompt_rect = [px0, py0, px1, py1];

            let display_text = format!("{prompt}|");
            let max_chars = ((px1 - px0) / approx_char_w.max(1)).max(12) as usize;
            let wrapped = wrap_text_lines(&display_text, max_chars);
            let max_lines = ((py1 - py0) / line_height_px.max(1)).max(1) as usize;
            let start = wrapped.len().saturating_sub(max_lines);
            let visible = wrapped[start..].join("\n");
            img.commands.push(OverlayCommand::Text(QueuedText {
                text: visible,
                style: Vec::new(),
                color: text::default_color(),
                scale,
                offset_px: [px0 as f32, py0 as f32],
                clip_rect: [px0 as f32, py0 as f32, px1 as f32, py1 as f32],
            }));

            self.cached_size = view_size;
            self.cached_scroll_y = scroll_y;
            self.cached_status = status.to_string();
            self.cached_prompt = prompt.to_string();
            self.cached_has_key = has_key;
            self.cached_prompt_focused = prompt_focused;
            self.cached_ime_height_px = ime_height_px;
            self.panel_commands = img.commands;
            return;
        } else {
            // Translucent dark slate code panel starting immediately right of the handle edge.
            fill_rect(
                &mut img.as_mut(),
                handle_w,
                0,
                view_size.x as i32,
                view_size.y as i32,
                rgba8 {
                    r: 22,
                    g: 27,
                    b: 34,
                    a: if self.opaque_backdrop { 255 } else { 215 },
                },
            );

            // High-visibility left-edge swipe handle tab attached to the panel.
            let tab_h = (view_size.y as i32 / 4).clamp(200, 420);
            let tab_y0 = (view_size.y as i32 - tab_h) / 2;
            let tab_y1 = tab_y0 + tab_h;
            let tab_radius = (handle_w / 2).max(12);
            fill_rounded_rect(
                &mut img.as_mut(),
                0,
                tab_y0,
                handle_w + tab_radius,
                tab_y1,
                tab_radius,
                rgba8 {
                    r: 42,
                    g: 58,
                    b: 82,
                    a: 245,
                },
            );
            let bar_w = (handle_w / 5).max(8);
            let bar_x0 = (handle_w - bar_w) / 2;
            let bar_pad = tab_h / 5;
            fill_rounded_rect(
                &mut img.as_mut(),
                bar_x0,
                tab_y0 + bar_pad,
                bar_x0 + bar_w,
                tab_y1 - bar_pad,
                bar_w / 2,
                rgba8 {
                    r: 148,
                    g: 196,
                    b: 255,
                    a: 255,
                },
            );

            // Render model thumbnail grid (sized to fit all items without scrolling),
            // replay log viewer, or syntax-highlighted code.
            if self.model_picker_open {
                fill_rect(
                    &mut img.as_mut(),
                    self.handle_width,
                    0,
                    view_size.x as i32,
                    view_size.y as i32,
                    rgba8 {
                        r: 14,
                        g: 18,
                        b: 26,
                        a: 248,
                    },
                );
                let button_row_h = (view_size.x.min(view_size.y) as i32 / 10).clamp(112, 160);
                let gx0 = text_left;
                let gx1 = (view_size.x as i32 - 32).max(gx0 + 1);
                let gy0 = top_inset + button_row_h + 24;
                let gy1 = (view_size.y as i32 - 48).max(gy0 + 1);
                let count = self.model_items.len().max(1);
                let (cols, rows) = compute_grid_layout(count, gx1 - gx0, gy1 - gy0);
                self.model_grid_rect = [gx0, gy0, gx1, gy1];
                self.model_grid_cols = cols;
                self.model_grid_rows = rows;

                // Show a compact thumbnail loading progress bar along the top of the grid.
                let total_models = self
                    .model_items
                    .iter()
                    .filter(|item| item.as_str() != NEW_MODEL_ITEM)
                    .count();
                if total_models > 0 {
                    let done_models = self
                        .model_items
                        .iter()
                        .filter(|item| {
                            item.as_str() != NEW_MODEL_ITEM
                                && (self.model_thumbnails.contains_key(*item)
                                    || self.failed_thumbnails.contains(*item))
                        })
                        .count();
                    if done_models < total_models {
                        let bar_h = 10;
                        let bar_y0 = (gy0 - 16).max(top_inset + button_row_h + 4);
                        let bar_y1 = bar_y0 + bar_h;
                        let bar_w = (gx1 - gx0).max(1);
                        let fraction = (done_models as f32 / total_models as f32).clamp(0.03, 1.0);
                        let fill_w = ((bar_w as f32 * fraction).round() as i32).clamp(bar_h, bar_w);
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            gx0,
                            bar_y0,
                            gx1,
                            bar_y1,
                            bar_h / 2,
                            rgba8 {
                                r: 42,
                                g: 54,
                                b: 74,
                                a: 220,
                            },
                        );
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            gx0,
                            bar_y0,
                            gx0 + fill_w,
                            bar_y1,
                            bar_h / 2,
                            rgba8 {
                                r: 92,
                                g: 175,
                                b: 255,
                                a: 255,
                            },
                        );
                    }
                }

                let cell_w = (gx1 - gx0) as f32 / cols as f32;
                let cell_h = (gy1 - gy0) as f32 / rows as f32;
                let gap = (cell_w.min(cell_h) * 0.08).clamp(4.0, 14.0) as i32;

                for (index, item) in self.model_items.iter().enumerate() {
                    let col = (index % cols) as i32;
                    let row = (index / cols) as i32;
                    let cx0 = gx0 + (col as f32 * cell_w).round() as i32 + gap / 2;
                    let cy0 = gy0 + (row as f32 * cell_h).round() as i32 + gap / 2;
                    let cx1 = gx0 + ((col + 1) as f32 * cell_w).round() as i32 - gap / 2;
                    let cy1 = gy0 + ((row + 1) as f32 * cell_h).round() as i32 - gap / 2;
                    if cx1 <= cx0 || cy1 <= cy0 {
                        continue;
                    }
                    let corner = ((cx1 - cx0).min(cy1 - cy0) / 8).clamp(6, 20);
                    if item == NEW_MODEL_ITEM {
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            cx0,
                            cy0,
                            cx1,
                            cy1,
                            corner,
                            rgba8 {
                                r: 46,
                                g: 76,
                                b: 118,
                                a: 245,
                            },
                        );
                        let plus_cx = (cx0 + cx1) / 2;
                        let plus_cy = (cy0 + cy1) / 2;
                        let plus_half_len = ((cx1 - cx0).min(cy1 - cy0) / 4).max(12);
                        let plus_half_thick = (plus_half_len / 5).max(4);
                        let plus_color = rgba8 {
                            r: 235,
                            g: 242,
                            b: 250,
                            a: 255,
                        };
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            plus_cx - plus_half_len,
                            plus_cy - plus_half_thick,
                            plus_cx + plus_half_len,
                            plus_cy + plus_half_thick,
                            plus_half_thick,
                            plus_color,
                        );
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            plus_cx - plus_half_thick,
                            plus_cy - plus_half_len,
                            plus_cx + plus_half_thick,
                            plus_cy + plus_half_len,
                            plus_half_thick,
                            plus_color,
                        );
                        continue;
                    }
                    let is_active = *item == self.active_model_name;
                    let is_compiling = self.compiling_thumbnails.contains(item);
                    let is_busy_prompt = self.busy_model_name.as_deref() == Some(item.as_str());
                    let is_failed = self.failed_thumbnails.contains(item);
                    if is_busy_prompt {
                        // Draw the glowing orange waiting ring even when this model is also active
                        // so leaving to the grid clearly shows generation is still in progress.
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            cx0 - 6,
                            cy0 - 6,
                            cx1 + 6,
                            cy1 + 6,
                            corner + 4,
                            rgba8 {
                                r: 255,
                                g: 145,
                                b: 64,
                                a: 255,
                            },
                        );
                        if is_active {
                            fill_rounded_rect(
                                &mut img.as_mut(),
                                cx0 - 2,
                                cy0 - 2,
                                cx1 + 2,
                                cy1 + 2,
                                corner + 1,
                                rgba8 {
                                    r: 92,
                                    g: 175,
                                    b: 255,
                                    a: 255,
                                },
                            );
                        }
                    } else if is_active {
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            cx0 - 3,
                            cy0 - 3,
                            cx1 + 3,
                            cy1 + 3,
                            corner + 2,
                            rgba8 {
                                r: 92,
                                g: 175,
                                b: 255,
                                a: 255,
                            },
                        );
                    } else if is_compiling {
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            cx0 - 3,
                            cy0 - 3,
                            cx1 + 3,
                            cy1 + 3,
                            corner + 2,
                            rgba8 {
                                r: 245,
                                g: 190,
                                b: 72,
                                a: 255,
                            },
                        );
                    }
                    let placeholder_bg = if is_failed {
                        rgba8 {
                            r: 86,
                            g: 30,
                            b: 34,
                            a: 245,
                        }
                    } else {
                        placeholder_color_for_name(item)
                    };
                    fill_rounded_rect(&mut img.as_mut(), cx0, cy0, cx1, cy1, corner, placeholder_bg);
                    // Draw assembly/part badge FIRST so the rendered thumbnail sits over it
                    // if they overlap, and keep badge compact.
                    let badge_r = ((cx1 - cx0).min(cy1 - cy0) / 10).clamp(8, 16);
                    let badge_cx = cx1 - badge_r - 6;
                    let badge_cy = cy0 + badge_r + 6;
                    if let Some(assembly_name) = self.part_assemblies.get(item) {
                        let color = self
                            .assembly_colors
                            .get(assembly_name)
                            .copied()
                            .unwrap_or_else(|| rgba8 {
                                r: 245,
                                g: 190,
                                b: 72,
                                a: 255,
                            });
                        draw_cog_icon(&mut img.as_mut(), badge_cx, badge_cy, badge_r as f32, color);
                    } else if self.assembly_roots.contains(item) {
                        let color = self
                            .assembly_colors
                            .get(item)
                            .copied()
                            .unwrap_or_else(|| rgba8 {
                                r: 96,
                                g: 224,
                                b: 182,
                                a: 255,
                            });
                        draw_assembly_icon(
                            &mut img.as_mut(),
                            badge_cx,
                            badge_cy,
                            badge_r,
                            color,
                        );
                    }
                    if self.model_thumbnails.contains_key(item) {
                        img.commands.push(OverlayCommand::Thumbnail { name: item.clone(), rect: [(cx0 + 2) as f32, (cy0 + 2) as f32, ((cx1 - 2) - (cx0 + 2)) as f32, ((cy1 - 2) - (cy0 + 2)) as f32], clip: img.full_clip() });
                        if is_busy_prompt {
                            let badge_r = ((cx1 - cx0).min(cy1 - cy0) / 8).clamp(10, 22);
                            let bx = cx0 + badge_r + 8;
                            let by = cy0 + badge_r + 8;
                            fill_rounded_rect(
                                &mut img.as_mut(),
                                bx - badge_r,
                                by - badge_r,
                                bx + badge_r,
                                by + badge_r,
                                badge_r,
                                rgba8 {
                                    r: 255,
                                    g: 145,
                                    b: 64,
                                    a: 245,
                                },
                            );
                            let dot_r = (badge_r / 4).max(2);
                            fill_rounded_rect(
                                &mut img.as_mut(),
                                bx - dot_r,
                                by - dot_r,
                                bx + dot_r,
                                by + dot_r,
                                dot_r,
                                rgba8 {
                                    r: 255,
                                    g: 255,
                                    b: 255,
                                    a: 255,
                                },
                            );
                        }
                    } else if is_failed {
                        let cell_w = cx1 - cx0;
                        let cell_h = cy1 - cy0;
                        let cross_r = (cell_w.min(cell_h) / 5).max(8);
                        draw_cross_icon(
                            &mut img.as_mut(),
                            (cx0 + cx1) / 2,
                            cy0 + (cell_h * 38) / 100,
                            cross_r,
                        );
                        draw_cell_stem_label(
                            &mut img.as_mut(),
                                    view_size,
                            font[0].units_per_em() as u32,
                            item,
                            cx0,
                            cx1,
                            cy1,
                        );
                    } else if is_compiling {
                        let cell_w = cx1 - cx0;
                        let cell_h = cy1 - cy0;
                        let mid_x = (cx0 + cx1) / 2;
                        let mid_y = cy0 + (cell_h * 40) / 100;
                        let dot_radius = (cell_w.min(cell_h) / 14).max(4);
                        let dot_step = dot_radius * 3;
                        let dot_color = rgba8 {
                            r: 250,
                            g: 210,
                            b: 105,
                            a: 255,
                        };
                        for offset in [-dot_step, 0, dot_step] {
                            fill_rounded_rect(
                                &mut img.as_mut(),
                                mid_x + offset - dot_radius,
                                mid_y - dot_radius,
                                mid_x + offset + dot_radius,
                                mid_y + dot_radius,
                                dot_radius,
                                dot_color,
                            );
                        }
                        draw_cell_stem_label(
                            &mut img.as_mut(),
                                    view_size,
                            font[0].units_per_em() as u32,
                            item,
                            cx0,
                            cx1,
                            cy1,
                        );
                    } else {
                        // Pending / uncached thumbnail: still show the model name.
                        draw_cell_stem_label(
                            &mut img.as_mut(),
                                    view_size,
                            font[0].units_per_em() as u32,
                            item,
                            cx0,
                            cx1,
                            cy1,
                        );
                    }
                }
            } else if self.log_viewer_open {
                fill_rect(
                    &mut img.as_mut(),
                    self.handle_width,
                    0,
                    view_size.x as i32,
                    view_size.y as i32,
                    rgba8 {
                        r: 14,
                        g: 18,
                        b: 26,
                        a: 245,
                    },
                );
                let button_size = (view_size.x.min(view_size.y) as i32 / 10).clamp(112, 160);
                let selector_y0 = top_inset + button_size + 12;
                let selector_h = (line_height_px + 20).clamp(48, 84);
                let selector_y1 = selector_y0 + selector_h;
                let selector_label = if self.builtin_docs_open { "Built-in signatures".to_string() } else { format!("Model: {}", self.log_model_label) };
                let selector_w = if self.builtin_docs_open {
                    240
                } else {
                    ((selector_label.chars().count() as i32 * approx_char_w) + 44).clamp(
                        180,
                        (view_size.x as i32 - text_left - 24 - selector_h - 16).max(180),
                    )
                };
                let selector_x0 = text_left;
                let selector_x1 = selector_x0 + selector_w;
                let detail_x1 = view_size.x as i32 - 24;
                let detail_x0 = (detail_x1 - selector_h - 16).max(selector_x1 + 12);
                let steps_label = format!("↻{}", self.log_max_steps);
                let steps_w = ((steps_label.chars().count() as i32 * approx_char_w) + 32)
                    .clamp(selector_h + 12, selector_h * 2);
                let steps_x1 = detail_x0 - 10;
                let steps_x0 = (steps_x1 - steps_w).max(selector_x1 + 8);
                self.log_steps_rect = if self.builtin_docs_open { [0, 0, 0, 0] } else { [steps_x0, selector_y0, steps_x1, selector_y1] };
                self.log_detail_rect = if self.builtin_docs_open { [0, 0, 0, 0] } else { [detail_x0, selector_y0, detail_x1, selector_y1] };
                let log_top = selector_y1 + 16;
                self.log_model_rect = if self.builtin_docs_open { [0, 0, 0, 0] } else { [selector_x0, selector_y0, selector_x1, selector_y1] };

                // Builtin signatures use the code viewer's glyph-width wrapper so
                // punctuation-heavy declarations wrap to the actual font metrics.
                let avail_w = (view_size.x as i32 - text_left - 24).max(120);
                let max_chars = (avail_w / approx_char_w.max(1)).clamp(20, 200) as usize;
                let wrap_key = if self.builtin_docs_open {
                    (avail_w as usize).wrapping_mul(256).wrapping_add(scale.num as usize)
                } else {
                    max_chars
                };
                if self.log_wrapped_max_chars != wrap_key {
                    if self.builtin_docs_open {
                        let scale_f = scale.num as f32 / scale.div.max(1) as f32;
                        let face = &font[0];
                        let (wrapped, styles, line_count, _) = wrap_source_with_styles_px(
                            &self.log_text,
                            &self.builtin_raw_styles,
                            &[],
                            |ch| {
                                face.glyph_index(ch)
                                    .and_then(|gid| face.glyph_hor_advance(gid))
                                    .map(|advance| advance as f32 * scale_f)
                                    .unwrap_or(approx_char_w as f32)
                            },
                            avail_w as f32,
                        );
                        self.log_wrapped_text = wrapped;
                        self.log_style = styles;
                        self.log_line_count = line_count;
                    } else {
                        let wrapped = wrap_text_lines(&self.log_text, max_chars).join("\n");
                        self.log_line_count = wrapped.lines().count() as i32;
                        let wlen = wrapped.len();
                        self.log_style = if wlen > 0 {
                            vec![Attribute {
                                range: 0..wlen,
                                attribute: Style {
                                    color: rgb { r: srgb_to_linear(222), g: srgb_to_linear(230), b: srgb_to_linear(240) },
                                    style: FontStyle::Normal,
                                },
                            }]
                        } else { Vec::new() };
                        self.log_wrapped_text = wrapped;
                    }
                    self.log_wrapped_max_chars = wrap_key;
                }

                img.commands.push(OverlayCommand::Text(QueuedText {
                    text: self.log_wrapped_text.clone(),
                    style: self.log_style.clone(),
                    color: text::default_color(),
                    scale,
                    offset_px: [text_left as f32, (log_top + 8 - self.log_scroll_y) as f32],
                    clip_rect: [
                        handle_w as f32,
                        log_top as f32,
                        view_size.x as f32,
                        view_size.y as f32,
                    ],
                }));

                // Header bar above scrolled log text
                fill_rect(
                    &mut img.as_mut(),
                    handle_w,
                    0,
                    view_size.x as i32,
                    log_top - 4,
                    rgba8 {
                        r: 14,
                        g: 18,
                        b: 26,
                        a: 248,
                    },
                );
                fill_rounded_rect(
                    &mut img.as_mut(),
                    selector_x0,
                    selector_y0,
                    selector_x1,
                    selector_y1,
                    selector_h / 2,
                    rgba8 {
                        r: 44,
                        g: 62,
                        b: 92,
                        a: 245,
                    },
                );
                if self.builtin_docs_open {
                    let search_x0 = selector_x1 + 12;
                    let search_x1 = (view_size.x as i32 - 24).max(search_x0 + 80);
                    self.builtin_search_rect = [search_x0, selector_y0, search_x1, selector_y1];
                    fill_rounded_rect(&mut img.as_mut(), search_x0, selector_y0, search_x1, selector_y1, selector_h / 2,
                        rgba8 { r: 29, g: 36, b: 49, a: 250 });
                    let display = if self.builtin_search_text.is_empty() {
                        "Search builtins…"
                    } else {
                        &self.builtin_search_text
                    };
                    img.commands.push(OverlayCommand::Text(QueuedText {
                        text: display.to_string(), style: Vec::new(), color: rgb {
                            r: srgb_to_linear(if self.builtin_search_text.is_empty() { 145 } else { 235 }),
                            g: srgb_to_linear(if self.builtin_search_text.is_empty() { 157 } else { 242 }),
                            b: srgb_to_linear(if self.builtin_search_text.is_empty() { 174 } else { 255 }),
                        }, scale,
                        offset_px: [(search_x0 + 18) as f32, (selector_y0 + (selector_h - line_height_px).max(0) / 2) as f32],
                        clip_rect: [search_x0 as f32, selector_y0 as f32, search_x1 as f32, selector_y1 as f32],
                    }));
                }

                if !self.builtin_docs_open {
                    // Tool roundtrip count toggle pill (cycles 4/6/8/12).
                    if steps_x1 > steps_x0 + 20 {
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            steps_x0,
                            selector_y0,
                            steps_x1,
                            selector_y1,
                            selector_h / 2,
                            rgba8 {
                                r: 44,
                                g: 62,
                                b: 92,
                                a: 245,
                            },
                        );
                        let steps_len = steps_label.len();
                        img.commands.push(OverlayCommand::Text(QueuedText {
                            text: steps_label,
                            style: vec![Attribute {
                                range: 0..steps_len,
                                attribute: Style {
                                    color: rgb {
                                        r: srgb_to_linear(230),
                                        g: srgb_to_linear(242),
                                        b: srgb_to_linear(255),
                                    },
                                    style: FontStyle::Normal,
                                },
                            }],
                            color: text::default_color(),
                            scale,
                            offset_px: [
                                (steps_x0 + 16) as f32,
                                (selector_y0 + (selector_h - line_height_px).max(0) / 2) as f32,
                            ],
                            clip_rect: [
                                steps_x0 as f32,
                                selector_y0 as f32,
                                steps_x1 as f32,
                                selector_y1 as f32,
                            ],
                        }));
                    }
                    // Icon-only detail-level toggle pill (1/2/3 horizontal bars for Errors/Summary/Full).
                    fill_rounded_rect(
                        &mut img.as_mut(),
                        detail_x0,
                        selector_y0,
                        detail_x1,
                        selector_y1,
                        selector_h / 2,
                        rgba8 {
                            r: 44,
                            g: 62,
                            b: 92,
                            a: 245,
                        },
                    );
                    let d_cx = (detail_x0 + detail_x1) / 2;
                    let d_cy = (selector_y0 + selector_y1) / 2;
                    let bar_w_full = (selector_h / 2).max(20);
                    let bar_thick = (selector_h / 11).max(4);
                    let bar_step = (bar_thick + 5).max(8);
                    let bar_col_on = rgba8 {
                        r: 230,
                        g: 242,
                        b: 255,
                        a: 255,
                    };
                    let bar_col_off = rgba8 {
                        r: 110,
                        g: 128,
                        b: 154,
                        a: 120,
                    };
                    for idx in 0..3i32 {
                        let y = d_cy + (idx - 1) * bar_step;
                        let half = bar_w_full / 2 - idx * 3;
                        let col = if (idx as u8) < self.log_detail_bars {
                            bar_col_on
                        } else {
                            bar_col_off
                        };
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            d_cx - half,
                            y - bar_thick / 2,
                            d_cx + half,
                            y + bar_thick / 2,
                            bar_thick / 2,
                            col,
                        );
                    }
                }
                img.commands.push(OverlayCommand::Text(QueuedText {
                    text: selector_label,
                    style: Vec::new(),
                    color: rgb {
                        r: srgb_to_linear(220),
                        g: srgb_to_linear(236),
                        b: srgb_to_linear(255),
                    },
                    scale,
                    offset_px: [
                        (selector_x0 + 22) as f32,
                        (selector_y0 + (selector_h - line_height_px) / 2) as f32,
                    ],
                    clip_rect: [
                        selector_x0 as f32,
                        selector_y0 as f32,
                        selector_x1 as f32,
                        selector_y1 as f32,
                    ],
                }));

                if self.log_has_error {
                    let btn_h = (view_size.x.min(view_size.y) as i32 / 10).clamp(112, 160);
                    let btn_w = (btn_h * 3) / 2 + 24;
                    let gap = 24i32;
                    let total_w = btn_w * 2 + gap;
                    let bx0 = (view_size.x as i32 - total_w) / 2;
                    let bx1 = bx0 + btn_w;
                    let hx0 = bx1 + gap;
                    let hx1 = hx0 + btn_w;
                    let by1 = view_size.y as i32 - bottom_inset;
                    let by0 = (by1 - btn_h).max(0);
                    self.log_retry_rect = [bx0, by0, bx1, by1];
                    self.log_high_retry_rect = [hx0, by0, hx1, by1];
                    fill_rounded_rect(
                        &mut img.as_mut(),
                        bx0,
                        by0,
                        bx1,
                        by1,
                        btn_h / 2,
                        rgba8 {
                            r: 220,
                            g: 78,
                            b: 64,
                            a: 245,
                        },
                    );
                    let cx = (bx0 + bx1) / 2;
                    let cy = (by0 + by1) / 2;
                    let icon_r = (btn_h / 4).max(18);
                    let icon_white = rgba8 {
                        r: 255,
                        g: 255,
                        b: 255,
                        a: 255,
                    };
                    // Cached sprite retry arrow with tangent arrowhead.
                    draw_retry_icon(&mut img.as_mut(), cx, cy, icon_r, icon_white);

                    // Higher-reasoning retry pill (purple): retry + lightning + sparkle icon sequence.
                    fill_rounded_rect(
                        &mut img.as_mut(),
                        hx0,
                        by0,
                        hx1,
                        by1,
                        btn_h / 2,
                        rgba8 {
                            r: 126,
                            g: 87,
                            b: 194,
                            a: 248,
                        },
                    );
                    let hcx = (hx0 + hx1) / 2;
                    let hcy = (by0 + by1) / 2;
                    let seq_r = (btn_h / 5).max(14);
                    let seq_step = (seq_r * 2 + 8).max(32);
                    draw_retry_icon(&mut img.as_mut(), hcx - seq_step, hcy, seq_r, icon_white);
                    draw_lightning_icon(
                        &mut img.as_mut(),
                        hcx,
                        hcy,
                        seq_r,
                        rgba8 {
                            r: 255,
                            g: 224,
                            b: 96,
                            a: 255,
                        },
                    );
                    draw_sparkles_icon(&mut img.as_mut(), hcx + seq_step, hcy, seq_r);
                } else {
                    self.log_retry_rect = [0, 0, 0, 0];
                    self.log_high_retry_rect = [0, 0, 0, 0];
                }
            } else if self.loading_model_name.is_some() && !self.loading_failed {
                // App contract: never show a mismatched previous 3D model behind new code.
                // Paint an opaque dark backdrop with the incoming model's thumbnail centered.
                fill_rect(
                    &mut img.as_mut(),
                    0,
                    0,
                    view_size.x as i32,
                    view_size.y as i32,
                    rgba8 {
                        r: 18,
                        g: 22,
                        b: 30,
                        a: 255,
                    },
                );
                let thumb_size = (view_size.x.min(view_size.y) as i32 / 3).clamp(240, 520);
                let tx0 = (view_size.x as i32 - thumb_size) / 2;
                let ty0 = (view_size.y as i32 - thumb_size) / 2;
                let tx1 = tx0 + thumb_size;
                let ty1 = ty0 + thumb_size;
                let corner = (thumb_size / 10).clamp(16, 40);
                if let Some(ref loading_name) = self.loading_model_name {
                    if self.loading_failed {
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            tx0 - 4,
                            ty0 - 4,
                            tx1 + 4,
                            ty1 + 4,
                            corner + 4,
                            rgba8 {
                                r: 214,
                                g: 76,
                                b: 68,
                                a: 235,
                            },
                        );
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            tx0,
                            ty0,
                            tx1,
                            ty1,
                            corner,
                            rgba8 {
                                r: 86,
                                g: 30,
                                b: 34,
                                a: 245,
                            },
                        );
                        draw_cross_icon(
                            &mut img.as_mut(),
                            (tx0 + tx1) / 2,
                            ty0 + (thumb_size * 40) / 100,
                            (thumb_size / 5).max(20),
                        );
                        let stem = loading_name
                            .strip_suffix(".ulam")
                            .unwrap_or(loading_name.as_str());
                        let label_px = ((thumb_size / 11).clamp(20, 32)) as u32;
                        let label_scale = Ratio {
                            num: label_px,
                            div: font[0].units_per_em() as u32,
                        };
                        let label_w = stem.chars().count() as i32 * (label_px as i32 * 3 / 5);
                        let label_x = ((tx0 + tx1 - label_w) / 2).max(tx0 + 12);
                        let label_y = ty1 - label_px as i32 - 24;
                        img.commands.push(OverlayCommand::Text(QueuedText {
                            text: stem.to_string(),
                            style: Vec::new(),
                            color: text::default_color(),
                            scale: label_scale,
                            offset_px: [label_x as f32, label_y as f32],
                            clip_rect: [tx0 as f32, ty0 as f32, tx1 as f32, ty1 as f32],
                        }));

                        // AI retry pill integrated right below the failed preview tile.
                        let pill_h = (thumb_size / 4).clamp(76, 108);
                        let pill_w = (thumb_size).max(pill_h * 3);
                        let px0 = (view_size.x as i32 - pill_w) / 2;
                        let px1 = px0 + pill_w;
                        let py0 = ty1 + 40;
                        let py1 = py0 + pill_h;
                        let cy = (py0 + py1) / 2;
                        let icon_r = (pill_h as f32 * 0.32) as i32;
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            px0,
                            py0 + 6,
                            px1,
                            py1 + 6,
                            pill_h / 2,
                            rgba8 {
                                r: 0,
                                g: 0,
                                b: 0,
                                a: 95,
                            },
                        );
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            px0,
                            py0,
                            px1,
                            py1,
                            pill_h / 2,
                            rgba8 {
                                r: 214,
                                g: 76,
                                b: 68,
                                a: 245,
                            },
                        );
                        let white = rgba8 {
                            r: 255,
                            g: 255,
                            b: 255,
                            a: 255,
                        };
                        draw_warning_icon(&mut img.as_mut(), px0 + pill_w / 4, cy, icon_r, white);
                        draw_arrow_right_icon(
                            &mut img.as_mut(),
                            px0 + pill_w / 2,
                            cy,
                            (icon_r * 4) / 5,
                            white,
                        );
                        draw_sparkles_icon(
                            &mut img.as_mut(),
                            px0 + (pill_w * 3) / 4,
                            cy,
                            (icon_r * 4) / 5,
                        );
                        self.status_rect = [px0, py0, px1, py1];
                    } else {
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            tx0 - 4,
                            ty0 - 4,
                            tx1 + 4,
                            ty1 + 4,
                            corner + 4,
                            rgba8 {
                                r: 92,
                                g: 175,
                                b: 255,
                                a: 220,
                            },
                        );
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            tx0,
                            ty0,
                            tx1,
                            ty1,
                            corner,
                            placeholder_color_for_name(loading_name),
                        );
                        if self.model_thumbnails.contains_key(loading_name) {
                            img.commands.push(OverlayCommand::Thumbnail { name: loading_name.to_string(), rect: [(tx0 + 8) as f32, (ty0 + 8) as f32, ((tx1 - 8) - (tx0 + 8)) as f32, ((ty1 - 8) - (ty0 + 8)) as f32], clip: img.full_clip() });
                        } else {
                            let mid_x = (tx0 + tx1) / 2;
                            let mid_y = (ty0 + ty1) / 2;
                            let dot_radius = (thumb_size / 18).max(8);
                            let dot_step = dot_radius * 3;
                            let dot_color = rgba8 {
                                r: 250,
                                g: 210,
                                b: 105,
                                a: 255,
                            };
                            for offset in [-dot_step, 0, dot_step] {
                                fill_rounded_rect(
                                    &mut img.as_mut(),
                                    mid_x + offset - dot_radius,
                                    mid_y - dot_radius,
                                    mid_x + offset + dot_radius,
                                    mid_y + dot_radius,
                                    dot_radius,
                                    dot_color,
                                );
                            }
                        }

                        // Child-friendly zero-text visual compilation progress bar + 4 stage icons.
                        let bar_w = thumb_size;
                        let bar_h = (thumb_size / 26).clamp(14, 24);
                        let bar_x0 = tx0;
                        let bar_y0 = ty1 + 36;
                        let bar_x1 = bar_x0 + bar_w;
                        let bar_y1 = bar_y0 + bar_h;
                        let bar_r = bar_h / 2;
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            bar_x0,
                            bar_y0,
                            bar_x1,
                            bar_y1,
                            bar_r,
                            rgba8 {
                                r: 36,
                                g: 46,
                                b: 62,
                                a: 240,
                            },
                        );
                        let fill_w = ((bar_w as f32 * self.loading_progress.clamp(0.08, 1.0))
                            .round() as i32)
                            .clamp(bar_h, bar_w);
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            bar_x0,
                            bar_y0,
                            bar_x0 + fill_w,
                            bar_y1,
                            bar_r,
                            rgba8 {
                                r: 92,
                                g: 175,
                                b: 255,
                                a: 255,
                            },
                        );

                        // 4 stage icons below progress bar: modules -> parse -> eval -> mesh/GLB
                        let stage_thresholds = [0.15f32, 0.32, 0.50, 0.88];
                        let stage_y = bar_y1 + 52;
                        let stage_r = (thumb_size / 14).clamp(18, 28);
                        let active_fg = rgba8 {
                            r: 92,
                            g: 196,
                            b: 255,
                            a: 255,
                        };
                        let dim_fg = rgba8 {
                            r: 72,
                            g: 86,
                            b: 108,
                            a: 220,
                        };
                        for (stage_index, threshold) in stage_thresholds.iter().enumerate() {
                            let sx = bar_x0
                                + ((bar_w as f32 * (stage_index as f32 + 0.5)) / 4.0) as i32;
                            let color = if self.loading_progress >= *threshold {
                                active_fg
                            } else {
                                dim_fg
                            };
                            match stage_index {
                                0 => {
                                    let half = (stage_r * 3) / 4;
                                    draw_line(&mut img.as_mut(), sx - half, stage_y - half / 2, sx + half, stage_y - half / 2, 2.5, color);
                                    draw_line(&mut img.as_mut(), sx - half, stage_y, sx + half, stage_y, 2.5, color);
                                    draw_line(&mut img.as_mut(), sx - half, stage_y + half / 2, sx + half, stage_y + half / 2, 2.5, color);
                                }
                                1 => {
                                    let half = (stage_r * 3) / 4;
                                    draw_line(&mut img.as_mut(), sx - half / 3, stage_y - half / 2, sx - half, stage_y, 2.5, color);
                                    draw_line(&mut img.as_mut(), sx - half, stage_y, sx - half / 3, stage_y + half / 2, 2.5, color);
                                    draw_line(&mut img.as_mut(), sx + half / 3, stage_y - half / 2, sx + half, stage_y, 2.5, color);
                                    draw_line(&mut img.as_mut(), sx + half, stage_y, sx + half / 3, stage_y + half / 2, 2.5, color);
                                }
                                2 => {
                                    draw_cog_icon(&mut img.as_mut(), sx, stage_y, stage_r as f32 * 0.9, color);
                                }
                                _ => {
                                    draw_assembly_icon(&mut img.as_mut(), sx, stage_y, (stage_r * 9) / 10, color);
                                }
                            }
                        }
                    }
                }
            } else {
                let button_size = (view_size.x.min(view_size.y) as i32 / 10).clamp(112, 160);
                let header_y0 = top_inset + button_size + 12;
                let header_h = (line_height_px + 20).clamp(48, 84);
                let code_top = header_y0 + header_h + 12;
                code_view_top = code_top;

                let available_width = (view_size.x as i32 - text_left - 24).max(160);
                if self.cached_wrap_width_px != available_width
                    || self.cached_wrap_scale_num != scale.num
                {
                    let scale_f = scale.num as f32 / scale.div.max(1) as f32;
                    let face = &font[0];
                    let fallback = approx_char_w as f32;
                    let (wrapped_text, wrapped_style, wrapped_lines, squiggles) =
                        wrap_source_with_styles_px(
                            &self.source,
                            &self.style,
                            &self.code_errors,
                            |ch| {
                                face.glyph_index(ch)
                                    .and_then(|gid| face.glyph_hor_advance(gid))
                                    .map(|adv| adv as f32 * scale_f)
                                    .unwrap_or(fallback)
                            },
                            available_width as f32,
                        );
                    self.wrapped_source = wrapped_text;
                    self.wrapped_style = wrapped_style;
                    self.wrapped_line_count = wrapped_lines;
                    self.cached_squiggles = squiggles;
                    self.cached_wrap_width_px = available_width;
                    self.cached_wrap_scale_num = scale.num;
                }

                // Highlight the currently selected error line softly behind the code text.
                if let Some(selected_idx) = self.selected_error_index {
                    let highlight_color = rgba8 {
                        r: 255,
                        g: 82,
                        b: 82,
                        a: 48,
                    };
                    for &(line_idx, _sx0, _sx1, err_idx) in &self.cached_squiggles {
                        if err_idx != selected_idx {
                            continue;
                        }
                        let ly0 = code_top - scroll_y + line_idx * line_height_px;
                        let ly1 = ly0 + line_height_px;
                        if ly1 < code_top - 4 || ly0 > view_size.y as i32 + 4 {
                            continue;
                        }
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            (text_left - 6).max(handle_w + 2),
                            ly0.max(code_top - 4),
                            view_size.x as i32 - 16,
                            ly1,
                            6,
                            highlight_color,
                        );
                    }
                }

                img.commands.push(OverlayCommand::Text(QueuedText {
                    text: self.wrapped_source.clone(),
                    style: self.wrapped_style.clone(),
                    color: text::default_color(),
                    scale,
                    offset_px: [text_left as f32, (code_top - scroll_y) as f32],
                    clip_rect: [
                        handle_w as f32,
                        (code_top - 4) as f32,
                        view_size.x as f32,
                        view_size.y as f32,
                    ],
                }));

                // Draw red wavy squiggles under error spans in visible lines.
                let squiggle_color = rgba8 {
                    r: 255,
                    g: 82,
                    b: 82,
                    a: 255,
                };
                for &(line_idx, sx0, sx1, _err_idx) in &self.cached_squiggles {
                    let y_base = code_top - scroll_y + (line_idx + 1) * line_height_px - 3;
                    if y_base < code_top - 8 || y_base > view_size.y as i32 + 8 {
                        continue;
                    }
                    let x0 = text_left + sx0;
                    let x1 = (text_left + sx1).max(x0 + 24).min(view_size.x as i32 - 8);
                    draw_squiggle(&mut img.as_mut(), x0, x1, y_base, squiggle_color);
                }

                // Solid slate header backdrop above the code area so scrolled lines tuck underneath.
                fill_rect(
                    &mut img.as_mut(),
                    handle_w,
                    0,
                    view_size.x as i32,
                    code_top - 4,
                    rgba8 {
                        r: 22,
                        g: 27,
                        b: 34,
                        a: 240,
                    },
                );
                if !self.active_model_name.is_empty() || self.rename_text.is_some() {
                    let is_renaming = self.rename_text.is_some();
                    let label = if let Some(editing) = &self.rename_text {
                        format!("{editing}|")
                    } else {
                        self.active_model_name
                            .strip_suffix(".ulam")
                            .unwrap_or(&self.active_model_name)
                            .to_string()
                    };
                    let icon_space = if is_renaming { 0 } else { (header_h * 3) / 5 };
                    let pill_x0 = text_left;
                    // Reserve room for the trash button to the right of the name pill.
                    let trash_space = if is_renaming { 0 } else { header_h + 20 };
                    let pill_w = ((label.chars().count() as i32 * approx_char_w) + 36 + icon_space)
                        .clamp(120, (view_size.x as i32 - text_left - 36 - trash_space).max(120));
                    let pill_x1 = pill_x0 + pill_w;
                    let pill_y0 = header_y0;
                    let pill_y1 = pill_y0 + header_h;
                    let pill_bg = if is_renaming {
                        rgba8 {
                            r: 44,
                            g: 74,
                            b: 112,
                            a: 250,
                        }
                    } else {
                        rgba8 {
                            r: 40,
                            g: 52,
                            b: 70,
                            a: 245,
                        }
                    };
                    if is_renaming {
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            pill_x0 - 3,
                            pill_y0 - 3,
                            pill_x1 + 3,
                            pill_y1 + 3,
                            header_h / 2 + 3,
                            rgba8 {
                                r: 96,
                                g: 168,
                                b: 255,
                                a: 255,
                            },
                        );
                    }
                    fill_rounded_rect(
                        &mut img.as_mut(),
                        pill_x0,
                        pill_y0,
                        pill_x1,
                        pill_y1,
                        header_h / 2,
                        pill_bg,
                    );
                    let text_color = if is_renaming {
                        rgb {
                            r: srgb_to_linear(255),
                            g: srgb_to_linear(255),
                            b: srgb_to_linear(255),
                        }
                    } else {
                        rgb {
                            r: srgb_to_linear(220),
                            g: srgb_to_linear(235),
                            b: srgb_to_linear(255),
                        }
                    };
                    let title_style = vec![Attribute {
                        range: 0..label.len(),
                        attribute: Style {
                            color: text_color,
                            style: FontStyle::Normal,
                        },
                    }];
                    let text_clip_x1 = (pill_x1 - icon_space - 6).max(pill_x0 + 24);
                    img.commands.push(OverlayCommand::Text(QueuedText {
                        text: label,
                        style: title_style,
                        color: text::default_color(),
                        scale,
                        offset_px: [
                            (pill_x0 + 18) as f32,
                            (pill_y0 + (header_h - line_height_px) / 2) as f32,
                        ],
                        clip_rect: [
                            pill_x0 as f32,
                            pill_y0 as f32,
                            text_clip_x1 as f32,
                            pill_y1 as f32,
                        ],
                    }));
                    if !is_renaming {
                        let icon_cx = pill_x1 - (header_h / 2) - 4;
                        let icon_cy = (pill_y0 + pill_y1) / 2;
                        let icon_r = (header_h / 5).max(8);
                        draw_pencil_icon(
                            &mut img.as_mut(),
                            icon_cx,
                            icon_cy,
                            icon_r,
                            rgba8 {
                                r: 165,
                                g: 190,
                                b: 222,
                                a: 235,
                            },
                        );
                    }
                    self.model_name_rect = [pill_x0, pill_y0, pill_x1, pill_y1];
                    if !is_renaming {
                        let trash_x0 = pill_x1 + 20;
                        let trash_x1 = trash_x0 + header_h;
                        fill_rounded_rect(
                            &mut img.as_mut(),
                            trash_x0,
                            pill_y0,
                            trash_x1,
                            pill_y1,
                            header_h / 2,
                            rgba8 {
                                r: 70,
                                g: 40,
                                b: 44,
                                a: 245,
                            },
                        );
                        draw_trash_icon(
                            &mut img.as_mut(),
                            (trash_x0 + trash_x1) / 2,
                            (pill_y0 + pill_y1) / 2,
                            (header_h / 4).max(8),
                            rgba8 {
                                r: 255,
                                g: 170,
                                b: 170,
                                a: 240,
                            },
                        );
                        self.trash_rect = [trash_x0, pill_y0, trash_x1, pill_y1];
                    }
                }
            }
        }

        // Hide bottom prompt bar, mic, camera, and status pill while showing the model grid or logs.
        if self.model_picker_open || self.log_viewer_open {
            self.prompt_rect = [0, 0, 0, 0];
            self.mic_rect = [0, 0, 0, 0];
            self.camera_rect = [0, 0, 0, 0];
            self.status_rect = [0, 0, 0, 0];
            self.cached_size = view_size;
            self.cached_scroll_y = scroll_y;
            self.cached_status = status.to_string();
            self.cached_prompt = prompt.to_string();
            self.cached_has_key = has_key;
            self.cached_prompt_focused = prompt_focused;
            self.cached_ime_height_px = ime_height_px;
            self.panel_commands = img.commands;
            return;
        }

        // Bottom prompt bar / Material 3 pill button comfortably above Android's navigation bar.
        // When the keyboard is open (prompt_focused), expand the prompt box to fill the space
        // above the keyboard with multi-line wrapped text to encourage verbose prompting.
        let bar_h = (target_pixel_height as i32 * 2 + 24).clamp(76, 108);
        let keyboard_offset = if prompt_focused {
            if ime_height_px > 0 {
                ime_height_px + 20
            } else {
                // Fallback before the first WindowInsets callback arrives.
                (view_size.y as i32 * 45) / 100
            }
        } else {
            bottom_inset
        };
        let py1 = (view_size.y as i32 - keyboard_offset).max(expanded_content_top + bar_h + 24);
        let py0 = if expanded_prompt {
            expanded_content_top.min(py1 - bar_h)
        } else {
            (py1 - bar_h).max(top_inset)
        };
        let radius = if expanded_prompt { 32 } else { bar_h / 2 };
        let button_y0 = py1 - bar_h;
        let button_y1 = py1;
        let pill_text_y = (py0 + bar_h / 2 - cap_center_fix - (line_height_px - target_pixel_height as i32) / 2) / scale;

        if !has_key {
            let pill_w = (bar_h * 2 + 24).min(view_size.x as i32 - text_left - 28);
            let px0 = text_left + ((view_size.x as i32 - text_left - 28) - pill_w) / 2;
            let px1 = px0 + pill_w;
            self.prompt_rect = [px0, py0, px1, py1];

            // Subtle Material elevation shadow.
            fill_rounded_rect(
                &mut img.as_mut(),
                px0,
                py0 + 6,
                px1,
                py1 + 6,
                radius,
                rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 95,
                },
            );
            // Primary Material pill button with child-friendly sparkles icon (no English text).
            fill_rounded_rect(
                &mut img.as_mut(),
                px0,
                py0,
                px1,
                py1,
                radius,
                rgba8 {
                    r: 56,
                    g: 132,
                    b: 244,
                    a: 250,
                },
            );
            self.mic_rect = [0, 0, 0, 0];
            self.camera_rect = [0, 0, 0, 0];
            draw_sparkles_icon(
                &mut img.as_mut(),
                (px0 + px1) / 2,
                (py0 + py1) / 2,
                bar_h / 2,
            );
        } else {
            let right_edge = (view_size.x as i32 - 28).max(text_left + bar_h * 2 + 32);
            let mx1 = right_edge;
            let mx0 = mx1 - bar_h;
            let cx1 = mx0 - 16;
            let cx0 = cx1 - bar_h;
            let px0 = text_left;
            let px1 = (cx0 - 16).max(px0 + 1);
            self.prompt_rect = [px0, py0, px1, py1];
            self.camera_rect = [cx0, button_y0, cx1, button_y1];
            self.mic_rect = [mx0, button_y0, mx1, button_y1];

            let bg = if prompt_focused {
                rgba8 {
                    r: 28,
                    g: 38,
                    b: 54,
                    a: 248,
                }
            } else {
                rgba8 {
                    r: 28,
                    g: 34,
                    b: 44,
                    a: 238,
                }
            };
            let display_text = if prompt.is_empty() && !prompt_focused {
                "...".to_string()
            } else if prompt_focused {
                format!("{prompt}|")
            } else {
                format!("> {prompt}")
            };

            fill_rounded_rect(
                &mut img.as_mut(),
                px0,
                py0 + 4,
                px1,
                py1 + 4,
                radius,
                rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 80,
                },
            );
            fill_rounded_rect(&mut img.as_mut(), px0, py0, px1, py1, radius, bg);
            if prompt_focused {
                let inner_pad = 36;
                let max_chars = (((px1 - px0) - inner_pad * 2) / approx_char_w.max(1)).max(12) as usize;
                let wrapped = wrap_text_lines(&display_text, max_chars);
                let max_lines = (((py1 - py0) - inner_pad * 2) / line_height_px.max(1)).max(1) as usize;
                let start = wrapped.len().saturating_sub(max_lines);
                let visible = wrapped[start..].join("\n");
                img.commands.push(OverlayCommand::Text(QueuedText {
                    text: visible,
                    style: Vec::new(),
                    color: text::default_color(),
                    scale,
                    offset_px: [(px0 + inner_pad) as f32, (py0 + inner_pad) as f32],
                    clip_rect: [px0 as f32, py0 as f32, px1 as f32, py1 as f32],
                }));
            } else {
                let pill_scale_f = scale.num as f32 / scale.div.max(1) as f32;
                img.commands.push(OverlayCommand::Text(QueuedText {
                    text: display_text,
                    style: Vec::new(),
                    color: text::default_color(),
                    scale,
                    offset_px: [(px0 + 36) as f32, pill_text_y as f32 * pill_scale_f],
                    clip_rect: [px0 as f32, py0 as f32, px1 as f32, py1 as f32],
                }));
            }

            // Circular Material camera button to the left of the mic button.
            fill_rounded_rect(
                &mut img.as_mut(),
                cx0,
                button_y0 + 4,
                cx1,
                button_y1 + 4,
                bar_h / 2,
                rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 90,
                },
            );
            fill_rounded_rect(
                &mut img.as_mut(),
                cx0,
                button_y0,
                cx1,
                button_y1,
                bar_h / 2,
                rgba8 {
                    r: 46,
                    g: 125,
                    b: 92,
                    a: 250,
                },
            );
            let cam_cx = (cx0 + cx1) / 2;
            let cam_cy = (button_y0 + button_y1) / 2 + 2;
            let body_hw = (bar_h / 4).max(16);
            let body_hh = (bar_h / 6).max(11);
            let icon_white = rgba8 {
                r: 245,
                g: 248,
                b: 252,
                a: 255,
            };
            let cam_lens_bg = rgba8 {
                r: 46,
                g: 125,
                b: 92,
                a: 255,
            };
            // Camera top bump.
            fill_rounded_rect(
                &mut img.as_mut(),
                cam_cx - body_hw / 2,
                cam_cy - body_hh - 6,
                cam_cx + body_hw / 2,
                cam_cy - body_hh + 4,
                4,
                icon_white,
            );
            // Camera body.
            fill_rounded_rect(
                &mut img.as_mut(),
                cam_cx - body_hw,
                cam_cy - body_hh,
                cam_cx + body_hw,
                cam_cy + body_hh,
                6,
                icon_white,
            );
            // Lens ring cutout + inner glass dot.
            let outer_r = (body_hh - 3).max(6);
            fill_rounded_rect(
                &mut img.as_mut(),
                cam_cx - outer_r,
                cam_cy - outer_r,
                cam_cx + outer_r,
                cam_cy + outer_r,
                outer_r,
                cam_lens_bg,
            );
            let inner_r = (outer_r / 2).max(3);
            fill_rounded_rect(
                &mut img.as_mut(),
                cam_cx - inner_r,
                cam_cy - inner_r,
                cam_cx + inner_r,
                cam_cy + inner_r,
                inner_r,
                icon_white,
            );

            // Circular Material mic button to the right of the prompt bar.
            let mic_bg = if self.speech_available {
                rgba8 {
                    r: 56,
                    g: 132,
                    b: 244,
                    a: 250,
                }
            } else {
                rgba8 {
                    r: 58,
                    g: 66,
                    b: 80,
                    a: 215,
                }
            };
            fill_rounded_rect(
                &mut img.as_mut(),
                mx0,
                button_y0 + 4,
                mx1,
                button_y1 + 4,
                bar_h / 2,
                rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 90,
                },
            );
            fill_rounded_rect(&mut img.as_mut(), mx0, button_y0, mx1, button_y1, bar_h / 2, mic_bg);
            draw_mic_icon(&mut img.as_mut(), (mx0 + mx1) / 2, (button_y0 + button_y1) / 2, bar_h / 2);
        }

        // Optional status line / icon button right above the prompt bar
        // (skip when the loading-error screen is already showing the integrated AI retry pill).
        if !status.is_empty() {
            let status_h = (target_pixel_height as i32 * 2).clamp(48, 72);
            let sy1 = py0 - 16;
            let sy0 = (sy1 - status_h).max(0);
            let max_sx1 = view_size.x as i32 - 28;
            self.status_rect = draw_status_pill(
                &mut img.as_mut(),
                view_size,
                scale,
                line_height_px,
                text_left,
                sy0,
                sy1,
                max_sx1,
                approx_char_w,
                status,
            );
        }

        // Clip scrolled code text above the bottom prompt bar / status pill so GPU text
        // never bleeds over footer controls.
        let mut code_clip_bottom = view_size.y as f32;
        if self.prompt_rect[1] > 0 {
            code_clip_bottom = code_clip_bottom.min((self.prompt_rect[1] - 12) as f32);
        }
        if self.status_rect[1] > 0 {
            code_clip_bottom = code_clip_bottom.min((self.status_rect[1] - 12) as f32);
        }
        if code_clip_bottom < view_size.y as f32
            && let Some(OverlayCommand::Text(code_item)) = img.commands.iter_mut().find(|c| {
                matches!(c, OverlayCommand::Text(item) if item.clip_rect[3] >= view_size.y as f32)
            })
        {
            code_item.clip_rect[3] = code_clip_bottom.max(code_item.clip_rect[1]);
        }

        // Draw inline error tooltip card for the tapped squiggled line.
        if code_view_top > 0
            && let Some(selected_idx) = self.selected_error_index
            && let Some(code_error) = self.code_errors.get(selected_idx)
            && let Some(&(line_idx, _, _, _)) = self
                .cached_squiggles
                .iter()
                .find(|&&(_, _, _, err_idx)| err_idx == selected_idx)
        {
            let pad_x = 20i32;
            let pad_y = 14i32;
            let accent_w = 6i32;
            let px0 = text_left.max(handle_w + 12);
            let px1 = (view_size.x as i32 - 20).max(px0 + 160);
            let inner_w = (px1 - px0 - pad_x * 2 - accent_w).max(100);
            let max_chars = (inner_w / approx_char_w.max(1)).max(12) as usize;
            let mut msg_lines = wrap_text_lines(&code_error.message, max_chars);
            if msg_lines.is_empty() {
                msg_lines.push("Error".to_string());
            }
            if msg_lines.len() > 6 {
                msg_lines.truncate(6);
                if let Some(last) = msg_lines.last_mut() {
                    last.push_str("...");
                }
            }
            let popup_h = msg_lines.len() as i32 * line_height_px + pad_y * 2;
            let anchor_y0 = code_view_top - scroll_y + line_idx * line_height_px;
            let anchor_y1 = anchor_y0 + line_height_px;
            let bottom_limit = (code_clip_bottom as i32 - 4).max(code_view_top + popup_h + 8);
            let preferred_below = anchor_y1 + 8;
            let py0 = if preferred_below + popup_h <= bottom_limit {
                preferred_below
            } else {
                (anchor_y0 - popup_h - 8).max(code_view_top + 4)
            };
            let py1 = (py0 + popup_h).min(bottom_limit);
            let popup_text = msg_lines.join("\n");

            fill_rounded_rect(
                &mut img.as_mut(),
                px0,
                py0 + 6,
                px1,
                py1 + 6,
                16,
                rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 135,
                },
            );
            fill_rounded_rect(
                &mut img.as_mut(),
                px0,
                py0,
                px1,
                py1,
                16,
                rgba8 {
                    r: 58,
                    g: 24,
                    b: 28,
                    a: 248,
                },
            );
            fill_rounded_rect(
                &mut img.as_mut(),
                px0,
                py0,
                px0 + accent_w + 4,
                py1,
                6,
                rgba8 {
                    r: 255,
                    g: 82,
                    b: 82,
                    a: 255,
                },
            );
            img.commands.push(OverlayCommand::Text(QueuedText {
                text: popup_text,
                style: Vec::new(),
                color: rgb {
                    r: srgb_to_linear(255),
                    g: srgb_to_linear(236),
                    b: srgb_to_linear(236),
                },
                scale,
                offset_px: [(px0 + accent_w + pad_x) as f32, (py0 + pad_y) as f32],
                clip_rect: [
                    (px0 + accent_w + 4) as f32,
                    (py0 + 4) as f32,
                    (px1 - 6) as f32,
                    (py1 - 4) as f32,
                ],
            }));
            self.selected_error_popup_rect = [px0, py0, px1, py1];
        }

        self.cached_code_top = code_view_top;
        self.cached_text_left = text_left;
        self.cached_size = view_size;
        self.cached_scroll_y = scroll_y;
        self.cached_status = status.to_string();
        self.cached_prompt = prompt.to_string();
        self.cached_has_key = has_key;
        self.cached_prompt_focused = prompt_focused;
        self.cached_ime_height_px = ime_height_px;
        self.panel_commands = img.commands;
    }
}

/// Draws either a child-friendly, zero-text "hourglass -> key" fallback button for
/// HTTP 429 rate-limit errors, or a compact status pill for other diagnostic messages.
#[allow(clippy::too_many_arguments)]
fn draw_status_pill(
    target: &mut OverlaySurface,
    _view_size: size,
    scale: Ratio,
    line_height_px: i32,
    x0: i32,
    y0: i32,
    y1: i32,
    max_x1: i32,
    approx_char_w: i32,
    status: &str,
) -> [i32; 4] {
    let status_h = (y1 - y0).max(1);
    if status.contains("429") {
        let pill_w = (status_h * 3 + 24).min(max_x1 - x0);
        if pill_w <= status_h {
            return [0, 0, 0, 0];
        }
        let x1 = x0 + pill_w;
        let cy = (y0 + y1) / 2;
        let icon_r = (status_h as f32 * 0.36) as i32;
        // Subtle shadow + warm amber pill signaling "daily limit -> tap to add key".
        fill_rounded_rect(
            target,
            x0,
            y0 + 4,
            x1,
            y1 + 4,
            status_h / 2,
            rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 90,
            },
        );
        fill_rounded_rect(
            target,
            x0,
            y0,
            x1,
            y1,
            status_h / 2,
            rgba8 {
                r: 230,
                g: 138,
                b: 28,
                a: 245,
            },
        );
        let white = rgba8 {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        };
        let cx_left = x0 + pill_w / 4;
        let cx_mid = x0 + pill_w / 2;
        let cx_right = x0 + (pill_w * 3) / 4;
        draw_hourglass_icon(target, cx_left, cy, icon_r, white);
        draw_arrow_right_icon(target, cx_mid, cy, (icon_r * 4) / 5, white);
        draw_key_icon(target, cx_right, cy, icon_r, white);
        return [x0, y0, x1, y1];
    }

    if status.starts_with("ERR: ") {
        let pill_w = (status_h * 3 + 24).min(max_x1 - x0);
        if pill_w <= status_h {
            return [0, 0, 0, 0];
        }
        let x1 = x0 + pill_w;
        let cy = (y0 + y1) / 2;
        let icon_r = (status_h as f32 * 0.36) as i32;
        // Subtle shadow + coral-red pill signaling "error -> tap to continue chat & fix".
        fill_rounded_rect(
            target,
            x0,
            y0 + 4,
            x1,
            y1 + 4,
            status_h / 2,
            rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 90,
            },
        );
        fill_rounded_rect(
            target,
            x0,
            y0,
            x1,
            y1,
            status_h / 2,
            rgba8 {
                r: 214,
                g: 76,
                b: 68,
                a: 245,
            },
        );
        let white = rgba8 {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        };
        let cx_left = x0 + pill_w / 4;
        let cx_mid = x0 + pill_w / 2;
        let cx_right = x0 + (pill_w * 3) / 4;
        draw_warning_icon(target, cx_left, cy, icon_r, white);
        draw_arrow_right_icon(target, cx_mid, cy, (icon_r * 4) / 5, white);
        draw_sparkles_icon(target, cx_right, cy, (icon_r * 4) / 5);
        return [x0, y0, x1, y1];
    }

    let x1 = (x0 + status.len() as i32 * approx_char_w + 32).min(max_x1);
    if x1 <= x0 + 40 {
        return [0, 0, 0, 0];
    }
    fill_rounded_rect(
        target,
        x0,
        y0,
        x1,
        y1,
        status_h / 2,
        rgba8 {
            r: 24,
            g: 32,
            b: 46,
            a: 235,
        },
    );
    target.commands.push(OverlayCommand::Text(QueuedText {
        text: status.to_string(),
        style: Vec::new(),
        color: text::default_color(),
        scale,
        offset_px: [(x0 + 20) as f32, (y0 + (status_h - line_height_px) / 2) as f32],
        clip_rect: [x0 as f32, y0 as f32, x1 as f32, y1 as f32],
    }));
    [x0, y0, x1, y1]
}

fn draw_hourglass_icon(target: &mut OverlaySurface, cx: i32, cy: i32, r: i32, color: rgba8) {
    let thick = (r / 5).max(2);
    let half_w = (r * 3) / 4;
    // Top & bottom caps
    fill_rounded_rect(target, cx - half_w, cy - r, cx + half_w, cy - r + thick, thick / 2, color);
    fill_rounded_rect(target, cx - half_w, cy + r - thick, cx + half_w, cy + r, thick / 2, color);
    // Tapering bulbs drawn as horizontal bands
    let steps = (r - thick).max(2);
    for i in 0..steps {
        let t = i as f32 / steps as f32; // 0 at cap, 1 at waist
        let hw = ((half_w as f32 * (1.0 - t * 0.78)).round() as i32).max(thick);
        let y_top = cy - r + thick + i;
        let y_bot = cy + r - thick - i;
        // Hollow outline on upper bulb, filled sand on lower bulb
        fill_rect(target, cx - hw, y_top, cx - hw + thick, y_top + 1, color);
        fill_rect(target, cx + hw - thick, y_top, cx + hw, y_top + 1, color);
        if i < steps * 2 / 3 {
            fill_rect(target, cx - hw, y_bot, cx + hw, y_bot + 1, color);
        } else {
            fill_rect(target, cx - hw, y_bot, cx - hw + thick, y_bot + 1, color);
            fill_rect(target, cx + hw - thick, y_bot, cx + hw, y_bot + 1, color);
        }
    }
}

fn draw_warning_icon(target: &mut OverlaySurface, cx: i32, cy: i32, r: i32, color: rgba8) {
    let thick = (r / 4).max(2);
    let top_y = cy - r;
    let bot_y = cy + r;
    let height = (bot_y - top_y).max(1);
    for row in 0..height {
        let t = row as f32 / height as f32;
        let hw = ((r as f32 * t).round() as i32).max(1);
        let y = top_y + row;
        if row >= height - thick {
            fill_rect(target, cx - hw, y, cx + hw, y + 1, color);
        } else {
            fill_rect(target, cx - hw, y, cx - hw + thick, y + 1, color);
            fill_rect(target, cx + hw - thick, y, cx + hw, y + 1, color);
        }
    }
    let stem_h = (r * 3) / 5;
    let stem_top = cy - r / 3;
    fill_rounded_rect(
        target,
        cx - thick / 2,
        stem_top,
        cx + (thick + 1) / 2,
        stem_top + stem_h,
        thick / 2,
        color,
    );
    let dot_r = (thick / 2).max(1);
    let dot_cy = bot_y - thick - dot_r - 1;
    fill_rounded_rect(
        target,
        cx - dot_r,
        dot_cy - dot_r,
        cx + dot_r,
        dot_cy + dot_r,
        dot_r,
        color,
    );
}

fn draw_arrow_right_icon(target: &mut OverlaySurface, cx: i32, cy: i32, r: i32, color: rgba8) {
    let thick = (r / 4).max(2);
    let half_t = (thick / 2).max(1);
    fill_rounded_rect(target, cx - r, cy - half_t, cx + r, cy + half_t, half_t, color);
    let head = (r * 2) / 3;
    for i in 0..head {
        let x = cx + r - i;
        fill_rect(target, x - thick / 2, cy - i - half_t, x + thick / 2 + 1, cy - i + half_t, color);
        fill_rect(target, x - thick / 2, cy + i - half_t, x + thick / 2 + 1, cy + i + half_t, color);
    }
}

fn draw_key_icon_raw(target: &mut Image<&mut [rgba8]>, cx: i32, cy: i32, r: i32, color: rgba8) {
    let thick = (r / 4).max(2);
    let ring_r = (r * 5) / 10;
    let ring_cx = cx - r / 2;
    // Key ring (circle SDF outline)
    let w = target.size.x as i32;
    let h = target.size.y as i32;
    let stride = target.stride as usize;
    let x0 = (ring_cx - ring_r - 1).clamp(0, w);
    let x1 = (ring_cx + ring_r + 2).clamp(0, w);
    let y0 = (cy - ring_r - 1).clamp(0, h);
    let y1 = (cy + ring_r + 2).clamp(0, h);
    let outer = ring_r as f32;
    let inner = (ring_r - thick).max(1) as f32;
    for y in y0..y1 {
        let dy = (y - cy) as f32;
        let row = y as usize * stride;
        for x in x0..x1 {
            let dx = (x - ring_cx) as f32;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= outer && dist >= inner {
                target.data[row + x as usize] = color;
            }
        }
    }
    // Shaft extending right
    let shaft_x0 = ring_cx + ring_r - 1;
    let shaft_x1 = cx + r;
    let half_t = (thick / 2).max(1);
    let sprite_rect = |img: &mut Image<&mut [rgba8]>, x0: i32, y0: i32, x1: i32, y1: i32| {
        let w = img.size.x as i32;
        let h = img.size.y as i32;
        for y in y0.clamp(0, h)..y1.clamp(0, h) {
            let row = y as usize * img.stride as usize;
            for x in x0.clamp(0, w)..x1.clamp(0, w) {
                img.data[row + x as usize] = color;
            }
        }
    };
    sprite_rect(target, shaft_x0, cy - half_t, shaft_x1, cy + half_t);
    // Two little teeth pointing down
    let tooth_w = thick.max(2);
    let tooth_h = (r * 2) / 5;
    sprite_rect(target, shaft_x1 - tooth_w, cy, shaft_x1, cy + tooth_h);
    sprite_rect(
        target,
        shaft_x1 - tooth_w * 3,
        cy,
        shaft_x1 - tooth_w * 2,
        cy + (tooth_h * 3) / 4,
    );
}

fn compute_grid_layout(count: usize, width: i32, height: i32) -> (usize, usize) {
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    let mut best_cols = 1usize;
    let mut best_rows = count.max(1);
    let mut best_tile = 0.0f32;
    for cols in 1..=count.max(1) {
        let rows = (count + cols - 1) / cols;
        let tile = (w / cols as f32).min(h / rows as f32);
        if tile > best_tile {
            best_tile = tile;
            best_cols = cols;
            best_rows = rows;
        }
    }
    (best_cols, best_rows)
}

fn placeholder_color_for_name(name: &str) -> rgba8 {
    let mut hash: u32 = 2166136261;
    for byte in name.bytes() {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(16777619);
    }
    let r = 34 + ((hash & 0xFF) % 42) as u8;
    let g = 42 + (((hash >> 8) & 0xFF) % 48) as u8;
    let b = 58 + (((hash >> 16) & 0xFF) % 60) as u8;
    rgba8 { r, g, b, a: 235 }
}

fn draw_code_toggle_button(
    target: &mut OverlaySurface,
    _view_size: size,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    is_open: bool,
) {
    fill_rounded_rect(
        target,
        x0,
        y0 + 4,
        x1,
        y1 + 4,
        radius,
        rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 95,
        },
    );
    let bg = if is_open {
        rgba8 {
            r: 56,
            g: 132,
            b: 244,
            a: 245,
        }
    } else {
        rgba8 {
            r: 28,
            g: 36,
            b: 50,
            a: 240,
        }
    };
    fill_rounded_rect(target, x0, y0, x1, y1, radius, bg);
    let font = text::default_font();
    let label_px = (((x1 - x0) * 32) / 100).clamp(22, 48) as u32;
    let label_scale = Ratio {
        num: label_px,
        div: font[0].units_per_em() as u32,
    };
    let label = if is_open { "3D" } else { "<>" };
    let approx_w = (label_px as i32 * 6) / 10;
    let label_x = (x0 + x1 - approx_w * 2) / 2;
    let label_y = y0 + (y1 - y0 - label_px as i32) / 2;
    target.commands.push(OverlayCommand::Text(QueuedText {
        text: label.to_string(),
        style: Vec::new(),
        color: text::default_color(),
        scale: label_scale,
        offset_px: [label_x as f32, label_y as f32],
        clip_rect: [x0 as f32, y0 as f32, x1 as f32, y1 as f32],
    }));
}

fn draw_language_button(
    target: &mut OverlaySurface,
    _view_size: size,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    language: SpeechLanguage,
) {
    let (stripe_a, stripe_b, stripe_c) = match language {
        SpeechLanguage::English => (
            rgba8 { r: 24, g: 68, b: 148, a: 255 },
            rgba8 { r: 235, g: 240, b: 250, a: 255 },
            rgba8 { r: 205, g: 48, b: 58, a: 255 },
        ),
        SpeechLanguage::French => (
            rgba8 { r: 28, g: 82, b: 196, a: 255 },
            rgba8 { r: 245, g: 246, b: 248, a: 255 },
            rgba8 { r: 218, g: 56, b: 64, a: 255 },
        ),
        SpeechLanguage::German => (
            rgba8 { r: 30, g: 32, b: 36, a: 255 },
            rgba8 { r: 210, g: 48, b: 48, a: 255 },
            rgba8 { r: 242, g: 198, b: 56, a: 255 },
        ),
        SpeechLanguage::Spanish => (
            rgba8 { r: 198, g: 38, b: 46, a: 255 },
            rgba8 { r: 242, g: 198, b: 56, a: 255 },
            rgba8 { r: 198, g: 38, b: 46, a: 255 },
        ),
    };
    fill_rounded_rect(
        target,
        x0,
        y0 + 4,
        x1,
        y1 + 4,
        radius,
        rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 95,
        },
    );
    fill_rounded_rect(
        target,
        x0,
        y0,
        x1,
        y1,
        radius,
        rgba8 {
            r: 28,
            g: 36,
            b: 50,
            a: 240,
        },
    );
    // Compact tri-color language stripe at bottom of the button.
    let bar_w = ((x1 - x0) * 55) / 100;
    let bar_h = ((y1 - y0) / 11).max(6);
    let bx0 = (x0 + x1 - bar_w) / 2;
    let by0 = y1 - bar_h - (y1 - y0) / 6;
    let seg = bar_w / 3;
    fill_rect(target, bx0, by0, bx0 + seg, by0 + bar_h, stripe_a);
    fill_rect(target, bx0 + seg, by0, bx0 + seg * 2, by0 + bar_h, stripe_b);
    fill_rect(target, bx0 + seg * 2, by0, bx0 + bar_w, by0 + bar_h, stripe_c);

    // Crisp 2-letter code (EN / FR / DE / ES) above the flag stripe.
    let font = text::default_font();
    let label_px = (((x1 - x0) * 34) / 100).clamp(24, 52) as u32;
    let label_scale = Ratio {
        num: label_px,
        div: font[0].units_per_em() as u32,
    };
    let approx_w = (label_px as i32 * 6) / 10;
    let label_x = (x0 + x1 - approx_w * 2) / 2;
    let label_y = y0 + (y1 - y0) / 5;
    target.commands.push(OverlayCommand::Text(QueuedText {
        text: language.code().to_string(),
        style: Vec::new(),
        color: text::default_color(),
        scale: label_scale,
        offset_px: [label_x as f32, label_y as f32],
        clip_rect: [x0 as f32, y0 as f32, x1 as f32, y1 as f32],
    }));
}

fn draw_cell_stem_label(
    target: &mut OverlaySurface,
    _view_size: size,
    units_per_em: u32,
    item: &str,
    cx0: i32,
    cx1: i32,
    cy1: i32,
) {
    let cell_w = cx1 - cx0;
    let stem = item.strip_suffix(".ulam").unwrap_or(item);
    let label_px = ((cell_w / 10).clamp(14, 24)) as u32;
    let label_scale = Ratio {
        num: label_px,
        div: units_per_em,
    };
    let approx_w = (label_px as i32 * 3 / 5).max(1);
    let max_chars = ((cell_w - 16) / approx_w).max(4) as usize;
    let display_label: String = stem.chars().take(max_chars).collect();
    let label_w = display_label.chars().count() as i32 * approx_w;
    let label_x = ((cx0 + cx1 - label_w) / 2).max(cx0 + 6);
    let label_y = cy1 - label_px as i32 - 14;
    target.commands.push(OverlayCommand::Text(QueuedText {
        text: display_label,
        style: Vec::new(),
        color: text::default_color(),
        scale: label_scale,
        offset_px: [label_x as f32, label_y as f32],
        clip_rect: [cx0 as f32, (cy1 - label_px as i32 - 32) as f32, cx1 as f32, cy1 as f32],
    }));
}

fn draw_cross_icon(target: &mut OverlaySurface, cx: i32, cy: i32, radius: i32) {
    let half_thick = (radius / 4).max(2) as f32;
    let color = rgba8 {
        r: 248,
        g: 175,
        b: 175,
        a: 255,
    };
    draw_line(target, cx - radius, cy - radius, cx + radius, cy + radius, half_thick, color);
    draw_line(target, cx - radius, cy + radius, cx + radius, cy - radius, half_thick, color);
}

fn build_assembly_color_map(roots: &HashSet<String>) -> HashMap<String, rgba8> {
    // Assign each unique top-level assembly a distinct sequential color.
    const PALETTE: &[rgba8] = &[
        rgba8 { r: 72,  g: 202, b: 228, a: 255 }, // cyan
        rgba8 { r: 255, g: 122, b: 102, a: 255 }, // coral
        rgba8 { r: 152, g: 222, b: 102, a: 255 }, // lime
        rgba8 { r: 186, g: 148, b: 255, a: 255 }, // violet
        rgba8 { r: 255, g: 204, b: 77,  a: 255 }, // gold
        rgba8 { r: 255, g: 132, b: 196, a: 255 }, // pink
        rgba8 { r: 96,  g: 224, b: 182, a: 255 }, // mint
        rgba8 { r: 120, g: 176, b: 255, a: 255 }, // sky
    ];
    let mut sorted: Vec<&String> = roots.iter().collect();
    sorted.sort();
    sorted
        .into_iter()
        .enumerate()
        .map(|(index, name)| (name.clone(), PALETTE[index % PALETTE.len()]))
        .collect()
}

/// Draws a flat-topped 6-tooth mechanical gear/cog (distinct from a spiky sun icon).
fn draw_cog_icon_raw(
    target: &mut Image<&mut [rgba8]>,
    cx: i32,
    cy: i32,
    outer_r: f32,
    color: rgba8,
) {
    let w = target.size.x as i32;
    let h = target.size.y as i32;
    let stride = target.stride as usize;
    let pad = outer_r.ceil() as i32 + 2;
    let x0 = (cx - pad).clamp(0, w);
    let x1 = (cx + pad).clamp(0, w);
    let y0 = (cy - pad).clamp(0, h);
    let y1 = (cy + pad).clamp(0, h);
    let root_r = outer_r * 0.72;
    let tip_r = outer_r;
    let hole_r = outer_r * 0.36;
    let tooth_count = 6.0f32;
    let sector = std::f32::consts::TAU / tooth_count;

    for y in y0..y1 {
        let dy = (y - cy) as f32;
        let row = y as usize * stride;
        for x in x0..x1 {
            let dx = (x - cx) as f32;
            let dist = (dx * dx + dy * dy).sqrt();
            let angle = (dy.atan2(dx) + std::f32::consts::TAU) % std::f32::consts::TAU;
            let phase = (angle % sector) / sector; // 0..1 within one tooth period
            // Square-shouldered flat-top tooth occupying ~44% of each period.
            let in_tooth = (phase - 0.5).abs() < 0.22;
            let gear_r = if in_tooth { tip_r } else { root_r };
            let outer_cov = (gear_r + 0.5 - dist).clamp(0.0, 1.0);
            let inner_cov = (dist + 0.5 - hole_r).clamp(0.0, 1.0);
            let cov = outer_cov.min(inner_cov);
            if cov <= 0.0 {
                continue;
            }
            let src_a = (color.a as f32 / 255.0) * cov;
            let inv = 1.0 - src_a;
            let dst = &mut target.data[row + x as usize];
            let dst_a = dst.a as f32 / 255.0;
            let out_a = src_a + dst_a * inv;
            if out_a > 0.0 {
                dst.r = ((color.r as f32 * src_a + dst.r as f32 * dst_a * inv) / out_a) as u8;
                dst.g = ((color.g as f32 * src_a + dst.g as f32 * dst_a * inv) / out_a) as u8;
                dst.b = ((color.b as f32 * src_a + dst.b as f32 * dst_a * inv) / out_a) as u8;
                dst.a = (out_a * 255.0) as u8;
            }
        }
    }
}

/// Draws a distinct solid isometric cube badge to mark top-level assembly/root models.
fn draw_assembly_icon(
    target: &mut OverlaySurface,
    cx: i32,
    cy: i32,
    r: i32,
    color: rgba8,
) {
    let rf = r as f32;
    let dx = (rf * 0.866) as i32;
    let dy = (rf * 0.5) as i32;
    let thick = (rf * 0.14).max(1.8);
    let top = (cx, cy - r);
    let top_right = (cx + dx, cy - dy);
    let bottom_right = (cx + dx, cy + dy);
    let bottom = (cx, cy + r);
    let bottom_left = (cx - dx, cy + dy);
    let top_left = (cx - dx, cy - dy);
    let center = (cx, cy);

    // Outer hexagonal cube silhouette + inner Y-edges in assembly color.
    for ((ax, ay), (bx, by)) in [
        (top, top_right),
        (top_right, bottom_right),
        (bottom_right, bottom),
        (bottom, bottom_left),
        (bottom_left, top_left),
        (top_left, top),
    ] {
        draw_line(target, ax, ay, bx, by, thick, color);
    }
    for (bx, by) in [top_left, top_right, bottom] {
        draw_line(target, center.0, center.1, bx, by, thick * 0.85, color);
    }
}

fn draw_parts_button(
    target: &mut OverlaySurface,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    active: bool,
) {
    fill_rounded_rect(
        target,
        x0,
        y0 + 6,
        x1,
        y1 + 6,
        radius,
        rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 95,
        },
    );
    let bg = if active {
        rgba8 {
            r: 68,
            g: 96,
            b: 142,
            a: 245,
        }
    } else {
        rgba8 {
            r: 36,
            g: 44,
            b: 58,
            a: 235,
        }
    };
    fill_rounded_rect(target, x0, y0, x1, y1, radius, bg);

    let cx = (x0 + x1) / 2;
    let cy = (y0 + y1) / 2;
    let fg = if active {
        rgba8 {
            r: 255,
            g: 214,
            b: 102,
            a: 255,
        }
    } else {
        rgba8 {
            r: 225,
            g: 234,
            b: 245,
            a: 255,
        }
    };
    draw_cog_icon(target, cx, cy, (radius as f32 * 0.56).max(16.0), fg);
}

fn draw_upload_button(
    target: &mut OverlaySurface,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    state: SubmitButtonState,
) {
    fill_rounded_rect(
        target,
        x0,
        y0 + 6,
        x1,
        y1 + 6,
        radius,
        rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 95,
        },
    );
    let (bg, fg) = match state {
        SubmitButtonState::Idle => (
            rgba8 {
                r: 36,
                g: 44,
                b: 58,
                a: 235,
            },
            rgba8 {
                r: 225,
                g: 234,
                b: 245,
                a: 255,
            },
        ),
        SubmitButtonState::Uploading => (
            rgba8 {
                r: 120,
                g: 92,
                b: 28,
                a: 245,
            },
            rgba8 {
                r: 255,
                g: 232,
                b: 140,
                a: 255,
            },
        ),
        SubmitButtonState::Success => (
            rgba8 {
                r: 40,
                g: 112,
                b: 72,
                a: 245,
            },
            rgba8 {
                r: 215,
                g: 255,
                b: 226,
                a: 255,
            },
        ),
        SubmitButtonState::Failed => (
            rgba8 {
                r: 128,
                g: 44,
                b: 48,
                a: 245,
            },
            rgba8 {
                r: 255,
                g: 212,
                b: 212,
                a: 255,
            },
        ),
    };
    fill_rounded_rect(target, x0, y0, x1, y1, radius, bg);

    let cx = (x0 + x1) / 2;
    let cy = (y0 + y1) / 2;
    let r = (radius as f32 * 0.42) as i32;
    let thick = (r as f32 * 0.19).max(2.5);

    // Tray along the bottom.
    let tray_y = cy + (r * 3) / 4;
    let tray_half_w = r;
    let tray_lip = (r * 2) / 5;
    draw_line(target, cx - tray_half_w, tray_y, cx + tray_half_w, tray_y, thick, fg);
    draw_line(
        target,
        cx - tray_half_w,
        tray_y - tray_lip,
        cx - tray_half_w,
        tray_y,
        thick,
        fg,
    );
    draw_line(
        target,
        cx + tray_half_w,
        tray_y - tray_lip,
        cx + tray_half_w,
        tray_y,
        thick,
        fg,
    );

    if state == SubmitButtonState::Success {
        // Crisp checkmark inside the tray.
        draw_line(
            target,
            cx - r / 2,
            cy,
            cx - r / 8,
            cy + (r * 2) / 5,
            thick * 1.1,
            fg,
        );
        draw_line(
            target,
            cx - r / 8,
            cy + (r * 2) / 5,
            cx + (r * 5) / 8,
            cy - (r * 2) / 5,
            thick * 1.1,
            fg,
        );
    } else {
        // Upward arrow shaft + head.
        let shaft_top = cy - (r * 4) / 5;
        let shaft_bottom = cy + (r * 2) / 5;
        draw_line(target, cx, shaft_bottom, cx, shaft_top, thick, fg);
        let head = (r * 3) / 5;
        draw_line(target, cx, shaft_top, cx - head, shaft_top + head, thick, fg);
        draw_line(target, cx, shaft_top, cx + head, shaft_top + head, thick, fg);
    }
}

fn draw_line(
    target: &mut OverlaySurface,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    half_thick: f32,
    color: rgba8,
) {
    if half_thick <= 0.0 || color.a == 0 {
        return;
    }
    target.commands.push(OverlayCommand::Line {
        start: [x0 as f32, y0 as f32],
        end: [x1 as f32, y1 as f32],
        thickness: half_thick * 2.0,
        color: rgba8_to_linear(color),
        clip: target.full_clip(),
    });
}

fn draw_wireframe_button(
    target: &mut OverlaySurface,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    active: bool,
) {
    fill_rounded_rect(
        target,
        x0,
        y0 + 6,
        x1,
        y1 + 6,
        radius,
        rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 95,
        },
    );
    let bg = if active {
        rgba8 {
            r: 56,
            g: 132,
            b: 244,
            a: 245,
        }
    } else {
        rgba8 {
            r: 36,
            g: 44,
            b: 58,
            a: 235,
        }
    };
    fill_rounded_rect(target, x0, y0, x1, y1, radius, bg);

    // Isometric 3D wireframe cube (hexagon outline + 3 inner Y-ribs)
    let cx = (x0 + x1) / 2;
    let cy = (y0 + y1) / 2;
    let r = (radius as f32 * 0.56).max(16.0);
    let half_thick = (radius as f32 * 0.048).max(2.0);
    let dx = (r * 0.866) as i32; // cos(30 deg)
    let dy = (r * 0.5) as i32;   // sin(30 deg)
    let ri = r as i32;

    let top = (cx, cy - ri);
    let top_right = (cx + dx, cy - dy);
    let bottom_right = (cx + dx, cy + dy);
    let bottom = (cx, cy + ri);
    let bottom_left = (cx - dx, cy + dy);
    let top_left = (cx - dx, cy - dy);
    let center = (cx, cy);

    let fg = rgba8 {
        r: 235,
        g: 242,
        b: 250,
        a: 255,
    };
    let fg_dim = rgba8 {
        r: 185,
        g: 205,
        b: 230,
        a: 200,
    };

    // Outer hexagonal silhouette
    let outer = [
        (top, top_right),
        (top_right, bottom_right),
        (bottom_right, bottom),
        (bottom, bottom_left),
        (bottom_left, top_left),
        (top_left, top),
    ];
    for ((ax, ay), (bx, by)) in outer {
        draw_line(target, ax, ay, bx, by, half_thick, fg);
    }
    // Front 3 edges meeting at center
    for (bx, by) in [top_left, top_right, bottom] {
        draw_line(target, center.0, center.1, bx, by, half_thick * 0.9, fg_dim);
    }
}

fn draw_view_mode_button(
    target: &mut OverlaySurface,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    mode: RenderMode,
) {
    fill_rounded_rect(
        target,
        x0,
        y0 + 6,
        x1,
        y1 + 6,
        radius,
        rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 95,
        },
    );
    let bg = if mode == RenderMode::Lit {
        rgba8 {
            r: 36,
            g: 44,
            b: 58,
            a: 235,
        }
    } else {
        rgba8 {
            r: 68,
            g: 96,
            b: 142,
            a: 245,
        }
    };
    fill_rounded_rect(target, x0, y0, x1, y1, radius, bg);

    let cx = (x0 + x1) / 2;
    let cy = (y0 + y1) / 2;
    let sphere_r = (radius / 2).max(16);
    let pad = sphere_r + 2;
    let mode_id = match mode {
        RenderMode::Lit => 0,
        RenderMode::Clay => 1,
        RenderMode::Albedo => 2,
        RenderMode::Normals => 3,
        RenderMode::UvGrid => 4,
        _ => 5,
    };
    target.commands.push(OverlayCommand::Sprite {
        key: SpriteKey::ViewModeSphere {
            radius: sphere_r,
            mode: mode_id,
        },
        rect: [
            (cx - pad) as f32,
            (cy - pad) as f32,
            (pad * 2) as f32,
            (pad * 2) as f32,
        ],
        clip: target.full_clip(),
    });
}

fn draw_models_button(
    target: &mut OverlaySurface,
    mx0: i32,
    my0: i32,
    mx1: i32,
    my1: i32,
    radius: i32,
    active: bool,
) {
    fill_rounded_rect(
        target,
        mx0,
        my0 + 6,
        mx1,
        my1 + 6,
        radius,
        rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 95,
        },
    );
    let bg = if active {
        rgba8 {
            r: 56,
            g: 112,
            b: 168,
            a: 245,
        }
    } else {
        rgba8 {
            r: 36,
            g: 44,
            b: 58,
            a: 235,
        }
    };
    fill_rounded_rect(target, mx0, my0, mx1, my1, radius, bg);

    let cx = (mx0 + mx1) / 2;
    let cy = (my0 + my1) / 2;
    let cell = (radius / 3).max(10);
    let gap = (radius / 7).max(4);
    let offset = (cell + gap) / 2;
    let corner = (cell / 4).max(3);
    let fg = rgba8 {
        r: 235,
        g: 242,
        b: 250,
        a: 255,
    };
    for grid_y in [-1, 1] {
        for grid_x in [-1, 1] {
            let cell_cx = cx + grid_x * offset;
            let cell_cy = cy + grid_y * offset;
            fill_rounded_rect(
                target,
                cell_cx - cell / 2,
                cell_cy - cell / 2,
                cell_cx + cell / 2,
                cell_cy + cell / 2,
                corner,
                fg,
            );
        }
    }
}

fn draw_builtins_button(
    target: &mut OverlaySurface,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    active: bool,
) {
    fill_rounded_rect(
        target,
        x0,
        y0 + 5,
        x1,
        y1 + 5,
        radius,
        rgba8 { r: 0, g: 0, b: 0, a: 95 },
    );
    let bg = if active {
        rgba8 { r: 74, g: 112, b: 162, a: 245 }
    } else {
        rgba8 { r: 36, g: 44, b: 58, a: 235 }
    };
    fill_rounded_rect(target, x0, y0, x1, y1, radius, bg);
    let font = text::default_font();
    let px = (((x1 - x0) * 32) / 100).clamp(22, 48) as u32;
    target.commands.push(OverlayCommand::Text(QueuedText {
        text: "fn".to_string(),
        style: Vec::new(),
        color: text::default_color(),
        scale: Ratio { num: px, div: font[0].units_per_em() as u32 },
        offset_px: [
            ((x0 + x1) / 2 - px as i32 / 2) as f32,
            (y0 + (y1 - y0 - px as i32) / 2) as f32,
        ],
        clip_rect: [x0 as f32, y0 as f32, x1 as f32, y1 as f32],
    }));
}

fn draw_bug_button(
    target: &mut OverlaySurface,
    bx0: i32,
    by0: i32,
    bx1: i32,
    by1: i32,
    radius: i32,
    active: bool,
) {
    fill_rounded_rect(
        target,
        bx0,
        by0 + 6,
        bx1,
        by1 + 6,
        radius,
        rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 95,
        },
    );
    let bg = if active {
        rgba8 {
            r: 196,
            g: 86,
            b: 54,
            a: 245,
        }
    } else {
        rgba8 {
            r: 36,
            g: 44,
            b: 58,
            a: 235,
        }
    };
    fill_rounded_rect(target, bx0, by0, bx1, by1, radius, bg);

    let cx = (bx0 + bx1) / 2;
    let cy = (by0 + by1) / 2;
    let icon_r = (radius / 2).max(16);
    let fg = rgba8 {
        r: 235,
        g: 242,
        b: 250,
        a: 255,
    };
    // Body oval
    fill_rounded_rect(
        target,
        cx - icon_r / 2 - 2,
        cy - icon_r / 2 + 4,
        cx + icon_r / 2 + 2,
        cy + icon_r / 2 + 8,
        icon_r / 2,
        fg,
    );
    // Head
    fill_rounded_rect(
        target,
        cx - icon_r / 3,
        cy - icon_r / 2 - icon_r / 3 + 2,
        cx + icon_r / 3,
        cy - icon_r / 2 + 8,
        icon_r / 3,
        fg,
    );
    // Center wing split
    fill_rect(target, cx - 2, cy - icon_r / 2 + 6, cx + 2, cy + icon_r / 2 + 6, bg);
    // 6 legs
    let leg_thick = (icon_r / 8).max(3);
    for offset_y in [-icon_r / 5, icon_r / 10, icon_r * 2 / 5] {
        fill_rounded_rect(
            target,
            cx - icon_r - 2,
            cy + offset_y - leg_thick / 2,
            cx - icon_r / 2,
            cy + offset_y + leg_thick / 2,
            leg_thick / 2,
            fg,
        );
        fill_rounded_rect(
            target,
            cx + icon_r / 2,
            cy + offset_y - leg_thick / 2,
            cx + icon_r + 2,
            cy + offset_y + leg_thick / 2,
            leg_thick / 2,
            fg,
        );
    }
}

fn draw_camera_button(
    target: &mut OverlaySurface,
    cx0: i32,
    button_y0: i32,
    cx1: i32,
    button_y1: i32,
    bar_h: i32,
) {
    fill_rounded_rect(
        target,
        cx0,
        button_y0 + 4,
        cx1,
        button_y1 + 4,
        bar_h / 2,
        rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 90,
        },
    );
    fill_rounded_rect(
        target,
        cx0,
        button_y0,
        cx1,
        button_y1,
        bar_h / 2,
        rgba8 {
            r: 46,
            g: 125,
            b: 92,
            a: 250,
        },
    );
    let cam_cx = (cx0 + cx1) / 2;
    let cam_cy = (button_y0 + button_y1) / 2 + 2;
    let body_hw = (bar_h / 4).max(16);
    let body_hh = (bar_h / 6).max(11);
    let icon_white = rgba8 {
        r: 245,
        g: 248,
        b: 252,
        a: 255,
    };
    let cam_lens_bg = rgba8 {
        r: 46,
        g: 125,
        b: 92,
        a: 255,
    };
    fill_rounded_rect(
        target,
        cam_cx - body_hw / 2,
        cam_cy - body_hh - 6,
        cam_cx + body_hw / 2,
        cam_cy - body_hh + 4,
        4,
        icon_white,
    );
    fill_rounded_rect(
        target,
        cam_cx - body_hw,
        cam_cy - body_hh,
        cam_cx + body_hw,
        cam_cy + body_hh,
        6,
        icon_white,
    );
    let outer_r = (body_hh - 3).max(6);
    fill_rounded_rect(
        target,
        cam_cx - outer_r,
        cam_cy - outer_r,
        cam_cx + outer_r,
        cam_cy + outer_r,
        outer_r,
        cam_lens_bg,
    );
    let inner_r = (outer_r / 2).max(3);
    fill_rounded_rect(
        target,
        cam_cx - inner_r,
        cam_cy - inner_r,
        cam_cx + inner_r,
        cam_cy + inner_r,
        inner_r,
        icon_white,
    );
}

fn draw_mic_button(
    target: &mut OverlaySurface,
    mx0: i32,
    button_y0: i32,
    mx1: i32,
    button_y1: i32,
    bar_h: i32,
    speech_available: bool,
) {
    let mic_bg = if speech_available {
        rgba8 {
            r: 56,
            g: 132,
            b: 244,
            a: 250,
        }
    } else {
        rgba8 {
            r: 58,
            g: 66,
            b: 80,
            a: 215,
        }
    };
    fill_rounded_rect(
        target,
        mx0,
        button_y0 + 4,
        mx1,
        button_y1 + 4,
        bar_h / 2,
        rgba8 {
            r: 0,
            g: 0,
            b: 0,
            a: 90,
        },
    );
    fill_rounded_rect(target, mx0, button_y0, mx1, button_y1, bar_h / 2, mic_bg);
    draw_mic_icon(
        target,
        (mx0 + mx1) / 2,
        (button_y0 + button_y1) / 2,
        bar_h / 2,
    );
}

fn draw_pencil_icon(target: &mut OverlaySurface, cx: i32, cy: i32, r: i32, color: rgba8) {
    let r = r.max(6);
    let tx = cx - r;
    let ty = cy + r;
    let ex = cx + r;
    let ey = cy - r;
    let stroke = (r as f32 * 0.24).max(2.0);
    // Pencil body (diagonal shaft)
    draw_line(target, tx + r / 3, ty - r / 3, ex, ey, stroke * 1.4, color);
    // Sharp tip
    draw_line(target, tx, ty, tx + r / 3, ty - r / 3, stroke, color);
    // Eraser cap accent
    let ox = ex - r / 3;
    let oy = ey + r / 3;
    draw_line(target, ox - r / 4, oy - r / 4, ox + r / 4, oy + r / 4, stroke * 0.9, color);
}

fn draw_trash_icon(target: &mut OverlaySurface, cx: i32, cy: i32, r: i32, color: rgba8) {
    let r = r.max(6);
    let stroke = (r as f32 * 0.2).max(2.0);
    // Lid with handle.
    draw_line(target, cx - r, cy - r * 2 / 3, cx + r, cy - r * 2 / 3, stroke, color);
    draw_line(target, cx - r / 3, cy - r, cx + r / 3, cy - r, stroke, color);
    // Tapered can body.
    let top = cy - r / 2;
    let bottom = cy + r;
    draw_line(target, cx - r * 3 / 4, top, cx - r / 2, bottom, stroke, color);
    draw_line(target, cx + r * 3 / 4, top, cx + r / 2, bottom, stroke, color);
    draw_line(target, cx - r / 2, bottom, cx + r / 2, bottom, stroke, color);
    // Ribs.
    draw_line(target, cx, top + r / 4, cx, bottom - r / 4, stroke * 0.8, color);
}

fn draw_squiggle(target: &mut OverlaySurface, x0: i32, x1: i32, y_base: i32, color: rgba8) {
    let wave_step = 6i32;
    let mut x = x0;
    let mut up = false;
    while x < x1 {
        let nx = (x + wave_step).min(x1);
        let y0 = y_base + if up { -2 } else { 2 };
        let y1 = y_base + if up { 2 } else { -2 };
        draw_line(target, x, y0, nx, y1, 2.2, color);
        x = nx;
        up = !up;
    }
}

fn wrap_source_with_styles_px(
    source: &str,
    styles: &[Attribute<Style>],
    code_errors: &[CodeError],
    char_w: impl Fn(char) -> f32,
    max_width_px: f32,
) -> (String, Vec<Attribute<Style>>, i32, Vec<(i32, i32, i32, usize)>) {
    let max_width_px = max_width_px.max(120.0);
    let is_break_after = |ch: char| -> bool {
        matches!(
            ch,
            ' ' | '\t' | ',' | '(' | ')' | '{' | '}' | '[' | ']' | ';' | ':' | '/' | '='
        )
    };

    let mut wrapped = String::with_capacity(source.len() + source.len() / 40 + 16);
    let mut byte_map = vec![0usize; source.len() + 1];
    let mut line_count: i32 = 1;
    let mut line_width: f32 = 0.0;
    // Candidate break inside `wrapped`: (wrapped_byte_pos, width_at_break, orig_byte_pos_after)
    let mut last_break: Option<(usize, f32, usize)> = None;

    for (orig_idx, ch) in source.char_indices() {
        byte_map[orig_idx] = wrapped.len();
        if ch == '\n' {
            wrapped.push('\n');
            line_width = 0.0;
            last_break = None;
            line_count += 1;
            continue;
        }
        let w = char_w(ch);
        if line_width + w > max_width_px && line_width > 0.0 {
            if let Some((break_pos, width_at_break, _)) = last_break {
                // Insert newline at the last clean word/delimiter boundary.
                wrapped.insert(break_pos, '\n');
                // Bump byte_map entries that landed at or after break_pos.
                for mapped in byte_map[..=orig_idx].iter_mut() {
                    if *mapped >= break_pos {
                        *mapped += 1;
                    }
                }
                line_width = (line_width - width_at_break).max(0.0);
                last_break = None;
                line_count += 1;
            } else {
                // Single token wider than the whole line: hard-wrap.
                wrapped.push('\n');
                line_width = 0.0;
                last_break = None;
                line_count += 1;
                byte_map[orig_idx] = wrapped.len();
            }
        }
        wrapped.push(ch);
        line_width += w;
        if is_break_after(ch) {
            last_break = Some((wrapped.len(), line_width, orig_idx + ch.len_utf8()));
        }
    }
    byte_map[source.len()] = wrapped.len();

    let mut mapped_styles = Vec::with_capacity(styles.len());
    for span in styles {
        let start = byte_map[span.range.start.min(source.len())];
        let end = byte_map[span.range.end.min(source.len())];
        if start < end {
            mapped_styles.push(Attribute {
                range: start..end,
                attribute: span.attribute,
            });
        }
    }

    // Compute exact pixel ranges for error squiggles on each wrapped line.
    let mut squiggles = Vec::new();
    for (err_idx, code_error) in code_errors.iter().enumerate() {
        let err_span = &code_error.span;
        let s = byte_map[err_span.start.min(source.len())];
        let e = byte_map[err_span.end.min(source.len())].max((s + 1).min(wrapped.len()));
        let mut line_idx: i32 = 0;
        let mut x: f32 = 0.0;
        let mut cur_start: Option<(i32, i32)> = None;
        for (idx, ch) in wrapped.char_indices() {
            if idx >= s && cur_start.is_none() {
                cur_start = Some((line_idx, x.round() as i32));
            }
            if idx >= e {
                if let Some((l, sx0)) = cur_start.take() {
                    squiggles.push((l, sx0, x.round() as i32, err_idx));
                }
                break;
            }
            if ch == '\n' {
                if let Some((l, sx0)) = cur_start.take() {
                    squiggles.push((l, sx0, x.round() as i32, err_idx));
                    cur_start = Some((line_idx + 1, 0));
                }
                line_idx += 1;
                x = 0.0;
            } else {
                x += char_w(ch);
            }
        }
        if let Some((l, sx0)) = cur_start {
            squiggles.push((l, sx0, x.round() as i32, err_idx));
        }
    }

    (wrapped, mapped_styles, line_count, squiggles)
}

fn wrap_text_lines(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            let word_len = word.chars().count();
            if current.is_empty() {
                if word_len <= max_chars {
                    current.push_str(word);
                } else {
                    let chars: Vec<char> = word.chars().collect();
                    for chunk in chars.chunks(max_chars) {
                        lines.push(chunk.iter().collect());
                    }
                }
            } else if current.chars().count() + 1 + word_len <= max_chars {
                current.push(' ');
                current.push_str(word);
            } else {
                lines.push(std::mem::take(&mut current));
                current.push_str(word);
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn draw_celebration_particles(target: &mut OverlaySurface, view_size: size, progress: f32) {
    let t = progress.clamp(0.0, 1.0);
    let fade = (1.0 - t * t).clamp(0.0, 1.0);
    let alpha = (fade * 255.0).round() as u8;
    if alpha == 0 {
        return;
    }
    let cx = view_size.x as f32 * 0.5;
    let cy = view_size.y as f32 * 0.45;
    let max_radius = view_size.x.min(view_size.y) as f32 * 0.44;
    let ease = 1.0 - (1.0 - t).powi(3);
    let palette = [
        (255u8, 214u8, 70u8),  // gold
        (92u8, 196u8, 255u8),  // sky blue
        (108u8, 232u8, 170u8), // mint
        (255u8, 128u8, 148u8), // coral
        (196u8, 148u8, 255u8), // lavender
        (255u8, 176u8, 72u8),  // orange
    ];
    let count = 36usize;
    for i in 0..count {
        let fi = i as f32;
        let angle = (fi / count as f32) * std::f32::consts::TAU
            + ((i * 7) % 5) as f32 * 0.11;
        let speed_scale = 0.48 + ((i * 13) % 10) as f32 * 0.065;
        let r = max_radius * speed_scale * ease;
        let gravity = t * t * view_size.y as f32 * 0.06;
        let px = (cx + angle.cos() * r).round() as i32;
        let py = (cy + angle.sin() * r + gravity).round() as i32;
        let size_px = (12.0 + ((i * 5) % 4) as f32 * 5.0) * (1.0 - t * 0.45);
        let half = (size_px * 0.5).max(3.0).round() as i32;
        let (cr, cg, cb) = palette[i % palette.len()];
        let color = rgba8 {
            r: cr,
            g: cg,
            b: cb,
            a: alpha,
        };
        if i % 3 == 0 {
            // Soft diamond sparkle
            fill_rounded_rect(target, px - half, py - 2, px + half, py + 2, 2, color);
            fill_rounded_rect(target, px - 2, py - half, px + 2, py + half, 2, color);
        } else {
            fill_rounded_rect(
                target,
                px - half,
                py - half,
                px + half,
                py + half,
                half,
                color,
            );
        }
    }
}

fn fill_rect(target: &mut OverlaySurface, x0: i32, y0: i32, x1: i32, y1: i32, color: rgba8) {
    if x1 <= x0 || y1 <= y0 || color.a == 0 {
        return;
    }
    target.commands.push(OverlayCommand::RoundedRect {
        rect: [x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32],
        radius: 0.0,
        color: rgba8_to_linear(color),
        clip: target.full_clip(),
    });
}

/// Renders a crisp anti-aliased Material-style microphone icon using a 24x24 unit grid.
fn draw_mic_icon_raw(target: &mut Image<&mut [rgba8]>, cx: i32, cy: i32, r: i32) {
    let fg = [255.0f32, 255.0, 255.0];
    let s = (r as f32) * 0.055; // maps 24x24 Material icon box nicely inside button
    let w = target.size.x as i32;
    let h = target.size.y as i32;
    let x0 = (cx - r).clamp(0, w);
    let x1 = (cx + r).clamp(0, w);
    let y0 = (cy - r).clamp(0, h);
    let y1 = (cy + r).clamp(0, h);
    let stride = target.stride as usize;

    let blend = |dst: &mut rgba8, alpha: f32| {
        if alpha <= 0.0 {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        let dst_a = dst.a as f32 / 255.0;
        let out_a = a + dst_a * inv;
        if out_a > 0.0 {
            dst.r = ((fg[0] * a + dst.r as f32 * dst_a * inv) / out_a) as u8;
            dst.g = ((fg[1] * a + dst.g as f32 * dst_a * inv) / out_a) as u8;
            dst.b = ((fg[2] * a + dst.b as f32 * dst_a * inv) / out_a) as u8;
            dst.a = (out_a * 255.0) as u8;
        }
    };

    for y in y0..y1 {
        let py = (y - cy) as f32 / s; // in roughly [-12, 12]
        let row = (y as usize) * stride;
        for x in x0..x1 {
            let px = (x - cx) as f32 / s;
            let apx = px.abs();

            // 1. Capsule body: centered at (0, -2.5), half-width 2.7, half-height 5.5 -> SDF
            let cap_y = (py + 2.5).clamp(-3.0, 3.0);
            let d_capsule = (apx * apx + (py + 2.5 - cap_y).powi(2)).sqrt() - 2.6;

            // 2. U-shaped cradle arc: radius 5.3, centered at (0, -0.5), py >= -0.5, stroke 1.7
            let arc_cy = -0.5;
            let d_arc = if py >= arc_cy {
                ((apx * apx + (py - arc_cy).powi(2)).sqrt() - 5.2).abs() - 0.85
            } else {
                let dy = py - arc_cy;
                ((apx - 5.2).powi(2) + dy * dy).sqrt() - 0.85
            };

            // 3. Vertical stem: x in [-0.85, 0.85], y in [4.7, 8.2]
            let stem_y = py.clamp(4.7, 8.2);
            let d_stem = (apx * apx + (py - stem_y).powi(2)).sqrt() - 0.85;

            // 4. Rounded base bar: y = 8.4, half-width 3.6, stroke 1.7
            let base_x = apx.min(3.5);
            let d_base = ((apx - base_x).powi(2) + (py - 8.4).powi(2)).sqrt() - 0.85;

            let d = d_capsule.min(d_arc).min(d_stem).min(d_base);
            let cov = (0.5 - d * s).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend(&mut target.data[row + x as usize], cov);
            }
        }
    }
}

/// Signed distance to an axis-aligned 4-point sparkle centered at `(0, 0)`
/// with tip radius `outer_radius` and inner diagonal waist `inner_ratio * outer_radius`.
fn four_point_star_sdf(px: f32, py: f32, outer_radius: f32, inner_ratio: f32) -> f32 {
    let mut x = px.abs();
    let mut y = py.abs();
    if y > x {
        std::mem::swap(&mut x, &mut y);
    }
    let ax = outer_radius;
    let ay = 0.0f32;
    let bx = outer_radius * inner_ratio;
    let by = outer_radius * inner_ratio;

    let ex = bx - ax;
    let ey = by - ay;
    let wx = x - ax;
    let wy = y - ay;
    let t = ((wx * ex + wy * ey) / (ex * ex + ey * ey)).clamp(0.0, 1.0);
    let dx = wx - ex * t;
    let dy = wy - ey * t;
    let distance = (dx * dx + dy * dy).sqrt();
    // Cross product sign: positive inside the star (negate distance), negative outside.
    let cross = ex * wy - ey * wx;
    if cross >= 0.0 {
        -distance
    } else {
        distance
    }
}

/// Renders a crisp anti-aliased cluster of three 4-point sparkles using a 24x24 unit grid.
fn draw_sparkles_icon_raw(target: &mut Image<&mut [rgba8]>, cx: i32, cy: i32, r: i32) {
    let fg = [255.0f32, 255.0, 255.0];
    let s = (r as f32) * 0.068;
    let w = target.size.x as i32;
    let h = target.size.y as i32;
    let pad = (r as f32 * 1.4) as i32;
    let x0 = (cx - pad).clamp(0, w);
    let x1 = (cx + pad).clamp(0, w);
    let y0 = (cy - pad).clamp(0, h);
    let y1 = (cy + pad).clamp(0, h);
    let stride = target.stride as usize;

    let blend = |dst: &mut rgba8, alpha: f32| {
        if alpha <= 0.0 {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        let dst_a = dst.a as f32 / 255.0;
        let out_a = a + dst_a * inv;
        if out_a > 0.0 {
            dst.r = ((fg[0] * a + dst.r as f32 * dst_a * inv) / out_a) as u8;
            dst.g = ((fg[1] * a + dst.g as f32 * dst_a * inv) / out_a) as u8;
            dst.b = ((fg[2] * a + dst.b as f32 * dst_a * inv) / out_a) as u8;
            dst.a = (out_a * 255.0) as u8;
        }
    };

    for y in y0..y1 {
        let py = (y - cy) as f32 / s;
        let row = (y as usize) * stride;
        for x in x0..x1 {
            let px = (x - cx) as f32 / s;
            let main_star = four_point_star_sdf(px + 2.2, py - 0.5, 8.2, 0.24);
            let top_star = four_point_star_sdf(px - 6.8, py + 5.2, 4.3, 0.25);
            let bottom_star = four_point_star_sdf(px - 7.8, py - 6.2, 3.0, 0.26);
            let d = main_star.min(top_star).min(bottom_star);
            let cov = (0.5 - d * s).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend(&mut target.data[row + x as usize], cov);
            }
        }
    }
}

fn fill_rounded_rect(
    target: &mut OverlaySurface,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    color: rgba8,
) {
    if x1 <= x0 || y1 <= y0 || color.a == 0 {
        return;
    }
    target.commands.push(OverlayCommand::RoundedRect {
        rect: [x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32],
        radius: radius.max(0) as f32,
        color: rgba8_to_linear(color),
        clip: target.full_clip(),
    });
}

fn draw_key_icon(target: &mut OverlaySurface, cx: i32, cy: i32, r: i32, color: rgba8) {
    let pad = r + 4;
    target.commands.push(OverlayCommand::Sprite {
        key: SpriteKey::Key {
            radius: r,
            color: [color.r, color.g, color.b, color.a],
        },
        rect: [
            (cx - pad) as f32,
            (cy - pad) as f32,
            (pad * 2) as f32,
            (pad * 2) as f32,
        ],
        clip: target.full_clip(),
    });
}

fn draw_cog_icon(target: &mut OverlaySurface, cx: i32, cy: i32, outer_r: f32, color: rgba8) {
    let pad = outer_r.ceil() as i32 + 4;
    target.commands.push(OverlayCommand::Sprite {
        key: SpriteKey::Cog {
            radius_bits: outer_r.to_bits(),
            color: [color.r, color.g, color.b, color.a],
        },
        rect: [
            (cx - pad) as f32,
            (cy - pad) as f32,
            (pad * 2) as f32,
            (pad * 2) as f32,
        ],
        clip: target.full_clip(),
    });
}

fn draw_mic_icon(target: &mut OverlaySurface, cx: i32, cy: i32, r: i32) {
    let pad = r + 4;
    target.commands.push(OverlayCommand::Sprite {
        key: SpriteKey::Mic { radius: r },
        rect: [
            (cx - pad) as f32,
            (cy - pad) as f32,
            (pad * 2) as f32,
            (pad * 2) as f32,
        ],
        clip: target.full_clip(),
    });
}

fn draw_sparkles_icon(target: &mut OverlaySurface, cx: i32, cy: i32, r: i32) {
    let pad = r + 4;
    target.commands.push(OverlayCommand::Sprite {
        key: SpriteKey::Sparkles { radius: r },
        rect: [
            (cx - pad) as f32,
            (cy - pad) as f32,
            (pad * 2) as f32,
            (pad * 2) as f32,
        ],
        clip: target.full_clip(),
    });
}

fn draw_retry_icon(target: &mut OverlaySurface, cx: i32, cy: i32, r: i32, color: rgba8) {
    let pad = r + 8;
    target.commands.push(OverlayCommand::Sprite {
        key: SpriteKey::Retry {
            radius: r,
            color: [color.r, color.g, color.b, color.a],
        },
        rect: [
            (cx - pad) as f32,
            (cy - pad) as f32,
            (pad * 2) as f32,
            (pad * 2) as f32,
        ],
        clip: target.full_clip(),
    });
}

fn draw_lightning_icon(target: &mut OverlaySurface, cx: i32, cy: i32, r: i32, color: rgba8) {
    let pad = r + 6;
    target.commands.push(OverlayCommand::Sprite {
        key: SpriteKey::Lightning {
            radius: r,
            color: [color.r, color.g, color.b, color.a],
        },
        rect: [
            (cx - pad) as f32,
            (cy - pad) as f32,
            (pad * 2) as f32,
            (pad * 2) as f32,
        ],
        clip: target.full_clip(),
    });
}

fn draw_line_raw(
    target: &mut Image<&mut [rgba8]>,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    thickness: f32,
    color: rgba8,
) {
    let w = target.size.x as i32;
    let h = target.size.y as i32;
    let half = (thickness * 0.5).max(0.5);
    let pad = half.ceil() as i32 + 1;
    let min_x = x0.min(x1).saturating_sub(pad).max(0);
    let max_x = x0.max(x1).saturating_add(pad).min(w - 1);
    let min_y = y0.min(y1).saturating_sub(pad).max(0);
    let max_y = y0.max(y1).saturating_add(pad).min(h - 1);
    let dx = (x1 - x0) as f32;
    let dy = (y1 - y0) as f32;
    let len_sq = dx * dx + dy * dy;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let dist = if len_sq <= 1e-4 {
                ((x - x0) as f32).hypot((y - y0) as f32)
            } else {
                let t = (((x - x0) as f32 * dx + (y - y0) as f32 * dy) / len_sq).clamp(0.0, 1.0);
                let px = x0 as f32 + t * dx;
                let py = y0 as f32 + t * dy;
                (x as f32 - px).hypot(y as f32 - py)
            };
            let coverage = (half + 0.7 - dist).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                continue;
            }
            let src_a = (color.a as f32 / 255.0) * coverage;
            let dst = target[xy { x: x as u32, y: y as u32 }];
            let dst_a = dst.a as f32 / 255.0;
            let out_a = src_a + dst_a * (1.0 - src_a);
            if out_a <= 1e-4 {
                continue;
            }
            let blend = |s: u8, d: u8| -> u8 {
                (((s as f32 * src_a) + (d as f32 * dst_a * (1.0 - src_a))) / out_a)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            target[xy { x: x as u32, y: y as u32 }] = rgba8 {
                r: blend(color.r, dst.r),
                g: blend(color.g, dst.g),
                b: blend(color.b, dst.b),
                a: (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
            };
        }
    }
}

fn draw_retry_icon_raw(target: &mut Image<&mut [rgba8]>, cx: i32, cy: i32, r: i32, color: rgba8) {
    let rf = r as f32;
    let stroke = (rf * 0.22).clamp(2.5, 6.0);
    // Open clockwise arc from -40° to 260° (300° sweep), leaving a clean gap at the top-right.
    let start_angle = -0.698_131_7_f32;
    let sweep = 5.235_987_7_f32;
    let segments = 32;
    let mut prev: Option<(i32, i32)> = None;
    for i in 0..=segments {
        let angle = start_angle + (i as f32 / segments as f32) * sweep;
        let px = (cx as f32 + angle.cos() * rf).round() as i32;
        let py = (cy as f32 + angle.sin() * rf).round() as i32;
        if let Some((x0, y0)) = prev {
            draw_line_raw(target, x0, y0, px, py, stroke, color);
        }
        prev = Some((px, py));
    }
    // Tangent arrowhead at the start of the arc pointing counter-clockwise into the gap.
    let tip_angle = start_angle;
    let tx = cx as f32 + tip_angle.cos() * rf;
    let ty = cy as f32 + tip_angle.sin() * rf;
    let tan_x = tip_angle.sin();
    let tan_y = -tip_angle.cos();
    let rad_x = tip_angle.cos();
    let rad_y = tip_angle.sin();
    let wing = rf * 0.52;
    let back_x = tx - tan_x * wing;
    let back_y = ty - tan_y * wing;
    draw_line_raw(
        target,
        tx.round() as i32,
        ty.round() as i32,
        (back_x + rad_x * (wing * 0.55)).round() as i32,
        (back_y + rad_y * (wing * 0.55)).round() as i32,
        stroke,
        color,
    );
    draw_line_raw(
        target,
        tx.round() as i32,
        ty.round() as i32,
        (back_x - rad_x * (wing * 0.55)).round() as i32,
        (back_y - rad_y * (wing * 0.55)).round() as i32,
        stroke,
        color,
    );
}

fn draw_lightning_icon_raw(
    target: &mut Image<&mut [rgba8]>,
    cx: i32,
    cy: i32,
    r: i32,
    color: rgba8,
) {
    let rf = r as f32;
    let stroke = (rf * 0.22).clamp(2.5, 5.5);
    let top = (cx as f32 + rf * 0.18, cy as f32 - rf * 0.92);
    let mid_l = (cx as f32 - rf * 0.42, cy as f32 + rf * 0.04);
    let mid_r = (cx as f32 + rf * 0.14, cy as f32 + rf * 0.04);
    let bot = (cx as f32 - rf * 0.22, cy as f32 + rf * 0.92);
    draw_line_raw(
        target,
        top.0.round() as i32,
        top.1.round() as i32,
        mid_l.0.round() as i32,
        mid_l.1.round() as i32,
        stroke,
        color,
    );
    draw_line_raw(
        target,
        mid_l.0.round() as i32,
        mid_l.1.round() as i32,
        mid_r.0.round() as i32,
        mid_r.1.round() as i32,
        stroke,
        color,
    );
    draw_line_raw(
        target,
        mid_r.0.round() as i32,
        mid_r.1.round() as i32,
        bot.0.round() as i32,
        bot.1.round() as i32,
        stroke,
        color,
    );
}

fn rasterize_icon_sprite(key: SpriteKey) -> Image<Box<[rgba8]>> {
    let transparent = rgba8 {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    match key {
        SpriteKey::Key { radius, color } => {
            let pad = radius + 4;
            let dim = (pad * 2).max(1) as u32;
            let mut img = Image::fill(xy { x: dim, y: dim }, transparent);
            draw_key_icon_raw(
                &mut img.as_mut(),
                pad,
                pad,
                radius,
                rgba8 {
                    r: color[0],
                    g: color[1],
                    b: color[2],
                    a: color[3],
                },
            );
            img
        }
        SpriteKey::Cog { radius_bits, color } => {
            let outer_r = f32::from_bits(radius_bits);
            let pad = outer_r.ceil() as i32 + 4;
            let dim = (pad * 2).max(1) as u32;
            let mut img = Image::fill(xy { x: dim, y: dim }, transparent);
            draw_cog_icon_raw(
                &mut img.as_mut(),
                pad,
                pad,
                outer_r,
                rgba8 {
                    r: color[0],
                    g: color[1],
                    b: color[2],
                    a: color[3],
                },
            );
            img
        }
        SpriteKey::Mic { radius } => {
            let pad = radius + 4;
            let dim = (pad * 2).max(1) as u32;
            let mut img = Image::fill(xy { x: dim, y: dim }, transparent);
            draw_mic_icon_raw(&mut img.as_mut(), pad, pad, radius);
            img
        }
        SpriteKey::Sparkles { radius } => {
            let pad = radius + 4;
            let dim = (pad * 2).max(1) as u32;
            let mut img = Image::fill(xy { x: dim, y: dim }, transparent);
            draw_sparkles_icon_raw(&mut img.as_mut(), pad, pad, radius);
            img
        }
        SpriteKey::Retry { radius, color } => {
            let pad = radius + 8;
            let dim = (pad * 2).max(1) as u32;
            let mut img = Image::fill(xy { x: dim, y: dim }, transparent);
            draw_retry_icon_raw(
                &mut img.as_mut(),
                pad,
                pad,
                radius,
                rgba8 {
                    r: color[0],
                    g: color[1],
                    b: color[2],
                    a: color[3],
                },
            );
            img
        }
        SpriteKey::Lightning { radius, color } => {
            let pad = radius + 6;
            let dim = (pad * 2).max(1) as u32;
            let mut img = Image::fill(xy { x: dim, y: dim }, transparent);
            draw_lightning_icon_raw(
                &mut img.as_mut(),
                pad,
                pad,
                radius,
                rgba8 {
                    r: color[0],
                    g: color[1],
                    b: color[2],
                    a: color[3],
                },
            );
            img
        }
        SpriteKey::ViewModeSphere { radius, mode } => {
            let pad = radius + 2;
            let dim = (pad * 2).max(1) as u32;
            let mut img = Image::fill(xy { x: dim, y: dim }, transparent);
            let r_f = radius as f32;
            for y in 0..dim as i32 {
                let dy = (y - pad) as f32 / r_f;
                for x in 0..dim as i32 {
                    let dx = (x - pad) as f32 / r_f;
                    let dist_sq = dx * dx + dy * dy;
                    if dist_sq > 1.0 {
                        continue;
                    }
                    let dz = (1.0 - dist_sq).sqrt();
                    let color = match mode {
                        0 => {
                            let diffuse = ((-0.45 * dx) + (-0.55 * dy) + (0.7 * dz)).clamp(0.15, 1.0);
                            let spec = ((-0.35 * dx) + (-0.45 * dy) + (0.82 * dz)).max(0.0).powf(16.0);
                            rgba8 {
                                r: (diffuse * 195.0 + spec * 60.0).clamp(0.0, 255.0) as u8,
                                g: (diffuse * 215.0 + spec * 40.0).clamp(0.0, 255.0) as u8,
                                b: (diffuse * 245.0 + spec * 10.0).clamp(0.0, 255.0) as u8,
                                a: 255,
                            }
                        }
                        1 => {
                            let diffuse = ((-0.45 * dx) + (-0.55 * dy) + (0.7 * dz)).clamp(0.28, 1.0);
                            let shade = (diffuse * 215.0) as u8;
                            rgba8 {
                                r: shade,
                                g: shade,
                                b: shade.saturating_sub(8),
                                a: 255,
                            }
                        }
                        2 => rgba8 {
                            r: 86,
                            g: 196,
                            b: 146,
                            a: 255,
                        },
                        3 => rgba8 {
                            r: ((dx * 0.5 + 0.5) * 255.0) as u8,
                            g: ((-dy * 0.5 + 0.5) * 255.0) as u8,
                            b: ((dz * 0.5 + 0.5) * 255.0) as u8,
                            a: 255,
                        },
                        4 => {
                            let gx = ((dx + 1.0) * 3.0).floor() as i32;
                            let gy = ((dy + 1.0) * 3.0).floor() as i32;
                            if (gx + gy) % 2 == 0 {
                                rgba8 {
                                    r: 235,
                                    g: 242,
                                    b: 250,
                                    a: 255,
                                }
                            } else {
                                rgba8 {
                                    r: 56,
                                    g: 86,
                                    b: 132,
                                    a: 255,
                                }
                            }
                        }
                        _ => rgba8 {
                            r: 210,
                            g: 220,
                            b: 235,
                            a: 255,
                        },
                    };
                    img.data[(y as u32 * img.stride + x as u32) as usize] = color;
                }
            }
            img
        }
    }
}

fn emit_overlay_commands(
    context: &Context,
    canvas: &mut Canvas,
    commands: &[OverlayCommand],
    thumbnail_slots: &HashMap<String, (u32, u32, u32)>,
    sprite_slots: &HashMap<SpriteKey, u32>,
    view_size: size,
    offset_x: f32,
) -> UiResult {
    for cmd in commands {
        match cmd {
            OverlayCommand::RoundedRect {
                rect,
                radius,
                color,
                clip,
            } => {
                canvas.push_rounded_rect(
                    [rect[0] + offset_x, rect[1], rect[2], rect[3]],
                    *radius,
                    *color,
                    0.0,
                    [0.0; 4],
                    [clip[0] + offset_x, clip[1], clip[2] + offset_x, clip[3]],
                );
            }
            OverlayCommand::Line {
                start,
                end,
                thickness,
                color,
                clip,
            } => {
                canvas.push_line(
                    [start[0] + offset_x, start[1]],
                    [end[0] + offset_x, end[1]],
                    *thickness,
                    *color,
                    [clip[0] + offset_x, clip[1], clip[2] + offset_x, clip[3]],
                );
            }
            OverlayCommand::Thumbnail { name, rect, clip } => {
                if let Some(&(slot, src_w, src_h)) = thumbnail_slots.get(name)
                    && src_w > 0
                    && src_h > 0
                {
                    let scale = (rect[2] / src_w as f32).min(rect[3] / src_h as f32);
                    let draw_w = src_w as f32 * scale;
                    let draw_h = src_h as f32 * scale;
                    let draw_x = rect[0] + (rect[2] - draw_w) * 0.5 + offset_x;
                    let draw_y = rect[1] + (rect[3] - draw_h) * 0.5;
                    canvas.push_image(
                        slot,
                        [draw_x, draw_y, draw_w, draw_h],
                        [0.0, 0.0, 1.0, 1.0],
                        [1.0, 1.0, 1.0, 1.0],
                        [clip[0] + offset_x, clip[1], clip[2] + offset_x, clip[3]],
                    );
                }
            }
            OverlayCommand::Sprite { key, rect, clip } => {
                if let Some(&slot) = sprite_slots.get(key) {
                    canvas.push_image(
                        slot,
                        [rect[0] + offset_x, rect[1], rect[2], rect[3]],
                        [0.0, 0.0, 1.0, 1.0],
                        [1.0, 1.0, 1.0, 1.0],
                        [clip[0] + offset_x, clip[1], clip[2] + offset_x, clip[3]],
                    );
                }
            }
            OverlayCommand::Text(item) => {
                let view = View {
                    font: text::default_font(),
                    color: item.color,
                    data: Borrowed {
                        text: item.text.as_str(),
                        style: &item.style,
                    },
                    size: None,
                };
                let scale_f = item.scale.num as f32 / item.scale.div.max(1) as f32;
                let offset = xy {
                    x: ((item.offset_px[0] + offset_x) / scale_f).round() as i32,
                    y: (item.offset_px[1] / scale_f).round() as i32,
                };
                canvas.push_text(
                    context,
                    &view,
                    view_size,
                    item.scale,
                    offset,
                    [
                        item.clip_rect[0] + offset_x,
                        item.clip_rect[1],
                        item.clip_rect[2] + offset_x,
                        item.clip_rect[3],
                    ],
                )?;
            }
        }
    }
    Ok(())
}
