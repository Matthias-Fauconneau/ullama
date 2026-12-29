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
    dirty: bool,
    cached_image: Option<Image<Box<[rgba8]>>>,
    gpu_pass: Option<OverlayPass>,
    line_height_px: i32,
    handle_width: i32,
    prompt_rect: [i32; 4], // [x0, y0, x1, y1] in panel coordinates
}

impl CodeOverlay {
    pub fn new(source: String, spans: Vec<HighlightSpan>) -> Self {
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
            dirty: true,
            cached_image: None,
            gpu_pass: None,
            line_height_px: 28,
            handle_width: 48,
            prompt_rect: [0, 0, 0, 0],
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
    ) -> UiResult {
        let need_rebuild = self.dirty
            || self.cached_image.is_none()
            || self.cached_size != view_size
            || self.cached_scroll_y != scroll_y
            || self.cached_status != status
            || self.cached_prompt != prompt
            || self.cached_has_key != has_key
            || self.cached_prompt_focused != prompt_focused;

        if need_rebuild {
            self.rebuild_image(view_size, scroll_y, status, prompt, has_key, prompt_focused);
            if self.gpu_pass.is_none() {
                self.gpu_pass = Some(OverlayPass::new(context)?);
            }
            if let (Some(pass), Some(img)) = (self.gpu_pass.as_mut(), self.cached_image.as_ref()) {
                pass.upload(context, commands, img.as_ref())?;
            }
            self.dirty = false;
        }

        let offset_x = self.panel_offset_x(view_size, open_progress);
        if let Some(pass) = self.gpu_pass.as_mut() {
            pass.draw(context, commands, target, offset_x)?;
        }
        Ok(())
    }

    fn rebuild_image(
        &mut self,
        view_size: size,
        scroll_y: i32,
        status: &str,
        prompt: &str,
        has_key: bool,
        prompt_focused: bool,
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
        let top_inset = (view_size.y as i32 / 14).clamp(64, 96);
        let bottom_inset = (view_size.y as i32 / 10).clamp(112, 180);
        let text_left = handle_w + 28;

        let mut img = Image::fill(
            view_size,
            rgba8 {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
        );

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

        // Bottom prompt bar / Material 3 pill button comfortably above Android's navigation bar.
        let bar_h = (target_pixel_height as i32 * 2 + 24).clamp(76, 108);
        let py1 = view_size.y as i32 - bottom_inset;
        let py0 = (py1 - bar_h).max(top_inset);
        let radius = bar_h / 2;

        if !has_key {
            let display_text = "Connect OpenRouter";
            let approx_char_w = (target_pixel_height as i32 * 3) / 5;
            let text_w = display_text.len() as i32 * approx_char_w;
            let pill_w = (text_w + 88).min(view_size.x as i32 - text_left - 28);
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
            // Primary Material pill button.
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
            let mut prompt_view = text::text(display_text);
            prompt_view.paint(
                img.as_mut(),
                view_size,
                scale,
                xy {
                    x: (px0 + (pill_w - text_w) / 2) / scale,
                    y: (py0 + (bar_h - line_height_px) / 2) / scale,
                },
            );
        } else {
            let px0 = text_left;
            let px1 = (view_size.x as i32 - 28).max(px0 + 1);
            self.prompt_rect = [px0, py0, px1, py1];

            let bg = if prompt_focused {
                rgba8 {
                    r: 36,
                    g: 50,
                    b: 72,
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
                "Tap to prompt OpenRouter to edit this ulam model...".to_string()
            } else if prompt_focused {
                format!("> {prompt}|")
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
            let mut prompt_view = text::text(&display_text);
            prompt_view.paint(
                img.as_mut(),
                view_size,
                scale,
                xy {
                    x: (px0 + 32) / scale,
                    y: (py0 + (bar_h - line_height_px) / 2) / scale,
                },
            );
        }

        // Optional status line right above the prompt bar.
        if !status.is_empty() {
            let status_h = (target_pixel_height as i32 * 2).clamp(48, 72);
            let sy1 = py0 - 16;
            let sy0 = (sy1 - status_h).max(0);
            let sx1 = (text_left + status.len() as i32 * (target_pixel_height as i32 * 3 / 5) + 32)
                .min(view_size.x as i32 - 28);
            fill_rounded_rect(
                &mut img.as_mut(),
                text_left,
                sy0,
                sx1,
                sy1,
                status_h / 2,
                rgba8 {
                    r: 20,
                    g: 24,
                    b: 32,
                    a: 225,
                },
            );
            let mut label_view = text::text(status);
            label_view.paint(
                img.as_mut(),
                view_size,
                scale,
                xy {
                    x: (text_left + 20) / scale,
                    y: (sy0 + (status_h - line_height_px) / 2) / scale,
                },
            );
        }

        self.cached_size = view_size;
        self.cached_scroll_y = scroll_y;
        self.cached_status = status.to_string();
        self.cached_prompt = prompt.to_string();
        self.cached_has_key = has_key;
        self.cached_prompt_focused = prompt_focused;
        self.cached_image = Some(img);
    }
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
