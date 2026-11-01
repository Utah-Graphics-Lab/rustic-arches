//! Framebuffer snapshots: stored as changes from the previous one, thinned to a memory budget,
//! with a per-pixel record of which snapshots wrote each pixel.

use std::sync::Arc;

use eframe::egui::{self, Color32, ColorImage, Rect, Sense, TextureHandle, TextureOptions, Ui, pos2, vec2};

use crate::app::si;

/// Snapshot memory above which old snapshots are thinned out.
const BUDGET: usize = 256 << 20;
/// Never written by any snapshot.
const NONE: u32 = u32::MAX;
const HIGHLIGHT: Color32 = Color32::from_rgba_premultiplied(230, 40, 200, 220);

enum Stored {
    Full(Arc<ColorImage>),
    /// Pixels that differ from the previous kept snapshot: `(index, color)`, sorted by index.
    Delta(Vec<(u32, Color32)>),
}

impl Stored {
    fn bytes(&self) -> usize {
        match self {
            Stored::Full(image) => image.pixels.len() * 4,
            Stored::Delta(delta) => delta.len() * 8,
        }
    }
}

struct Snapshot {
    cycle: u64,
    stored: Stored,
}

/// When a pixel was written, as indices into `History::arrivals`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Writes {
    pub first: u32,
    pub last: u32,
    /// Snapshots that changed the pixel.
    pub count: u16,
}

/// Every snapshot received, kept compactly.
#[derive(Default)]
pub struct History {
    size: [usize; 2],
    /// Kept snapshots, oldest first.
    snapshots: Vec<Snapshot>,
    /// Cycle of every snapshot received, including ones thinned out since.
    arrivals: Vec<u64>,
    writes: Vec<Writes>,
    /// The newest snapshot in full, to diff the next one against.
    latest: Option<Arc<ColorImage>>,
    bytes: usize,
}

impl History {
    pub fn push(&mut self, cycle: u64, image: ColorImage, budget: usize) {
        if image.size != self.size {
            *self = History { size: image.size, ..Default::default() };
            self.writes = vec![Writes { first: NONE, last: NONE, count: 0 }; image.pixels.len()];
        }
        let arrival = self.arrivals.len() as u32;
        self.arrivals.push(cycle);

        // the framebuffer starts out black
        let previous = self.latest.as_ref().map(|p| &p.pixels[..]);
        let mut delta = Vec::new();
        for (i, &px) in image.pixels.iter().enumerate() {
            let before = previous.map_or(Color32::BLACK, |p| p[i]);
            if px != before {
                delta.push((i as u32, px));
                let w = &mut self.writes[i];
                if w.first == NONE {
                    w.first = arrival;
                }
                w.last = arrival;
                w.count = w.count.saturating_add(1);
            }
        }

        let image = Arc::new(image);
        let full_bytes = image.pixels.len() * 4;
        // a full copy once the deltas since the last one add up to its size, so showing a snapshot
        // never applies more than about one image's worth of changes
        let since_full: usize = self.snapshots.iter().rev().map_while(|s| matches!(s.stored, Stored::Delta(_)).then(|| s.stored.bytes())).sum();
        let stored = if self.snapshots.is_empty() || since_full + delta.len() * 8 >= full_bytes {
            Stored::Full(image.clone())
        } else {
            Stored::Delta(delta)
        };
        self.bytes += stored.bytes();
        self.snapshots.push(Snapshot { cycle, stored });
        self.latest = Some(image);

        while self.bytes > budget && self.thin() {}
    }

    /// Drops the kept snapshot whose neighbors are closest together, among those whose removal frees
    /// memory, so the rest stay evenly spread. The first and latest snapshots are always kept.
    /// Returns false when no snapshot can go: consecutive deltas that touch different pixels merge into
    /// one just as large, so thinning those would lose history without saving anything.
    fn thin(&mut self) -> bool {
        let s = &self.snapshots;
        let mut order: Vec<usize> = (1..s.len().saturating_sub(1)).collect();
        order.sort_by_key(|&k| s[k + 1].cycle - s[k - 1].cycle);
        for k in order {
            // the next snapshot is stored relative to this one, so it changes with it
            let next = match (&self.snapshots[k].stored, &self.snapshots[k + 1].stored) {
                (_, Stored::Full(_)) => None,
                (Stored::Delta(earlier), Stored::Delta(later)) => Some(Stored::Delta(merge(earlier, later))),
                (Stored::Full(_), Stored::Delta(_)) => Some(Stored::Full(Arc::new(self.image(k + 1)))),
            };
            let before = self.snapshots[k].stored.bytes() + self.snapshots[k + 1].stored.bytes();
            let after = next.as_ref().map_or(self.snapshots[k + 1].stored.bytes(), Stored::bytes);
            if after >= before {
                continue;
            }
            self.bytes = self.bytes - before + after;
            if let Some(next) = next {
                self.snapshots[k + 1].stored = next;
            }
            self.snapshots.remove(k);
            return true;
        }
        false
    }

    /// Rebuilds kept snapshot `k` from the last full one at or before it.
    fn image(&self, k: usize) -> ColorImage {
        if k + 1 == self.snapshots.len()
            && let Some(latest) = &self.latest
        {
            return (**latest).clone();
        }
        let full = (0..=k).rev().find(|&j| matches!(self.snapshots[j].stored, Stored::Full(_))).expect("the first snapshot is full");
        let Stored::Full(base) = &self.snapshots[full].stored else { unreachable!() };
        let mut image = (**base).clone();
        for snapshot in &self.snapshots[full + 1..=k] {
            if let Stored::Delta(delta) = &snapshot.stored {
                for &(i, px) in delta {
                    image.pixels[i as usize] = px;
                }
            }
        }
        image
    }

    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }

    pub fn cycle(&self, k: usize) -> u64 {
        self.snapshots[k].cycle
    }

    /// The latest kept snapshot taken at or before `cycle`.
    pub fn at(&self, cycle: u64) -> Option<usize> {
        self.snapshots.partition_point(|s| s.cycle <= cycle).checked_sub(1)
    }

    pub fn writes(&self, pixel: usize) -> Option<Writes> {
        self.writes.get(pixel).copied().filter(|w| w.first != NONE)
    }

    /// Cycles between the snapshot before arrival `a` and arrival `a`: when a write it saw happened.
    pub fn window(&self, a: u32) -> (u64, u64) {
        let a = a as usize;
        (if a == 0 { 0 } else { self.arrivals[a - 1] }, self.arrivals[a])
    }

    /// Index into `arrivals` of kept snapshot `k`.
    fn arrival(&self, k: usize) -> u32 {
        self.arrivals.partition_point(|&c| c < self.snapshots[k].cycle) as u32
    }
}

/// `earlier` then `later` applied in order, as one delta.
fn merge(earlier: &[(u32, Color32)], later: &[(u32, Color32)]) -> Vec<(u32, Color32)> {
    let mut out = Vec::with_capacity(earlier.len() + later.len());
    let (mut a, mut b) = (earlier.iter().peekable(), later.iter().peekable());
    loop {
        match (a.peek(), b.peek()) {
            (Some(x), Some(y)) if x.0 < y.0 => out.push(*a.next().unwrap()),
            (Some(x), Some(y)) if x.0 == y.0 => {
                a.next();
                out.push(*b.next().unwrap());
            }
            (_, Some(_)) => out.push(*b.next().unwrap()),
            (Some(_), None) => out.push(*a.next().unwrap()),
            (None, None) => return out,
        }
    }
}

/// What the framebuffer panel reports back to the app.
#[derive(Default)]
pub struct FrameResponse {
    /// First write window of a clicked pixel: the app moves the selection there.
    pub clicked: Option<(u64, u64)>,
    /// First write window of the hovered pixel, marked on the scrubber.
    pub hovered: Option<(u64, u64)>,
    /// "Save frame as PNG…" was picked from the right-click menu.
    pub save: bool,
}

/// The snapshot history and what the panel is showing of it.
#[derive(Default)]
pub struct Frames {
    pub history: History,
    texture: Option<TextureHandle>,
    overlay: Option<TextureHandle>,
    /// Kept snapshot in `texture`, and the image itself for hover colors.
    shown: Option<(usize, Arc<ColorImage>)>,
    /// Pixels changed since the previous kept snapshot, for the snapshot in `overlay`.
    changed: Option<(usize, usize)>,
    pub show_changes: bool,
}

impl Frames {
    pub fn push(&mut self, cycle: u64, image: ColorImage) {
        self.history.push(cycle, image, BUDGET);
        // thinning may have shifted indices
        self.shown = None;
        self.changed = None;
    }

    /// Shows the latest snapshot taken at or before `cycle`, or the latest one if `None`.
    pub fn show_at(&mut self, ctx: &egui::Context, cycle: Option<u64>) {
        let h = &self.history;
        let wanted = match cycle {
            Some(cycle) => h.at(cycle),
            None => h.len().checked_sub(1),
        };
        let Some(k) = wanted else {
            self.shown = None;
            return;
        };
        if self.shown.as_ref().map(|s| s.0) != Some(k) {
            let image = Arc::new(h.image(k));
            set(ctx, &mut self.texture, "framebuffer", image.clone());
            self.shown = Some((k, image));
        }
        if self.show_changes && self.changed.map(|c| c.0) != Some(k) {
            let image = &self.shown.as_ref().expect("set above").1;
            let previous = (k > 0).then(|| h.image(k - 1));
            let mut count = 0;
            let pixels = image
                .pixels
                .iter()
                .enumerate()
                .map(|(i, &px)| {
                    let before = previous.as_ref().map_or(Color32::BLACK, |p| p.pixels[i]);
                    if px != before {
                        count += 1;
                        HIGHLIGHT
                    } else {
                        Color32::TRANSPARENT
                    }
                })
                .collect();
            set(ctx, &mut self.overlay, "framebuffer-changes", Arc::new(ColorImage::new(image.size, pixels)));
            self.changed = Some((k, count));
        }
    }

    /// The snapshot on view, at full resolution.
    pub fn shown_image(&self) -> Option<&ColorImage> {
        self.shown.as_ref().map(|(_, image)| &**image)
    }

    pub fn ui(&mut self, ui: &mut Ui) -> FrameResponse {
        let mut out = FrameResponse::default();
        let h = &self.history;
        let (Some(texture), Some((k, image))) = (&self.texture, &self.shown) else {
            ui.label(if h.is_empty() { "no frame yet (every live-frame-interval logging intervals)" } else { "no frame yet at the selected cycle" });
            return out;
        };
        let k = *k;

        let response = ui.add(egui::Image::new(texture).shrink_to_fit().sense(Sense::click()));
        response.context_menu(|ui| {
            if ui.button("Save frame as PNG…").on_hover_text("The snapshot on view at full resolution").clicked() {
                out.save = true;
                ui.close();
            }
        });
        let rect = response.rect;
        if self.show_changes
            && let Some(overlay) = &self.overlay
        {
            ui.painter().image(overlay.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }

        let [w, h_px] = image.size;
        let pixel = response.hover_pos().map(|p| {
            let x = (((p.x - rect.left()) / rect.width() * w as f32) as usize).min(w - 1);
            let y = (((p.y - rect.top()) / rect.height() * h_px as f32) as usize).min(h_px - 1);
            (x, y)
        });
        if let Some((x, y)) = pixel {
            let i = y * w + x;
            let writes = h.writes(i);
            out.hovered = writes.map(|wr| h.window(wr.first));
            if response.clicked() {
                out.clicked = out.hovered;
            }
            let shown_arrival = h.arrival(k);
            let px = image.pixels[i];
            response.on_hover_ui_at_pointer(|ui| {
                // Arches writes rows bottom-up, so y counts from the bottom as it does
                ui.strong(format!("pixel ({x}, {})", h_px - 1 - y));
                ui.horizontal(|ui| {
                    let (swatch, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    ui.painter().rect_filled(swatch, 2.0, px);
                    ui.label(format!("rgb({}, {}, {})", px.r(), px.g(), px.b()));
                });
                match writes {
                    Some(wr) => {
                        let (a, b) = h.window(wr.first);
                        ui.label(format!("first written in cycles {}–{}", si(a as f64), si(b as f64)));
                        if wr.last != wr.first {
                            let (a, b) = h.window(wr.last);
                            ui.label(format!("last changed in cycles {}–{}", si(a as f64), si(b as f64)));
                        }
                        ui.label(format!("changed in {} snapshot{}", wr.count, if wr.count == 1 { "" } else { "s" }));
                        if wr.first > shown_arrival {
                            ui.weak("not written yet in the snapshot shown");
                        }
                        ui.weak("click to view the interval it was first written in");
                    }
                    None => {
                        ui.label("not written in any snapshot so far");
                    }
                }
            });
        }

        let latest = if k + 1 == h.len() { "" } else { " (scrubbed back)" };
        ui.label(format!("snapshot at cycle {}{latest}", si(h.cycle(k) as f64)));
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.show_changes, "Highlight changes");
            if let Some((_, count)) = self.changed.filter(|c| c.0 == k && self.show_changes) {
                let since = if k == 0 { "the start".to_owned() } else { format!("cycle {}", si(h.cycle(k - 1) as f64)) };
                ui.weak(format!("{} pixels ({:.1}%) since {since}", si(count as f64), 100.0 * count as f64 / (w * h_px) as f64));
            }
        });
        ui.weak(format!(
            "{} of {} snapshots kept · {}B",
            h.len(),
            h.arrivals.len(),
            si(h.bytes as f64)
        ));
        out
    }
}

fn set(ctx: &egui::Context, texture: &mut Option<TextureHandle>, name: &str, image: Arc<ColorImage>) {
    match texture {
        Some(texture) => texture.set(image, TextureOptions::NEAREST),
        None => *texture = Some(ctx.load_texture(name, image, TextureOptions::NEAREST)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 16-pixel image, black except the listed pixels set to gray `v`.
    fn image(lit: &[(usize, u8)]) -> ColorImage {
        let mut image = ColorImage::new([16, 1], vec![Color32::BLACK; 16]);
        for &(i, v) in lit {
            image.pixels[i] = Color32::from_gray(v);
        }
        image
    }

    #[test]
    fn stores_changes_and_records_writes() {
        let mut h = History::default();
        h.push(100, image(&[(0, 10)]), usize::MAX);
        h.push(200, image(&[(0, 10), (1, 20)]), usize::MAX);
        h.push(300, image(&[(0, 30), (1, 20)]), usize::MAX);
        assert!(matches!(h.snapshots[1].stored, Stored::Delta(ref d) if d == &[(1, Color32::from_gray(20))]));
        assert_eq!(h.image(1).pixels, image(&[(0, 10), (1, 20)]).pixels);
        assert_eq!(h.writes(0), Some(Writes { first: 0, last: 2, count: 2 }));
        assert_eq!(h.window(1), (100, 200), "pixel 1 was written between the first two snapshots");
        assert_eq!(h.writes(3), None);
    }

    #[test]
    fn thinning_keeps_images_intact_and_spreads_out() {
        let mut h = History::default();
        // pixel 0 is rewritten by the second and third snapshots, so merging those two saves memory
        let frames = [image(&[(0, 1)]), image(&[(0, 2)]), image(&[(0, 3)]), image(&[(0, 3), (1, 4)]), image(&[(0, 3), (1, 5)])];
        for (i, frame) in frames.iter().enumerate() {
            // the last snapshot comes 300 cycles after the one before, the rest 100 apart
            let cycle = if i == 4 { 700 } else { 100 * (i as u64 + 1) };
            h.push(cycle, frame.clone(), usize::MAX);
        }
        let budget = h.bytes - 1;
        h.push(800, frames[4].clone(), budget);
        // over budget, so one snapshot goes: the first of the most crowded ones
        assert_eq!(h.snapshots.iter().map(|s| s.cycle).collect::<Vec<_>>(), [100, 300, 400, 700, 800]);
        for (k, original) in [(0, 0), (1, 2), (2, 3), (3, 4)] {
            assert_eq!(h.image(k).pixels, frames[original].pixels, "kept snapshot {k}");
        }
        assert_eq!(h.arrivals.len(), 6, "every arrival is still known for the write windows");
    }

    #[test]
    fn keeps_snapshots_whose_removal_would_save_nothing() {
        let mut h = History::default();
        // each snapshot writes new pixels only, as a ray tracer filling in the frame does
        for (i, frame) in [image(&[(0, 1)]), image(&[(0, 1), (1, 1)]), image(&[(0, 1), (1, 1), (2, 1)])].into_iter().enumerate() {
            h.push(100 * (i as u64 + 1), frame, 0);
        }
        assert_eq!(h.len(), 3);
        assert_eq!(h.image(1).pixels, image(&[(0, 1), (1, 1)]).pixels);
    }

    #[test]
    fn stores_a_full_copy_once_the_deltas_add_up_to_one() {
        let mut h = History::default();
        // 16 pixels: a full copy is 64 bytes, each one-pixel delta 8
        let mut lit = Vec::new();
        for i in 0..10 {
            lit.push((i, 9));
            h.push(i as u64, image(&lit), usize::MAX);
        }
        let full: Vec<usize> = (0..h.len()).filter(|&k| matches!(h.snapshots[k].stored, Stored::Full(_))).collect();
        assert_eq!(full, [0, 8], "seven deltas (56 bytes), then the eighth would reach 64");
        assert_eq!(h.image(9).pixels, image(&lit).pixels);
    }

    #[test]
    fn merges_deltas_in_order() {
        let c = Color32::from_gray;
        assert_eq!(merge(&[(0, c(1)), (2, c(1))], &[(1, c(2)), (2, c(2))]), [(0, c(1)), (1, c(2)), (2, c(2))]);
    }
}
