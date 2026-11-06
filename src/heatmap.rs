//! Heatmap drawing: a cell grid for the chip snapshot and a texture-backed timeline.

use std::ops::RangeInclusive;

/// Outline of marked cells (outliers).
pub const MARKED: Color32 = Color32::from_rgb(255, 70, 200);

use eframe::egui::{self, Color32, ColorImage, Rect, Response, Sense, Stroke, TextureHandle, TextureOptions, Ui, pos2, vec2};

/// Sequential blue ramp, darkest first (steps 700 → 100 of the reference palette).
const RAMP: [Color32; 13] = [
    Color32::from_rgb(0x0d, 0x36, 0x6b),
    Color32::from_rgb(0x10, 0x42, 0x81),
    Color32::from_rgb(0x18, 0x4f, 0x95),
    Color32::from_rgb(0x1c, 0x5c, 0xab),
    Color32::from_rgb(0x25, 0x6a, 0xbf),
    Color32::from_rgb(0x2a, 0x78, 0xd6),
    Color32::from_rgb(0x39, 0x87, 0xe5),
    Color32::from_rgb(0x55, 0x98, 0xe7),
    Color32::from_rgb(0x6d, 0xa7, 0xec),
    Color32::from_rgb(0x86, 0xb6, 0xef),
    Color32::from_rgb(0x9e, 0xc5, 0xf4),
    Color32::from_rgb(0xb7, 0xd3, 0xf6),
    Color32::from_rgb(0xcd, 0xe2, 0xfb),
];

const NO_DATA_DARK: Color32 = Color32::from_rgb(0x38, 0x38, 0x35);
const NO_DATA_LIGHT: Color32 = Color32::from_rgb(0xf0, 0xef, 0xec);

/// Maps a value onto the ramp. Near-zero recedes toward the surface: dark on a dark
/// theme, light on a light one. `None` (undefined, e.g. no accesses) is neutral gray.
pub fn color(value: Option<f32>, (lo, hi): (f32, f32), dark: bool) -> Color32 {
    let Some(value) = value else {
        return if dark { NO_DATA_DARK } else { NO_DATA_LIGHT };
    };
    let mut t = if hi > lo { ((value - lo) / (hi - lo)).clamp(0.0, 1.0) } else { 0.0 };
    if !dark {
        t = 1.0 - t;
    }
    let x = t * (RAMP.len() - 1) as f32;
    let i = (x.floor() as usize).min(RAMP.len() - 2);
    RAMP[i].lerp_to_gamma(RAMP[i + 1], x - i as f32)
}

/// Draws `values` (row-major, `rows × cols`) as square cells. Returns the response and the hovered index.
/// `marked`: cells to outline, such as outliers.
pub fn grid(ui: &mut Ui, rows: usize, cols: usize, values: &[Option<f32>], range: (f32, f32), max_cell: f32, marked: &[usize]) -> (Response, Option<usize>) {
    let dark = ui.visuals().dark_mode;
    let cell = (ui.available_width() / cols.max(1) as f32).min(max_cell).floor().max(2.0);
    // surface gaps separate cells once they are big enough to afford them
    let gap = if cell >= 12.0 { 2.0 } else if cell >= 6.0 { 1.0 } else { 0.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(cols as f32 * cell, rows as f32 * cell), Sense::hover());

    let painter = ui.painter_at(rect);
    for (i, value) in values.iter().enumerate().take(rows * cols) {
        let (r, c) = (i / cols, i % cols);
        let min = rect.min + vec2(c as f32 * cell, r as f32 * cell);
        let corner = if cell >= 12.0 { 2.0 } else { 0.0 };
        painter.rect_filled(Rect::from_min_size(min, vec2(cell - gap, cell - gap)), corner, color(*value, range, dark));
    }

    for &i in marked.iter().filter(|&&i| i < rows * cols) {
        let min = rect.min + vec2((i % cols) as f32 * cell, (i / cols) as f32 * cell);
        painter.rect_stroke(Rect::from_min_size(min, vec2(cell - gap, cell - gap)), 0.0, Stroke::new(1.5, MARKED), egui::StrokeKind::Inside);
    }

    let hovered = response.hover_pos().and_then(|p| {
        let c = ((p.x - rect.min.x) / cell) as usize;
        let r = ((p.y - rect.min.y) / cell) as usize;
        let i = r * cols + c;
        (c < cols && r < rows && i < values.len()).then_some(i)
    });
    if let Some(i) = hovered {
        let min = rect.min + vec2((i % cols) as f32 * cell, (i / cols) as f32 * cell);
        let cell_rect = Rect::from_min_size(min, vec2(cell - gap, cell - gap));
        painter.rect_stroke(cell_rect, 0.0, Stroke::new(1.5, ui.visuals().strong_text_color()), egui::StrokeKind::Outside);
    }
    (response, hovered)
}

/// Units × intervals heatmap. Columns are cached and only new intervals are colored,
/// unless the metric, scale or theme changes.
#[derive(Default)]
pub struct Timeline {
    key: Option<(u64, u32, u32, bool, usize)>,
    columns: Vec<Vec<Color32>>,
    texture: Option<TextureHandle>,
    texture_columns: usize,
}

pub struct TimelineResponse {
    pub response: Response,
    /// `(row, column)` under the pointer.
    pub hovered: Option<(usize, usize)>,
}

impl Timeline {
    /// `column(i)` returns the row values of interval `i`; it is only called for columns not yet cached.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut Ui,
        id: u64,
        rows: usize,
        cols: usize,
        range: (f32, f32),
        marker: Option<RangeInclusive<usize>>,
        mut column: impl FnMut(usize) -> Vec<Option<f32>>,
    ) -> TimelineResponse {
        let dark = ui.visuals().dark_mode;
        let key = (id, range.0.to_bits(), range.1.to_bits(), dark, rows);
        if self.key != Some(key) || self.columns.len() > cols {
            self.key = Some(key);
            self.columns.clear();
            self.texture_columns = 0;
        }
        while self.columns.len() < cols {
            let values = column(self.columns.len());
            self.columns.push((0..rows).map(|r| color(values.get(r).copied().flatten(), range, dark)).collect());
        }

        if self.texture.is_none() || self.texture_columns != cols {
            let mut pixels = vec![Color32::TRANSPARENT; rows * cols];
            for (c, column) in self.columns.iter().enumerate() {
                for (r, &px) in column.iter().enumerate() {
                    pixels[r * cols + c] = px;
                }
            }
            let image = ColorImage::new([cols.max(1), rows.max(1)], pixels);
            let texture = match &mut self.texture {
                Some(texture) => {
                    texture.set(image.clone(), TextureOptions::NEAREST);
                    texture
                }
                None => self.texture.insert(ui.ctx().load_texture("unit-timeline", image.clone(), TextureOptions::NEAREST)),
            };
            // for SVG exports of the timeline
            crate::svg::remember_texture(ui.ctx(), texture.id(), std::sync::Arc::new(image));
            self.texture_columns = cols;
        }

        let row_height = (320.0 / rows.max(1) as f32).clamp(3.0, 16.0);
        let size = vec2(ui.available_width(), rows as f32 * row_height);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        if let Some(texture) = &self.texture {
            painter.image(texture.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }

        let col_width = rect.width() / cols.max(1) as f32;
        let to_cell = |p: egui::Pos2| {
            let c = (((p.x - rect.min.x) / col_width) as usize).min(cols.saturating_sub(1));
            let r = (((p.y - rect.min.y) / row_height) as usize).min(rows.saturating_sub(1));
            (r, c)
        };

        if let Some(cols) = marker {
            let color = ui.visuals().strong_text_color();
            if cols.start() == cols.end() {
                let x = rect.min.x + (*cols.start() as f32 + 0.5) * col_width;
                painter.line_segment([pos2(x, rect.min.y), pos2(x, rect.max.y)], Stroke::new(2.0, color));
            } else {
                let x0 = rect.min.x + *cols.start() as f32 * col_width;
                let x1 = rect.min.x + (*cols.end() + 1) as f32 * col_width;
                let span = Rect::from_x_y_ranges(x0..=x1, rect.y_range());
                // light enough that the heatmap colors under it still read
                painter.rect_filled(span, 0.0, color.gamma_multiply(0.06));
                painter.rect_stroke(span, 0.0, Stroke::new(2.0, color), egui::StrokeKind::Inside);
            }
        }

        let hovered = response.hover_pos().filter(|p| rect.contains(*p)).map(to_cell);
        TimelineResponse { response, hovered }
    }
}

/// Color scale legend: gradient from `lo` to `hi`, plus the no-data swatch.
pub fn legend(ui: &mut Ui, range: (f32, f32), unit: &str) {
    let dark = ui.visuals().dark_mode;
    ui.horizontal(|ui| {
        ui.label(format_value(range.0));
        let (rect, _) = ui.allocate_exact_size(vec2(180.0, 12.0), Sense::hover());
        const STEPS: usize = 60;
        let w = rect.width() / STEPS as f32;
        for i in 0..STEPS {
            let v = range.0 + (range.1 - range.0) * (i as f32 + 0.5) / STEPS as f32;
            let r = Rect::from_min_size(rect.min + vec2(i as f32 * w, 0.0), vec2(w + 0.5, rect.height()));
            ui.painter().rect_filled(r, 0.0, color(Some(v), range, dark));
        }
        ui.label(format!("{} {unit}", format_value(range.1)));
        ui.add_space(16.0);
        let (swatch, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
        ui.painter().rect_filled(swatch, 2.0, color(None, range, dark));
        ui.label("no data");
    });
}

pub fn format_value(v: f32) -> String {
    let a = v.abs();
    if a >= 100.0 {
        format!("{v:.0}")
    } else if a >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramp_ends_and_direction() {
        assert_eq!(color(Some(0.0), (0.0, 1.0), true), RAMP[0]);
        assert_eq!(color(Some(1.0), (0.0, 1.0), true), RAMP[12]);
        assert_eq!(color(Some(0.0), (0.0, 1.0), false), RAMP[12]);
        assert_eq!(color(Some(5.0), (0.0, 1.0), true), RAMP[12], "clamped");
        assert_eq!(color(None, (0.0, 1.0), true), NO_DATA_DARK);
    }
}
