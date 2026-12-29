use ulam::highlight::HighlightSpan;
use ui::{
    Commands, Context, Image, ImageView, Result as UiResult,
    image::{rgb, rgba8},
    size,
    text::{self, Attribute, Borrowed, FontStyle, OverlayPass, Style, View},
    vector::{num::Ratio, xy},
};

use std::sync::Arc;

fn srgb_to_linear(channel: u8) -> f32 {
    let s = channel as f32 / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

pub struct CodeOverlay {
    source: &'static str,
    style: Vec<Attribute<Style>>,
    line_count: i32,
    cached_size: size,
    cached_scroll_y: i32,
    cached_status: String,
    dirty: bool,
    cached_image: Option<Image<Box<[rgba8]>>>,
    gpu_pass: Option<OverlayPass>,
    line_height_px: i32,
    handle_width: i32,
}

impl CodeOverlay {
    pub fn new(source: &'static str, spans: Vec<HighlightSpan>) -> Self {
        let style = spans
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
            .collect();
        let line_count = source.lines().count() as i32;
        Self {
            source,
            style,
            line_count,
            cached_size: xy { x: 0, y: 0 },
            cached_scroll_y: 0,
            cached_status: String::new(),
            dirty: true,
            cached_image: None,
            gpu_pass: None,
            line_height_px: 28,
            handle_width: 48,
        }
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
        x >= handle_x - hit_pad && x <= handle_x + self.handle_width + hit_pad && y >= tab_y0 && y <= tab_y1
    }

    pub fn panel_offset_x(&self, view_size: size, open_progress: f32) -> f32 {
        let closed_x = (view_size.x as i32 - self.handle_width).max(0) as f32;
        (1.0 - open_progress.clamp(0.0, 1.0)) * closed_x
    }

    pub fn max_scroll_y(&self, view_height: u32) -> i32 {
        let content_height = (self.line_count + 2) * self.line_height_px;
        (content_height - view_height as i32).max(0)
    }

    pub fn paint(
        &mut self,
        context: &Context,
        commands: &mut Commands,
        target: Arc<ImageView>,
        view_size: size,
        open_progress: f32,
        scroll_y: i32,
        status: &str,
    ) -> UiResult {
        let need_rebuild = self.dirty
            || self.cached_image.is_none()
            || self.cached_size != view_size
            || self.cached_scroll_y != scroll_y
            || self.cached_status != status;

        if need_rebuild {
            self.rebuild_image(view_size, scroll_y, status);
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

    fn rebuild_image(&mut self, view_size: size, scroll_y: i32, status: &str) {
        let font = text::default_font();
        let target_pixel_height = (view_size.y / 38).clamp(18, 34);
        let scale = Ratio {
            num: target_pixel_height,
            div: font[0].units_per_em() as u32,
        };
        let line_height_px = scale.iceil(font[0].height() as i32).max(target_pixel_height as i32 + 4);
        self.line_height_px = line_height_px;

        let handle_w = (view_size.x / 72).clamp(32, 56) as i32;
        self.handle_width = handle_w;
        let top_inset = (view_size.y as i32 / 14).clamp(64, 96);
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
        let panel_bg = rgba8 {
            r: 22,
            g: 27,
            b: 34,
            a: 215,
        };
        fill_rect(
            &mut img.as_mut(),
            handle_w,
            0,
            view_size.x as i32,
            view_size.y as i32,
            panel_bg,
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
            text: self.source,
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

        // Optional status line inside the bottom of the panel.
        if !status.is_empty() {
            let status_h = (target_pixel_height as i32 * 2).clamp(48, 80);
            let sy1 = view_size.y as i32 - (view_size.y as i32 / 12).clamp(72, 112);
            let sy0 = (sy1 - status_h).max(0);
            let sx1 = (text_left + status.len() as i32 * (target_pixel_height as i32 * 3 / 5) + 28)
                .min(view_size.x as i32 - 24);
            fill_rect(
                &mut img.as_mut(),
                text_left,
                sy0,
                sx1,
                sy1,
                rgba8 {
                    r: 20,
                    g: 24,
                    b: 32,
                    a: 220,
                },
            );
            let mut label_view = text::text(status);
            label_view.paint(
                img.as_mut(),
                view_size,
                scale,
                xy {
                    x: (text_left + 14) / scale,
                    y: (sy0 + (sy1 - sy0 - line_height_px) / 2) / scale,
                },
            );
        }

        self.cached_size = view_size;
        self.cached_scroll_y = scroll_y;
        self.cached_status = status.to_string();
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
