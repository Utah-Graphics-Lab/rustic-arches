//! "Export as… ▸ SVG" for charts and heatmaps: turns the shapes egui painted in an area of one layer into
//! SVG elements, so lines, cells and text stay vector. Textures (the timeline) are embedded as PNG.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Arc;

use eframe::egui::epaint::{
    ClippedShape, ColorMode, CubicBezierShape, PathStroke, QuadraticBezierShape, RectShape, TextShape,
};
use eframe::egui::{Color32, ColorImage, Context, FontFamily, Id, LayerId, Mesh, Pos2, Rect, Shape, Stroke, StrokeKind, TextureId};

type Textures = HashMap<TextureId, Arc<ColorImage>>;

fn textures_id() -> Id {
    Id::new("svg-textures")
}

/// Keeps the pixels of a texture the app painted, so an SVG of it can embed them (the GPU copy cannot be read back).
pub fn remember_texture(ctx: &Context, id: TextureId, image: Arc<ColorImage>) {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Textures>(textures_id()).insert(id, image);
    });
}

/// An SVG of `rect` as painted on `layer` so far this frame.
pub fn render(ctx: &Context, layer: LayerId, rect: Rect) -> String {
    let shapes: Vec<ClippedShape> = ctx.graphics(|g| g.get(layer).map(|list| list.all_entries().cloned().collect()).unwrap_or_default());
    let textures = ctx.data(|d| d.get_temp::<Textures>(textures_id())).unwrap_or_default();
    let mut svg = Svg { body: String::new(), clips: Vec::new(), textures };
    for ClippedShape { clip_rect, shape } in &shapes {
        let clip = clip_rect.intersect(rect);
        let bounds = shape.visual_bounding_rect();
        if !clip.is_positive() || !bounds.intersects(clip) {
            continue;
        }
        if clip.contains_rect(bounds) {
            svg.shape(shape);
        } else {
            let i = svg.clips.iter().position(|&c| c == clip).unwrap_or_else(|| {
                svg.clips.push(clip);
                svg.clips.len() - 1
            });
            let _ = writeln!(svg.body, r#"<g clip-path="url(#clip{i})">"#);
            svg.shape(shape);
            svg.body.push_str("</g>\n");
        }
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="{} {} {} {}">"#,
        n(rect.width()),
        n(rect.height()),
        n(rect.min.x),
        n(rect.min.y),
        n(rect.width()),
        n(rect.height())
    );
    if !svg.clips.is_empty() {
        out.push_str("<defs>\n");
        for (i, c) in svg.clips.iter().enumerate() {
            let _ = writeln!(out, r#"<clipPath id="clip{i}"><rect{}/></clipPath>"#, rect_attrs(*c));
        }
        out.push_str("</defs>\n");
    }
    out.push_str(&svg.body);
    out.push_str("</svg>\n");
    out
}

struct Svg {
    body: String,
    clips: Vec<Rect>,
    textures: Textures,
}

impl Svg {
    fn shape(&mut self, shape: &Shape) {
        let out = &mut self.body;
        match shape {
            Shape::Noop | Shape::Callback(_) => {}
            Shape::Vec(shapes) => shapes.iter().for_each(|s| self.shape(s)),
            Shape::Circle(c) => {
                let _ = writeln!(out, r#"<circle cx="{}" cy="{}" r="{}"{}{}/>"#, n(c.center.x), n(c.center.y), n(c.radius), paint("fill", c.fill), stroke(c.stroke));
            }
            Shape::Ellipse(e) => {
                let _ = writeln!(
                    out,
                    r#"<ellipse cx="{}" cy="{}" rx="{}" ry="{}" transform="rotate({} {} {})"{}{}/>"#,
                    n(e.center.x),
                    n(e.center.y),
                    n(e.radius.x),
                    n(e.radius.y),
                    n(e.angle.to_degrees()),
                    n(e.center.x),
                    n(e.center.y),
                    paint("fill", e.fill),
                    stroke(e.stroke)
                );
            }
            Shape::LineSegment { points: [a, b], stroke: s } => {
                if !s.is_empty() {
                    let _ = writeln!(out, r#"<line x1="{}" y1="{}" x2="{}" y2="{}"{}/>"#, n(a.x), n(a.y), n(b.x), n(b.y), stroke(*s));
                }
            }
            Shape::Path(p) => {
                let tag = if p.closed { "polygon" } else { "polyline" };
                let fill = if p.closed { p.fill } else { Color32::TRANSPARENT };
                let _ = writeln!(out, r#"<{tag} points="{}"{}{}/>"#, points(&p.points), paint("fill", fill), path_stroke(&p.stroke));
            }
            Shape::Rect(r) => self.rect(r),
            Shape::Text(t) => text(out, t),
            Shape::Mesh(mesh) => self.mesh(mesh),
            Shape::QuadraticBezier(QuadraticBezierShape { points: [a, b, c], closed, fill, stroke: s }) => {
                let d = format!("M{} {}Q{} {} {} {}{}", n(a.x), n(a.y), n(b.x), n(b.y), n(c.x), n(c.y), if *closed { "Z" } else { "" });
                let fill = if *closed { *fill } else { Color32::TRANSPARENT };
                let _ = writeln!(out, r#"<path d="{d}"{}{}/>"#, paint("fill", fill), path_stroke(s));
            }
            Shape::CubicBezier(CubicBezierShape { points: [a, b, c, e], closed, fill, stroke: s }) => {
                let d = format!(
                    "M{} {}C{} {} {} {} {} {}{}",
                    n(a.x),
                    n(a.y),
                    n(b.x),
                    n(b.y),
                    n(c.x),
                    n(c.y),
                    n(e.x),
                    n(e.y),
                    if *closed { "Z" } else { "" }
                );
                let fill = if *closed { *fill } else { Color32::TRANSPARENT };
                let _ = writeln!(out, r#"<path d="{d}"{}{}/>"#, paint("fill", fill), path_stroke(s));
            }
        }
    }

    fn rect(&mut self, r: &RectShape) {
        let radius = f32::from(r.corner_radius.nw);
        let rotate = if r.angle == 0.0 {
            String::new()
        } else {
            format!(r#" transform="rotate({} {} {})""#, n(r.angle.to_degrees()), n(r.rect.center().x), n(r.rect.center().y))
        };
        match &r.brush {
            Some(brush) if brush.fill_texture_id != TextureId::default() => self.image(brush.fill_texture_id, r.rect, brush.uv),
            _ => {
                if r.fill.a() > 0 {
                    let _ = writeln!(self.body, r#"<rect{}{}{}{rotate}/>"#, rect_attrs(r.rect), corner(radius), paint("fill", r.fill));
                }
            }
        }
        if !r.stroke.is_empty() {
            let half = r.stroke.width / 2.0;
            let (outline, radius) = match r.stroke_kind {
                StrokeKind::Inside => (r.rect.shrink(half), (radius - half).max(0.0)),
                StrokeKind::Middle => (r.rect, radius),
                StrokeKind::Outside => (r.rect.expand(half), radius + half),
            };
            let _ = writeln!(self.body, r#"<rect{}{} fill="none"{}{rotate}/>"#, rect_attrs(outline), corner(radius), stroke(r.stroke));
        }
    }

    fn mesh(&mut self, mesh: &Mesh) {
        if mesh.texture_id == TextureId::default() {
            // untextured: one polygon per triangle, in the color of its first corner
            for tri in mesh.indices.as_chunks::<3>().0 {
                let v = tri.map(|i| mesh.vertices[i as usize]);
                let _ = writeln!(self.body, r#"<polygon points="{}"{}/>"#, points(&v.map(|v| v.pos)), paint("fill", v[0].color));
            }
        } else if !mesh.vertices.is_empty() {
            // an image: a textured rectangle
            let rect = Rect::from_points(&mesh.vertices.iter().map(|v| v.pos).collect::<Vec<_>>());
            let uv = Rect::from_points(&mesh.vertices.iter().map(|v| v.uv).collect::<Vec<_>>());
            self.image(mesh.texture_id, rect, uv);
        }
    }

    fn image(&mut self, id: TextureId, rect: Rect, uv: Rect) {
        let Some(image) = self.textures.get(&id) else { return };
        let [w, h] = image.size;
        let x0 = ((uv.min.x * w as f32).round() as usize).min(w);
        let y0 = ((uv.min.y * h as f32).round() as usize).min(h);
        let x1 = ((uv.max.x * w as f32).round() as usize).clamp(x0, w);
        let y1 = ((uv.max.y * h as f32).round() as usize).clamp(y0, h);
        if x1 == x0 || y1 == y0 {
            return;
        }
        let Some(png) = png(&image.region_by_pixels([x0, y0], [x1 - x0, y1 - y0])) else { return };
        let _ = writeln!(
            self.body,
            r#"<image{} preserveAspectRatio="none" style="image-rendering:pixelated" href="data:image/png;base64,{}"/>"#,
            rect_attrs(rect),
            base64(&png)
        );
    }
}

/// One `<text>` per run of glyphs that share a color, font and baseline, each glyph placed where egui put it.
fn text(out: &mut String, t: &TextShape) {
    let galley = &t.galley;
    let job = &galley.job;
    // the section of every glyph, in order: one glyph per character but the newlines
    let mut sections = job.text.char_indices().filter(|&(_, c)| c != '\n').map(|(i, _)| job.sections.iter().position(|s| s.byte_range.start.0 <= i && i < s.byte_range.end.0));
    let last = job.sections.len().saturating_sub(1);

    struct Run {
        color: Color32,
        section: usize,
        y: f32,
        xs: Vec<f32>,
        text: String,
    }
    let mut runs: Vec<Run> = Vec::new();
    for placed in &galley.rows {
        let row = &placed.row;
        for glyph in &row.glyphs {
            let section = sections.next().flatten().unwrap_or(last);
            let vertex = glyph.first_vertex as usize;
            if glyph.chr.is_whitespace() || !row.visuals.glyph_vertex_range.contains(&vertex) {
                continue;
            }
            let mut color = match t.override_text_color {
                Some(c) => c,
                None => match row.visuals.mesh.vertices[vertex].color {
                    Color32::PLACEHOLDER => t.fallback_color,
                    c => c,
                },
            };
            if t.opacity_factor < 1.0 {
                color = color.gamma_multiply(t.opacity_factor);
            }
            let x = t.pos.x + placed.pos.x + glyph.pos.x;
            let y = t.pos.y + placed.pos.y + glyph.pos.y;
            match runs.last_mut() {
                Some(run) if run.color == color && run.section == section && run.y == y => {
                    run.xs.push(x);
                    run.text.push(glyph.chr);
                }
                _ => runs.push(Run { color, section, y, xs: vec![x], text: glyph.chr.to_string() }),
            }
        }
    }
    if runs.is_empty() {
        return;
    }

    let rotated = t.angle != 0.0;
    if rotated {
        let _ = writeln!(out, r#"<g transform="rotate({} {} {})">"#, n(t.angle.to_degrees()), n(t.pos.x), n(t.pos.y));
    }
    for run in runs {
        let Some(section) = job.sections.get(run.section) else { continue };
        let format = &section.format;
        let family = match format.font_id.family {
            FontFamily::Monospace => "Hack, Consolas, Menlo, monospace",
            _ => "Ubuntu, 'Segoe UI', 'Helvetica Neue', Arial, sans-serif",
        };
        let xs: Vec<String> = run.xs.iter().map(|&x| n(x)).collect();
        let _ = writeln!(
            out,
            r#"<text x="{}" y="{}" font-family="{family}" font-size="{}"{}{}>{}</text>"#,
            xs.join(" "),
            n(run.y),
            n(format.font_id.size),
            if format.italics { r#" font-style="italic""# } else { "" },
            paint("fill", run.color),
            escape(&run.text)
        );
    }
    if rotated {
        out.push_str("</g>\n");
    }
}

/// A number with at most two decimals, e.g. "12.5" or "3".
fn n(x: f32) -> String {
    let s = format!("{x:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_owned() } else { s.to_owned() }
}

fn rect_attrs(r: Rect) -> String {
    format!(r#" x="{}" y="{}" width="{}" height="{}""#, n(r.min.x), n(r.min.y), n(r.width().max(0.0)), n(r.height().max(0.0)))
}

fn corner(radius: f32) -> String {
    if radius > 0.0 { format!(r#" rx="{}""#, n(radius)) } else { String::new() }
}

fn points(points: &[Pos2]) -> String {
    points.iter().map(|p| format!("{},{}", n(p.x), n(p.y))).collect::<Vec<_>>().join(" ")
}

/// `attr`="#rrggbb" plus its opacity, or "none" for a transparent color.
fn paint(attr: &str, color: Color32) -> String {
    if color.a() == 0 {
        return format!(r#" {attr}="none""#);
    }
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    let mut s = format!(r##" {attr}="#{r:02x}{g:02x}{b:02x}""##);
    if a < 255 {
        let _ = write!(s, r#" {attr}-opacity="{}""#, n(f32::from(a) / 255.0));
    }
    s
}

fn stroke(s: Stroke) -> String {
    if s.is_empty() { String::new() } else { format!(r#"{} stroke-width="{}""#, paint("stroke", s.color), n(s.width)) }
}

fn path_stroke(s: &PathStroke) -> String {
    match s.color {
        ColorMode::Solid(color) if s.width > 0.0 && color.a() > 0 => format!(r#"{} stroke-linejoin="round""#, stroke(Stroke::new(s.width, color))),
        _ => String::new(),
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn png(image: &ColorImage) -> Option<Vec<u8>> {
    use image::ImageEncoder;
    let rgba: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
    let [w, h] = image.size;
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes).write_image(&rgba, w as u32, h as u32, image::ExtendedColorType::Rgba8).ok()?;
    Some(bytes)
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let triple = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(triple >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_what_was_painted_on_the_layer() {
        use eframe::egui::{Align2, FontId, Order, RawInput, pos2, vec2};
        let ctx = Context::default();
        let layer = LayerId::new(Order::Background, Id::new("chart"));
        let area = Rect::from_min_size(pos2(10.0, 10.0), vec2(100.0, 50.0));
        let mut svg = String::new();
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            let painter = ui.ctx().layer_painter(layer);
            painter.rect_filled(Rect::from_min_size(pos2(20.0, 20.0), vec2(10.0, 10.0)), 0.0, Color32::RED);
            painter.line_segment([pos2(10.0, 10.0), pos2(110.0, 60.0)], Stroke::new(2.0, Color32::BLUE));
            painter.text(pos2(15.0, 15.0), Align2::LEFT_TOP, "Hit <rate>", FontId::proportional(12.0), Color32::WHITE);
            // outside the area: left out
            painter.circle_filled(pos2(300.0, 300.0), 5.0, Color32::GREEN);
            svg = render(ui.ctx(), layer, area);
        });
        // no renderer to upload the font atlas to
        output.textures_delta.clear();
        assert!(svg.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50" viewBox="10 10 100 50">"#), "{svg}");
        assert!(svg.contains(r##"<rect x="20" y="20" width="10" height="10" fill="#ff0000"/>"##), "{svg}");
        assert!(svg.contains(r##"<line x1="10" y1="10" x2="110" y2="60" stroke="#0000ff" stroke-width="2"/>"##), "{svg}");
        // its stroke pokes out of the area, so it is clipped to it
        assert!(svg.contains(r#"<clipPath id="clip0"><rect x="10" y="10" width="100" height="50"/></clipPath>"#), "{svg}");
        // one run: every glyph has its own x, so the space is left out
        assert!(svg.contains(r##"font-size="12" fill="#ffffff">Hit&lt;rate&gt;</text>"##), "{svg}");
        assert!(!svg.contains("<circle"), "{svg}");
    }

    #[test]
    fn encodes_base64() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn writes_short_numbers() {
        assert_eq!(n(3.0), "3");
        assert_eq!(n(12.5), "12.5");
        assert_eq!(n(-0.001), "0");
        assert_eq!(n(1.006), "1.01");
    }

    #[test]
    fn writes_colors_with_opacity() {
        assert_eq!(paint("fill", Color32::TRANSPARENT), r#" fill="none""#);
        assert_eq!(paint("fill", Color32::from_rgb(255, 0, 16)), r##" fill="#ff0010""##);
        assert_eq!(paint("stroke", Color32::from_rgba_unmultiplied(0, 0, 0, 51)), r##" stroke="#000000" stroke-opacity="0.2""##);
    }
}
