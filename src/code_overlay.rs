use std::sync::Arc;

use ulam::highlight::HighlightSpan;
use ui::{
    Commands, Context, Image, ImageView, Result as UiResult,
    image::{rgb, rgba8},
    size,
    text::{self, Attribute, Borrowed, FontStyle, OverlayPass, Style, View},
    vector::{num::Ratio, xy},
};

fn srgb_to_linear(channel: u8) -> f32 {
    let s = channel as f32 / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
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

pub struct CodeOverlay {
    source: String,
    style: Vec<Attribute<Style>>,
    line_count: i32,
    cached_size: size,
    cached_scroll_y: i32,
    cached_status: String,
    cached_prompt: String,
    cached_has_key: bool,
    cached_prompt_focused: bool,
    cached_ime_height_px: i32,
    dirty: bool,
    cached_image: Option<Image<Box<[rgba8]>>>,
    gpu_pass: Option<OverlayPass>,
    line_height_px: i32,
    handle_width: i32,
    prompt_rect: [i32; 4], // [x0, y0, x1, y1] in panel coordinates
    mic_rect: [i32; 4],    // [x0, y0, x1, y1] in panel coordinates
    camera_rect: [i32; 4], // [x0, y0, x1, y1] in panel coordinates
    new_rect: [i32; 4],    // [x0, y0, x1, y1] in panel coordinates
    status_rect: [i32; 4], // [x0, y0, x1, y1] in panel coordinates
    speech_available: bool,
}

impl CodeOverlay {
    pub fn new(source: String, spans: Vec<HighlightSpan>, speech_available: bool) -> Self {
        let line_count = source.lines().count() as i32;
        Self {
            source,
            style: spans_to_styles(spans),
            line_count,
            cached_size: xy { x: 0, y: 0 },
            cached_scroll_y: 0,
            cached_status: String::new(),
            cached_prompt: String::new(),
            cached_has_key: false,
            cached_prompt_focused: false,
            cached_ime_height_px: 0,
            dirty: true,
            cached_image: None,
            gpu_pass: None,
            line_height_px: 28,
            handle_width: 48,
            prompt_rect: [0, 0, 0, 0],
            mic_rect: [0, 0, 0, 0],
            camera_rect: [0, 0, 0, 0],
            new_rect: [0, 0, 0, 0],
            status_rect: [0, 0, 0, 0],
            speech_available,
        }
    }

    pub fn set_source(&mut self, source: String, spans: Vec<HighlightSpan>) {
        self.line_count = source.lines().count() as i32;
        self.source = source;
        self.style = spans_to_styles(spans);
        self.dirty = true;
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn handle_width(&self) -> i32 {
        self.handle_width
    }

    pub fn is_handle_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
        let handle_x = self.panel_offset_x(view_size, open_progress) as i32;
        let tab_h = (view_size.y as i32 / 5).clamp(160, 360);
        let tab_y0 = (view_size.y as i32 - tab_h) / 2;
        let tab_y1 = tab_y0 + tab_h;
        let hit_pad = 40;
        x >= handle_x - hit_pad
            && x <= handle_x + self.handle_width + hit_pad
            && y >= tab_y0
            && y <= tab_y1
    }

    pub fn is_prompt_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
        let local_x = x - self.panel_offset_x(view_size, open_progress) as i32;
        let pad = 24;
        local_x >= self.prompt_rect[0] - pad
            && local_x <= self.prompt_rect[2] + pad
            && y >= self.prompt_rect[1] - pad
            && y <= self.prompt_rect[3] + pad
    }

    pub fn is_mic_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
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

    pub fn is_new_hit(&self, view_size: size, open_progress: f32, x: i32, y: i32) -> bool {
        if self.new_rect[2] <= self.new_rect[0] {
            return false;
        }
        let local_x = x - self.panel_offset_x(view_size, open_progress) as i32;
        let pad = 20;
        local_x >= self.new_rect[0] - pad
            && local_x <= self.new_rect[2] + pad
            && y >= self.new_rect[1] - pad
            && y <= self.new_rect[3] + pad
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
        let content_height = (self.line_count + 4) * self.line_height_px;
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
        let need_rebuild = self.dirty
            || self.cached_image.is_none()
            || self.cached_size != view_size
            || self.cached_scroll_y != scroll_y
            || self.cached_status != status
            || self.cached_prompt != prompt
            || self.cached_has_key != has_key
            || self.cached_prompt_focused != prompt_focused
            || self.cached_ime_height_px != ime_height_px;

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
            if self.gpu_pass.is_none() {
                self.gpu_pass = Some(OverlayPass::new(context)?);
            }
            if let (Some(pass), Some(img)) = (self.gpu_pass.as_mut(), self.cached_image.as_ref()) {
                pass.upload(context, commands, img.as_ref())?;
            }
            self.dirty = false;
        }

        let expanded_prompt = prompt_focused && has_key;
        let offset_x = if expanded_prompt {
            0.0
        } else {
            self.panel_offset_x(view_size, open_progress)
        };
        if let Some(pass) = self.gpu_pass.as_mut() {
            pass.draw(context, commands, target, offset_x)?;
        }
        Ok(())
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
        let target_pixel_height = (view_size.y / 38).clamp(18, 34);
        let scale = Ratio {
            num: target_pixel_height,
            div: font[0].units_per_em() as u32,
        };
        let line_height_px = scale
            .iceil(font[0].height() as i32)
            .max(target_pixel_height as i32 + 4);
        self.line_height_px = line_height_px;

        let handle_w = (view_size.x / 72).clamp(32, 56) as i32;
        self.handle_width = handle_w;
        let top_inset = (view_size.y as i32 / 18).clamp(96, 192);
        let bottom_inset = (view_size.y as i32 / 10).clamp(112, 180);
        let expanded_prompt = prompt_focused && has_key;
        let text_left = if expanded_prompt { 28 } else { handle_w + 28 };
        let approx_char_w = (target_pixel_height as i32 * 3) / 5;
        let cap_center_fix = scale.iceil(font[0].ascender() as i32) / 2;

        let mut img = Image::fill(
            view_size,
            rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
        );

        let expanded_content_top = top_inset;
        self.status_rect = [0, 0, 0, 0];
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
            self.new_rect = [0, 0, 0, 0];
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
            let mut prompt_view = text::text(&visible);
            prompt_view.paint(
                img.as_mut(),
                view_size,
                scale,
                xy {
                    x: px0 / scale,
                    y: py0 / scale,
                },
            );

            premultiply_alpha(&mut img.as_mut());
            self.cached_size = view_size;
            self.cached_scroll_y = scroll_y;
            self.cached_status = status.to_string();
            self.cached_prompt = prompt.to_string();
            self.cached_has_key = has_key;
            self.cached_prompt_focused = prompt_focused;
            self.cached_ime_height_px = ime_height_px;
            self.cached_image = Some(img);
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
                    a: 215,
                },
            );

            // Subtle left-edge swipe handle/indicator tab attached to the panel.
            let tab_h = (view_size.y as i32 / 5).clamp(160, 360);
            let tab_y0 = (view_size.y as i32 - tab_h) / 2;
            let tab_y1 = tab_y0 + tab_h;
            fill_rect(
                &mut img.as_mut(),
                0,
                tab_y0,
                handle_w,
                tab_y1,
                rgba8 {
                    r: 36,
                    g: 46,
                    b: 60,
                    a: 225,
                },
            );
            let bar_w = (handle_w / 6).max(6);
            let bar_x0 = (handle_w - bar_w) / 2;
            let bar_pad = tab_h / 5;
            fill_rect(
                &mut img.as_mut(),
                bar_x0,
                tab_y0 + bar_pad,
                bar_x0 + bar_w,
                tab_y1 - bar_pad,
                rgba8 {
                    r: 130,
                    g: 175,
                    b: 245,
                    a: 245,
                },
            );

            // Render syntax-highlighted code using ui::text::View.
            let mut view = View::new(Borrowed {
                text: self.source.as_str(),
                style: &self.style,
            });
            view.paint(
                img.as_mut(),
                view_size,
                scale,
                xy {
                    x: text_left / scale,
                    y: (top_inset - scroll_y) / scale,
                },
            );

            // Top-right thumb-sized circular "+" icon button below status bar.
            let new_size = (view_size.x.min(view_size.y) as i32 / 10).clamp(112, 160);
            let new_radius = new_size / 2;
            let nx1 = view_size.x as i32 - 36;
            let nx0 = (nx1 - new_size).max(text_left);
            let ny0 = top_inset;
            let ny1 = ny0 + new_size;
            self.new_rect = [nx0, ny0, nx1, ny1];
            fill_rounded_rect(
                &mut img.as_mut(),
                nx0,
                ny0 + 6,
                nx1,
                ny1 + 6,
                new_radius,
                rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 95,
                },
            );
            fill_rounded_rect(
                &mut img.as_mut(),
                nx0,
                ny0,
                nx1,
                ny1,
                new_radius,
                rgba8 {
                    r: 46,
                    g: 62,
                    b: 84,
                    a: 245,
                },
            );
            let plus_center_x = (nx0 + nx1) / 2;
            let plus_center_y = (ny0 + ny1) / 2;
            let plus_half_len = new_size / 4;
            let plus_half_thick = (new_size / 22).max(5);
            let plus_color = rgba8 {
                r: 235,
                g: 242,
                b: 250,
                a: 255,
            };
            fill_rounded_rect(
                &mut img.as_mut(),
                plus_center_x - plus_half_len,
                plus_center_y - plus_half_thick,
                plus_center_x + plus_half_len,
                plus_center_y + plus_half_thick,
                plus_half_thick,
                plus_color,
            );
            fill_rounded_rect(
                &mut img.as_mut(),
                plus_center_x - plus_half_thick,
                plus_center_y - plus_half_len,
                plus_center_x + plus_half_thick,
                plus_center_y + plus_half_len,
                plus_half_thick,
                plus_color,
            );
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
                let mut prompt_view = text::text(&visible);
                prompt_view.paint(
                    img.as_mut(),
                    view_size,
                    scale,
                    xy {
                        x: (px0 + inner_pad) / scale,
                        y: (py0 + inner_pad) / scale,
                    },
                );
            } else {
                let mut prompt_view = text::text(&display_text);
                prompt_view.paint(
                    img.as_mut(),
                    view_size,
                    scale,
                    xy {
                        x: (px0 + 36) / scale,
                        y: pill_text_y,
                    },
                );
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

        // Optional status line / icon button right above the prompt bar.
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

        premultiply_alpha(&mut img.as_mut());
        self.cached_size = view_size;
        self.cached_scroll_y = scroll_y;
        self.cached_status = status.to_string();
        self.cached_prompt = prompt.to_string();
        self.cached_has_key = has_key;
        self.cached_prompt_focused = prompt_focused;
        self.cached_ime_height_px = ime_height_px;
        self.cached_image = Some(img);
    }
}

/// Draws either a child-friendly, zero-text "hourglass -> key" fallback button for
/// HTTP 429 rate-limit errors, or a compact status pill for other diagnostic messages.
#[allow(clippy::too_many_arguments)]
fn draw_status_pill(
    target: &mut Image<&mut [rgba8]>,
    view_size: size,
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
    let mut label_view = text::text(status);
    label_view.paint(
        target.as_mut(),
        view_size,
        scale,
        xy {
            x: (x0 + 20) / scale,
            y: (y0 + (status_h - line_height_px) / 2) / scale,
        },
    );
    [x0, y0, x1, y1]
}

fn draw_hourglass_icon(target: &mut Image<&mut [rgba8]>, cx: i32, cy: i32, r: i32, color: rgba8) {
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

fn draw_warning_icon(target: &mut Image<&mut [rgba8]>, cx: i32, cy: i32, r: i32, color: rgba8) {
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

fn draw_arrow_right_icon(target: &mut Image<&mut [rgba8]>, cx: i32, cy: i32, r: i32, color: rgba8) {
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

fn draw_key_icon(target: &mut Image<&mut [rgba8]>, cx: i32, cy: i32, r: i32, color: rgba8) {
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
    fill_rounded_rect(target, shaft_x0, cy - half_t, shaft_x1, cy + half_t, half_t, color);
    // Two little teeth pointing down
    let tooth_w = thick.max(2);
    let tooth_h = (r * 2) / 5;
    fill_rect(target, shaft_x1 - tooth_w, cy, shaft_x1, cy + tooth_h, color);
    fill_rect(
        target,
        shaft_x1 - tooth_w * 3,
        cy,
        shaft_x1 - tooth_w * 2,
        cy + (tooth_h * 3) / 4,
        color,
    );
}

fn premultiply_alpha(target: &mut Image<&mut [rgba8]>) {
    for pixel in target.data.iter_mut() {
        let alpha = pixel.a as u16;
        if alpha == 0 {
            pixel.r = 0;
            pixel.g = 0;
            pixel.b = 0;
        } else if alpha < 255 {
            pixel.r = ((pixel.r as u16 * alpha + 127) / 255) as u8;
            pixel.g = ((pixel.g as u16 * alpha + 127) / 255) as u8;
            pixel.b = ((pixel.b as u16 * alpha + 127) / 255) as u8;
        }
    }
}

fn draw_camera_button(
    target: &mut Image<&mut [rgba8]>,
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
    target: &mut Image<&mut [rgba8]>,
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

fn fill_rect(target: &mut Image<&mut [rgba8]>, x0: i32, y0: i32, x1: i32, y1: i32, color: rgba8) {
    let w = target.size.x as i32;
    let h = target.size.y as i32;
    let x0 = x0.clamp(0, w) as usize;
    let x1 = x1.clamp(0, w) as usize;
    let y0 = y0.clamp(0, h) as usize;
    let y1 = y1.clamp(0, h) as usize;
    let stride = target.stride as usize;
    for y in y0..y1 {
        let row = y * stride;
        for x in x0..x1 {
            target.data[row + x] = color;
        }
    }
}

/// Renders a crisp anti-aliased Material-style microphone icon using a 24x24 unit grid.
fn draw_mic_icon(target: &mut Image<&mut [rgba8]>, cx: i32, cy: i32, r: i32) {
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
fn draw_sparkles_icon(target: &mut Image<&mut [rgba8]>, cx: i32, cy: i32, r: i32) {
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
    target: &mut Image<&mut [rgba8]>,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    color: rgba8,
) {
    let w = target.size.x as i32;
    let h = target.size.y as i32;
    let r = radius.min((x1 - x0) / 2).min((y1 - y0) / 2).max(0);
    let r_f = r as f32;
    let stride = target.stride as usize;
    let cy0 = y0.clamp(0, h);
    let cy1 = y1.clamp(0, h);
    let cx0 = x0.clamp(0, w);
    let cx1 = x1.clamp(0, w);
    for y in cy0..cy1 {
        let dy = if y < y0 + r {
            (y0 + r - y) as f32
        } else if y >= y1 - r {
            (y - (y1 - r - 1)) as f32
        } else {
            0.0
        };
        let row = (y as usize) * stride;
        for x in cx0..cx1 {
            let dx = if x < x0 + r {
                (x0 + r - x) as f32
            } else if x >= x1 - r {
                (x - (x1 - r - 1)) as f32
            } else {
                0.0
            };
            let dist = (dx * dx + dy * dy).sqrt();
            let cov = (r_f - dist + 0.5).clamp(0.0, 1.0);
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
