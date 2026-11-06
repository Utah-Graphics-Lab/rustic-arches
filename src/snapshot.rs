//! "Export as…" for charts and heatmaps: a right-click menu that saves the widget's area, as a PNG screenshot
//! or (see [`crate::svg`]) as SVG.

use std::path::{Path, PathBuf};

use eframe::egui::{self, ColorImage, Context, Id, LayerId, Rect, Response, Sense, Ui, UserData, ViewportCommand};

/// An area of the window to save, asked for this frame. The app shows the file dialog after the menu closes.
#[derive(Clone)]
pub struct Request {
    pub rect: Rect,
    /// For the default file name, e.g. "Hit rate".
    pub name: String,
    /// Where the widget was painted, for an SVG of it.
    pub layer: LayerId,
}

/// Sent with the screenshot command and handed back with the image.
struct Target {
    path: PathBuf,
    rect: Rect,
}

fn request_id() -> Id {
    Id::new("png-request")
}

/// Adds "Export as…" (PNG or SVG) to `response`'s right-click menu, saving `rect` (clipped to what is on screen).
pub fn menu(ui: &Ui, response: &Response, rect: Rect, name: &str) {
    let rect = rect.intersect(ui.clip_rect());
    let layer = ui.layer_id();
    // hover-only widgets do not see right clicks
    let response = response.interact(Sense::click());
    response.context_menu(|ui| {
        if ui.button("Export as…").on_hover_text("Save as PNG or SVG").clicked() {
            ui.ctx().data_mut(|d| d.insert_temp(request_id(), Request { rect, name: name.to_owned(), layer }));
            ui.close();
        }
    });
}

/// The request made this frame, if any.
pub fn take_request(ctx: &Context) -> Option<Request> {
    ctx.data_mut(|d| {
        let request = d.get_temp::<Request>(request_id());
        d.remove::<Request>(request_id());
        request
    })
}

/// Saves `rect` of the next frame to `path`; `receive` writes the file when the screenshot arrives.
pub fn capture(ctx: &Context, path: PathBuf, rect: Rect) {
    ctx.send_viewport_cmd(ViewportCommand::Screenshot(UserData::new(Target { path, rect })));
    ctx.request_repaint();
}

/// Writes the screenshots that arrived this frame. One result per file: its path, or what went wrong.
pub fn receive(ctx: &Context) -> Vec<Result<PathBuf, String>> {
    let ppp = ctx.pixels_per_point();
    ctx.input(|i| {
        i.raw
            .events
            .iter()
            .filter_map(|event| {
                let egui::Event::Screenshot { user_data, image, .. } = event else { return None };
                let target = user_data.data.as_ref()?.downcast_ref::<Target>()?;
                let bounds = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(image.width() as f32, image.height() as f32) / ppp);
                let rect = target.rect.intersect(bounds);
                if !rect.is_positive() {
                    return Some(Err(format!("could not save {}: none of it was on screen", target.path.display())));
                }
                Some(save_png(&target.path, &image.region(&rect, Some(ppp))).map(|()| target.path.clone()))
            })
            .collect()
    })
}

pub fn save_png(path: &Path, image: &ColorImage) -> Result<(), String> {
    let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
    let [w, h] = image.size;
    image::save_buffer_with_format(path, &rgba, w as u32, h as u32, image::ColorType::Rgba8, image::ImageFormat::Png)
        .map_err(|e| format!("could not save {}: {e}", path.display()))
}

/// e.g. "trax-sponza-1024x1024-hit-rate.png" for a chart titled "Hit rate".
pub fn file_name(stem: &str, name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    format!("{stem}-{}.png", slug.trim_matches('-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_files_after_the_widget() {
        assert_eq!(file_name("trax-sponza", "L2$ · hit rate"), "trax-sponza-l2-hit-rate.png");
        assert_eq!(file_name("run", "Instructions per cycle (chip)"), "run-instructions-per-cycle-chip.png");
    }
}
