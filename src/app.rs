use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, Key, KeyboardShortcut, Modifiers, RichText, Ui};
use egui_plot::{Legend, Line, LineStyle, Plot, PlotPoints, VLine};
use serde::{Deserialize, Serialize};

use crate::model::{Baseline, CACHE_LEVELS, Run, Series};
use crate::net::{self, Event, Feed, Tagged};
use crate::protocol::{self, Bookmark, Frame, Message};
use crate::bvh_view::{AreaMetric, BvhView, ColorMetric};
use crate::diagram::{DiagramView, Overlay};
use crate::export;
use crate::svg;
use crate::frames::Frames;
use crate::memory_chart;
use crate::selection::Selection;
use crate::snapshot;
use crate::summary;
use crate::units::Metric;
use crate::units_view::UnitsView;

const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
/// Delay per logging interval when "Animate replays" is on.
const REPLAY_PACE: Duration = Duration::from_millis(20);
/// Recordings listed under File ▸ Open recent.
const RECENT: usize = 10;
/// Bookmark flags and lines.
const BOOKMARK: Color32 = Color32::from_rgb(255, 185, 40);

/// What is remembered between sessions. eframe keeps the window size and position itself.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    recent: Vec<PathBuf>,
    tab: Tab,
    notify: bool,
    animate_replays: bool,
    units_metric: Metric,
    mark_outliers: bool,
    diagram_overlay: Overlay,
    show_changes: bool,
    bvh_area: AreaMetric,
    bvh_color: ColorMetric,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            recent: Vec::new(),
            tab: Tab::Charts,
            notify: true,
            animate_replays: false,
            units_metric: UnitsView::default().metric,
            mark_outliers: true,
            diagram_overlay: DiagramView::default().overlay,
            show_changes: false,
            bvh_area: BvhView::default().area,
            bvh_color: BvhView::default().color,
        }
    }
}

/// A live run finished or its stream dropped, to tell the user about when they are not looking.
struct Alert {
    title: String,
    body: String,
    critical: bool,
}

/// What File ▸ Export writes.
#[derive(Clone, Copy)]
enum Export {
    Series,
    Units,
    Bvh,
}

enum Status {
    Starting,
    Listening(String),
    Connected(String),
    Disconnected(String),
    Failed(String),
}

/// Where the run on screen comes from.
enum Source {
    Live { id: u64 },
    File { id: u64, path: PathBuf },
}

impl Source {
    fn id(&self) -> u64 {
        match self {
            Source::Live { id } | Source::File { id, .. } => *id,
        }
    }
}

pub struct ArchesApp {
    rx: Receiver<Tagged>,
    feed: Feed,
    status: Status,
    listen_addr: Option<String>,
    source: Option<Source>,
    run: Option<Run>,
    frames: Frames,
    /// First write window of the framebuffer pixel under the pointer, marked on the scrubber.
    pixel_span: Option<(u64, u64)>,
    messages: Vec<String>,
    /// Result of the last save, shown in the status bar.
    save_note: Option<(bool, String)>,
    animate_replays: bool,
    /// Recently opened or saved recordings, newest first.
    recent: Vec<PathBuf>,
    /// Desktop notification and taskbar flash when a live run ends while the window is in the background.
    notify: bool,
    alerts: Vec<Alert>,
    /// When the latest STATS arrived, to count the time remaining down between intervals.
    stats_at: Option<Instant>,
    tab: Tab,
    units_view: UnitsView,
    diagram_view: DiagramView,
    bvh_view: BvhView,
    /// For the BVH tab's 3D view.
    pub render_state: Option<eframe::egui_wgpu::RenderState>,
    /// Interval shown by the Units and Architecture tabs.
    selection: Selection,
    /// The bookmarks changed since they were last appended to the recording.
    bookmarks_dirty: bool,
    /// The user changed this run's bookmarks, so lists read back from its recording are stale.
    bookmarks_edited: bool,
    /// Index of a bookmark whose note gets keyboard focus next frame.
    focus_bookmark: Option<usize>,
    /// "Save frame as PNG…" was picked; the dialog runs at the end of the frame.
    save_frame: bool,
    /// A second run to compare against: its charts are drawn dashed, its figures join the Summary.
    baseline: Option<Baseline>,
    /// A baseline being read in the background.
    loading_baseline: Option<Receiver<Result<Baseline, String>>>,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Tab {
    Charts,
    Units,
    Architecture,
    Summary,
    Bvh,
}

impl ArchesApp {
    /// `tab` overrides the one remembered from the last session.
    pub fn new(rx: Receiver<Tagged>, feed: Feed, tab: Option<Tab>, storage: Option<&dyn eframe::Storage>) -> Self {
        let settings: Settings = storage.and_then(|s| eframe::get_value(s, eframe::APP_KEY)).unwrap_or_default();
        let mut frames = Frames::default();
        frames.show_changes = settings.show_changes;
        Self {
            rx,
            feed,
            status: Status::Starting,
            listen_addr: None,
            source: None,
            run: None,
            frames,
            pixel_span: None,
            messages: Vec::new(),
            save_note: None,
            animate_replays: settings.animate_replays,
            recent: settings.recent,
            notify: settings.notify,
            alerts: Vec::new(),
            stats_at: None,
            // a remembered hidden tab would leave no way back to it, so fall back to Charts
            tab: tab.unwrap_or(match settings.tab {
                Tab::Units | Tab::Architecture => Tab::Charts,
                t => t,
            }),
            units_view: {
                let mut view = UnitsView::default();
                view.metric = settings.units_metric;
                view.mark_outliers = settings.mark_outliers;
                view
            },
            diagram_view: DiagramView { overlay: settings.diagram_overlay },
            render_state: None,
            bvh_view: {
                let mut view = BvhView::default();
                view.area = settings.bvh_area;
                view.color = settings.bvh_color;
                view
            },
            selection: Selection::default(),
            bookmarks_dirty: false,
            bookmarks_edited: false,
            focus_bookmark: None,
            save_frame: false,
            baseline: None,
            loading_baseline: None,
        }
    }

    fn compare_dialog(&mut self, frame: &eframe::Frame, ctx: &egui::Context) {
        let picked = file_dialog(frame).set_title("Compare with recording").add_filter("Arches recording", &["arches"]).add_filter("All files", &["*"]).pick_file();
        let Some(path) = picked else { return };
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        self.note(format!("reading {name} to compare"));
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = Run::load(&path).map(|run| Baseline { name: name.clone(), run }).map_err(|e| format!("could not compare with {name}: {e:#}"));
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.loading_baseline = Some(rx);
    }

    fn receive_baseline(&mut self) {
        let Some(rx) = &self.loading_baseline else { return };
        match rx.try_recv() {
            Ok(Ok(baseline)) => {
                self.report(Ok(format!("comparing with {}", baseline.name)));
                self.baseline = Some(baseline);
                self.loading_baseline = None;
            }
            Ok(Err(e)) => {
                self.report(Err(e));
                self.loading_baseline = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.loading_baseline = None,
        }
    }

    /// Shows the outcome of a save or export in the status bar and the log.
    fn report(&mut self, result: Result<String, String>) {
        let note = match result {
            Ok(text) => (true, text),
            Err(text) => (false, text),
        };
        self.note(note.1.clone());
        self.save_note = Some(note);
    }

    /// File name stem for saves and exports of the run on screen.
    fn stem(&self) -> String {
        self.run.as_ref().map_or_else(|| "rustic-arches".to_owned(), file_stem)
    }

    fn export_dialog(&mut self, frame: &eframe::Frame, what: Export) {
        let Some(run) = &self.run else { return };
        let span = self.selection.cycles(&run.units);
        let suffix = match (what, span) {
            (Export::Series, _) => "series".to_owned(),
            (Export::Units, Some((start, end))) => format!("units-{start}-{end}"),
            (Export::Units, None) => "units-whole-run".to_owned(),
            (Export::Bvh, Some((start, end))) if self.selection.range().is_some() => format!("bvh-{start}-{end}"),
            (Export::Bvh, Some((_, end))) => format!("bvh-to-{end}"),
            (Export::Bvh, None) => "bvh-whole-run".to_owned(),
        };
        let title = match what {
            Export::Series => "Export time series",
            Export::Units => "Export per-unit data on view",
            Export::Bvh => "Export BVH data on view",
        };
        let picked = file_dialog(frame)
            .set_title(title)
            .set_file_name(format!("{}-{suffix}.csv", file_stem(run)))
            .add_filter("CSV", &["csv"])
            .add_filter("JSON", &["json"])
            .save_file();
        let Some(mut path) = picked else { return };
        if path.extension().is_none() {
            path.set_extension("csv");
        }
        let json = export::is_json(&path);
        let text = match what {
            Export::Series => Some(export::time_series(run, json)),
            Export::Units => export::units(run, &mut self.selection, json),
            Export::Bvh => export::bvh(run, &mut self.selection, json),
        };
        let name = path.display().to_string();
        let result = match text {
            None => Err("nothing to export yet".to_owned()),
            Some(text) => std::fs::write(&path, text).map(|()| format!("exported to {name}")).map_err(|e| format!("could not export to {name}: {e}")),
        };
        self.report(result);
    }

    /// "Export as…" on a chart: the file type picked in the dialog decides between a PNG screenshot and an SVG.
    fn chart_dialog(&mut self, frame: &eframe::Frame, ctx: &egui::Context, request: snapshot::Request) {
        let picked = file_dialog(frame)
            .set_title("Export as")
            .set_file_name(snapshot::file_name(&self.stem(), &request.name))
            .add_filter("PNG image", &["png"])
            .add_filter("SVG image", &["svg"])
            .save_file();
        let Some(mut path) = picked else { return };
        if path.extension().is_none() {
            path.set_extension("png");
        }
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
            // the chart's shapes are still in this frame's paint lists
            let name = path.display().to_string();
            let result = std::fs::write(&path, svg::render(ctx, request.layer, request.rect))
                .map(|()| format!("saved {name}"))
                .map_err(|e| format!("could not save {name}: {e}"));
            self.report(result);
        } else {
            snapshot::capture(ctx, path, request.rect);
        }
    }

    fn frame_dialog(&mut self, frame: &eframe::Frame) {
        let Some(path) = png_dialog(frame, &snapshot::file_name(&self.stem(), "frame")) else { return };
        let Some(image) = self.frames.shown_image() else { return };
        let result = snapshot::save_png(&path, image).map(|()| format!("saved {}", path.display()));
        self.report(result);
    }

    /// Pins a bookmark to the end of the interval or range on view (the latest cycle when following),
    /// and focuses its note.
    fn add_bookmark(&mut self) {
        let selected = self.selected_cycle();
        let Some(run) = &mut self.run else { return };
        let cycle = selected.unwrap_or(run.cycle());
        let index = match run.bookmarks.binary_search_by_key(&cycle, |b| b.cycle) {
            Ok(existing) => existing,
            Err(at) => {
                run.bookmarks.insert(at, Bookmark { cycle, note: String::new() });
                self.bookmarks_dirty = true;
                self.bookmarks_edited = true;
                at
            }
        };
        self.focus_bookmark = Some(index);
    }

    /// Appends the bookmarks to the run's recording if they changed. The last list in a file wins.
    fn save_bookmarks(&mut self) {
        if !std::mem::take(&mut self.bookmarks_dirty) {
            return;
        }
        let (Some(source), Some(run)) = (&self.source, &self.run) else { return };
        let payload = serde_json::to_vec(&run.bookmarks).expect("bookmarks serialize");
        let result = match source {
            Source::Live { id } => self.feed.append_live(*id, protocol::BOOKMARKS, &payload),
            Source::File { path, .. } => net::append_file(path, protocol::BOOKMARKS, &payload),
        };
        if let Err(e) = result {
            self.note(format!("could not save the bookmarks to the recording: {e}"));
        }
    }

    fn open_file(&mut self, path: PathBuf) {
        self.save_note = None;
        net::spawn_replay(self.feed.clone(), path, self.animate_replays.then_some(REPLAY_PACE));
    }

    /// Puts `path` at the top of File ▸ Open recent.
    fn remember(&mut self, path: &Path) {
        self.recent.retain(|p| !same_file(p, path));
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(RECENT);
    }

    fn settings(&self) -> Settings {
        Settings {
            recent: self.recent.clone(),
            tab: self.tab,
            notify: self.notify,
            animate_replays: self.animate_replays,
            units_metric: self.units_view.metric,
            mark_outliers: self.units_view.mark_outliers,
            diagram_overlay: self.diagram_view.overlay,
            bvh_area: self.bvh_view.area,
            bvh_color: self.bvh_view.color,
            show_changes: self.frames.show_changes,
        }
    }

    fn open_dialog(&mut self, frame: &eframe::Frame) {
        let picked = file_dialog(frame)
            .set_title("Open Arches recording")
            .add_filter("Arches recording", &["arches"])
            .add_filter("All files", &["*"])
            .pick_file();
        if let Some(path) = picked {
            self.open_file(path);
        }
    }

    fn save_dialog(&mut self, frame: &eframe::Frame) {
        let (Some(source), Some(run)) = (&self.source, &self.run) else { return };
        let picked = file_dialog(frame)
            .set_title("Save run")
            .set_file_name(default_file_name(run))
            .add_filter("Arches recording", &["arches"])
            .save_file();
        let Some(mut dest) = picked else { return };
        if dest.extension().is_none() {
            dest.set_extension("arches");
        }

        let result = match source {
            Source::Live { id } => self.feed.save_live(*id, &dest),
            Source::File { path, .. } if same_file(path, &dest) => Ok(()),
            Source::File { path, .. } => std::fs::copy(path, &dest).map(|_| ()),
        };
        let name = dest.display().to_string();
        if result.is_ok() {
            self.remember(&dest);
        }
        let note = match result {
            Ok(()) => (true, format!("saved to {name}")),
            Err(e) => (false, format!("could not save to {name}: {e}")),
        };
        self.note(note.1.clone());
        self.save_note = Some(note);
    }

    /// For a live run: whether it is still only in a temporary file, or where it is being saved.
    fn recording_state(&self) -> Option<(bool, String)> {
        let Some(Source::Live { id }) = &self.source else { return None };
        let guard = self.feed.recording.lock().unwrap();
        let recording = guard.as_ref().filter(|r| r.source == *id)?;
        let name = recording.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        Some((recording.temporary, name))
    }

    /// Logs each pending alert and, if the window is in the background, flashes it and shows a desktop notification.
    fn send_alerts(&mut self, ctx: &egui::Context) {
        let background = !ctx.input(|i| i.focused);
        for alert in std::mem::take(&mut self.alerts) {
            self.note(format!("{}: {}", alert.title, alert.body));
            if !self.notify || !background {
                continue;
            }
            let attention = if alert.critical { egui::UserAttentionType::Critical } else { egui::UserAttentionType::Informational };
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(attention));
            // showing a notification can block on the system's notification service
            std::thread::spawn(move || {
                if let Err(e) = notify_rust::Notification::new().appname("Rustic Arches").summary(&alert.title).body(&alert.body).show() {
                    eprintln!("could not show a notification: {e}");
                }
            });
        }
    }

    fn note(&mut self, message: String) {
        const KEEP: usize = 50;
        self.messages.push(message);
        if self.messages.len() > KEEP {
            self.messages.remove(0);
        }
    }

    fn handle_events(&mut self) {
        while let Ok(Tagged { source, event }) = self.rx.try_recv() {
            let active = self.source.as_ref().map(Source::id) == Some(source);
            match event {
                Event::Listening(addr) => {
                    if self.source.is_none() {
                        self.status = Status::Listening(addr.clone());
                    }
                    self.listen_addr = Some(addr);
                }
                Event::Connected { peer, file } => {
                    // the newest source takes over the view; the old run's bookmarks go to its recording first
                    self.save_bookmarks();
                    let text = match &file {
                        Some(_) => format!("file: {peer}"),
                        None => format!("live: {peer}"),
                    };
                    self.note(format!("opened {text}"));
                    self.status = Status::Connected(text);
                    self.save_note = None;
                    if let Some(path) = &file {
                        // however it was opened: menu, drop, Open recent or --replay
                        self.remember(path);
                    }
                    self.source = Some(match file {
                        Some(path) => Source::File { id: source, path },
                        None => Source::Live { id: source },
                    });
                }
                Event::Error(e) => {
                    self.note(format!("error: {e}"));
                    if matches!(self.status, Status::Starting) || (active && self.run.is_none()) {
                        self.status = Status::Failed(e);
                    }
                }
                _ if !active => {} // a replaced source still draining
                Event::Disconnected(reason) => {
                    let is_file = matches!(self.source, Some(Source::File { .. }));
                    let finished = self.run.as_ref().is_some_and(|r| r.done.is_some());
                    if !is_file && !finished {
                        let why = reason.clone().unwrap_or_else(|| "the stream ended before the run finished".to_owned());
                        let body = match &self.run {
                            Some(run) => format!("{} at cycle {}: {why}", run_name(run), si(run.cycle() as f64)),
                            None => why,
                        };
                        self.alerts.push(Alert { title: "Arches stream dropped".to_owned(), body, critical: true });
                    }
                    let text = match (reason, is_file) {
                        (Some(reason), true) => format!("could not read the whole file: {reason}"),
                        (Some(reason), false) => format!("disconnected: {reason}"),
                        (None, true) => "loaded from file".to_owned(),
                        (None, false) if finished => "run finished".to_owned(),
                        (None, false) => "stream ended before the run finished".to_owned(),
                    };
                    self.note(text.clone());
                    self.status = Status::Disconnected(text);
                }
                Event::Message(message) => self.handle_message(message),
            }
        }
    }

    fn handle_message(&mut self, message: Message) {
        match message {
            Message::Hello(hello) => {
                self.run = Some(Run::new(*hello));
                self.units_view.reset();
                self.bvh_view.reset();
                self.selection = Selection::default();
                self.frames = Frames::default();
                self.bookmarks_dirty = false;
                self.bookmarks_edited = false;
                self.focus_bookmark = None;
            }
            Message::Bookmarks(mut list) => {
                if let Some(run) = &mut self.run
                    && !self.bookmarks_edited
                {
                    list.sort_by_key(|b| b.cycle);
                    run.bookmarks = list;
                }
            }
            Message::Stats(stats) => match &mut self.run {
                Some(run) => {
                    run.ingest(*stats);
                    self.stats_at = Some(Instant::now());
                }
                None => self.note("STATS before HELLO, ignored".to_owned()),
            },
            Message::Frame(frame) => self.add_frame(frame),
            message @ (Message::Bvh(_) | Message::BvhStats(_) | Message::Mesh(_)) => {
                if let Some(run) = &mut self.run {
                    run.ingest_bvh(message);
                }
            }
            Message::Done(done) => {
                if let Some(run) = &mut self.run {
                    if matches!(self.source, Some(Source::Live { .. })) {
                        let body = format!(
                            "{}: {} cycles, frame time {:.3} ms, {} wall time",
                            run_name(run),
                            si(done.cycles as f64),
                            done.frame_time_s * 1e3,
                            duration(done.wall_time_s)
                        );
                        self.alerts.push(Alert { title: "Arches run finished".to_owned(), body, critical: false });
                    }
                    run.done = Some(done);
                }
            }
        }
    }

    fn add_frame(&mut self, frame: Frame) {
        let (width, height) = (frame.width as usize, frame.height as usize);
        let row_bytes = width * 4;
        // Arches stores rows bottom-up; the kernel does not always write alpha.
        let mut rgba = Vec::with_capacity(frame.rgba.len());
        for row in frame.rgba.chunks_exact(row_bytes).rev() {
            rgba.extend(row.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, _]| [r, g, b, 255]));
        }
        let image = ColorImage::from_rgba_unmultiplied([width, height], &rgba);
        self.frames.push(frame.cycle, image);
    }

    /// End cycle of the interval or range picked with the scrubber, or `None` when following the latest data.
    fn selected_cycle(&self) -> Option<u64> {
        let run = self.run.as_ref()?;
        if self.selection.follow {
            return None;
        }
        self.selection.cycles(&run.units).map(|(_, end)| end)
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let (color, text) = match &self.status {
                Status::Starting => (Color32::GRAY, "starting".to_owned()),
                Status::Listening(addr) => (Color32::GRAY, format!("waiting for Arches on {addr}")),
                Status::Connected(peer) => (Color32::from_rgb(80, 200, 120), format!("live: {peer}")),
                Status::Disconnected(text) => (Color32::from_rgb(230, 180, 60), text.clone()),
                Status::Failed(text) => (Color32::from_rgb(230, 80, 80), text.clone()),
            };
            ui.colored_label(color, "●");
            ui.label(text);

            match (&self.save_note, self.recording_state()) {
                (Some((false, error)), _) => {
                    ui.colored_label(Color32::from_rgb(230, 80, 80), error);
                }
                (_, Some((true, _))) => {
                    ui.weak("unsaved · Save run as… in the File menu to keep it");
                }
                (_, Some((false, name))) => {
                    ui.weak(format!("saving to {name}"));
                }
                (Some((true, saved)), None) => {
                    ui.weak(saved);
                }
                (None, None) => {}
            }

            if let Some(run) = &self.run {
                let h = &run.hello;
                ui.separator();
                ui.strong(format!("{} · {}", h.arch, h.scene));
                ui.label(format!("{} TMs × {} TPs × {} threads", h.num_tms, h.num_tps, h.num_threads));
                ui.separator();
                ui.label(format!("cycle {}", si(run.cycle() as f64)));
                if let Some(rate) = run.sim_rate_khz.last() {
                    ui.label(format!("{rate:.1} kHz simulated"));
                }
                // only while the stream is up: a dropped run will not finish
                if let (Status::Connected(_), Some(Source::Live { .. }), Some(estimate), Some(at)) = (&self.status, &self.source, run.estimate(), self.stats_at) {
                    // counts down between intervals; the estimate itself only moves when one arrives
                    let left = estimate.seconds_left - at.elapsed().as_secs_f64();
                    ui.separator();
                    ui.label(format!("≈ {} left", duration(left))).on_hover_text(format!(
                        "About {} more cycles, ending near cycle {}. Extrapolated from the thread launch rate and simulation speed over the last few intervals, including the threads still running after the last pixel is launched.",
                        si(estimate.cycles_left),
                        si(run.cycle() as f64 + estimate.cycles_left)
                    ));
                    ui.ctx().request_repaint_after(Duration::from_secs(1));
                }
            }
        });

        if let Some(run) = &self.run {
            let selection = &mut self.selection;
            let mut add = false;
            ui.horizontal(|ui| {
                selection.playback_controls(ui, run.units.intervals.len());
                add = ui.button("+ Bookmark").on_hover_text("Pin a note to the cycle on view (B). Saved with the recording.").clicked();
                progress_scrubber(ui, run, selection, self.pixel_span);
            });
            if add {
                self.add_bookmark();
            }
        }
    }

    fn bookmarks_ui(&mut self, ui: &mut Ui) {
        let Some(run) = &mut self.run else { return };
        let focus = self.focus_bookmark.take();
        let mut header = egui::CollapsingHeader::new(format!("Bookmarks ({})", run.bookmarks.len())).id_salt("bookmarks");
        if focus.is_some() {
            header = header.open(Some(true));
        }
        let (mut jump, mut remove, mut changed) = (None, None, false);
        header.show(ui, |ui| {
            if run.bookmarks.is_empty() {
                ui.weak("Press B or + Bookmark to pin a note to the cycle on view. Bookmarks are saved with the recording.");
                return;
            }
            for (i, bookmark) in run.bookmarks.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(si(bookmark.cycle as f64)).min_size(egui::vec2(56.0, 0.0))).on_hover_text(format!("View cycle {}", bookmark.cycle)).clicked() {
                        jump = Some(bookmark.cycle);
                    }
                    let remove_width = 64.0;
                    let note = ui.add(egui::TextEdit::singleline(&mut bookmark.note).hint_text("note").desired_width(ui.available_width() - remove_width));
                    if focus == Some(i) {
                        note.request_focus();
                        note.scroll_to_me(None);
                    }
                    changed |= note.changed();
                    if ui.small_button("Remove").clicked() {
                        remove = Some(i);
                    }
                });
            }
        });
        if let Some(i) = remove {
            run.bookmarks.remove(i);
            changed = true;
        }
        if changed {
            self.bookmarks_dirty = true;
            self.bookmarks_edited = true;
        }
        if let Some(cycle) = jump {
            let history = &run.units;
            self.selection.pick(history.index_at(cycle as f64), history.intervals.len(), false);
        }
    }

    fn side_panel(&mut self, ui: &mut Ui) {
        ui.heading("Framebuffer");
        let pixel = self.frames.ui(ui);
        self.pixel_span = pixel.hovered;
        self.save_frame |= pixel.save;
        if let (Some((_, end)), Some(run)) = (pixel.clicked, &self.run) {
            let history = &run.units;
            let extend = ui.input(|i| i.modifiers.shift);
            self.selection.pick(history.index_at(end as f64), history.intervals.len(), extend);
        }

        let Some(run) = &self.run else {
            ui.separator();
            ui.label("Start Arches to begin. It connects to this window automatically.");
            if let Some(addr) = &self.listen_addr {
                ui.label(format!("Listening on {addr} (Arches: --live-host / --live-port)."));
            }
            ui.label("Or open a saved run from the File menu, or drop one on this window.");
            self.message_log(ui);
            return;
        };

        ui.separator();
        summary::show(ui, run, &mut self.selection, self.baseline.as_ref());
        summary::bottlenecks(ui, run, &self.selection);

        self.bookmarks_ui(ui);
        let Some(run) = &self.run else { return };

        egui::CollapsingHeader::new("Configuration").show(ui, |ui| {
            let h = &run.hello;
            egui::Grid::new("config").num_columns(2).striped(true).show(ui, |ui| {
                row(ui, "Core clock", format!("{:.0} MHz", h.core_clock_hz / 1e6));
                row(ui, "DRAM clock", format!("{:.0} MHz", h.dram_clock_hz / 1e6));
                row(ui, "Partitions", h.num_partitions.to_string());
                row(ui, "Framebuffer", format!("{}×{}", h.framebuffer_width, h.framebuffer_height));
                row(ui, "Logging interval", format!("{} cycles", h.logging_interval));
                for (name, c) in [("L1d$", &h.l1d), ("L2$", &h.l2), ("L3$", &h.l3)] {
                    row(
                        ui,
                        name,
                        format!(
                            "{}× {}B, {}-way, {} slices × {} banks, {} MSHRs, {} clk",
                            c.units,
                            si(c.size as f64),
                            c.associativity,
                            c.slices,
                            c.banks,
                            c.mshrs,
                            c.latency
                        ),
                    );
                }
            });
        });

        self.message_log(ui);
    }

    fn message_log(&self, ui: &mut Ui) {
        if self.messages.is_empty() {
            return;
        }
        egui::CollapsingHeader::new("Log").show(ui, |ui| {
            for message in self.messages.iter().rev() {
                ui.small(message);
            }
        });
    }

    fn central(&mut self, ui: &mut Ui) {
        let Some(run) = &self.run else {
            ui.centered_and_justified(|ui| ui.label("Waiting for a simulation…"));
            return;
        };

        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Charts, "Charts");
            // Units and Architecture are hidden for now; still reachable with --tab
            ui.selectable_value(&mut self.tab, Tab::Summary, "Summary");
            if run.hello.has_bvh != 0 || run.bvh.is_some() {
                ui.selectable_value(&mut self.tab, Tab::Bvh, "BVH");
            }
        });
        ui.separator();

        match self.tab {
            Tab::Charts => {
                let history = &run.units;
                self.selection.update(history);
                // a single interval is marked at its end, a range at both ends
                let markers: Vec<f64> = match (self.selection.cycles(history), self.selection.range()) {
                    (Some((start, end)), Some(_)) => vec![start as f64, end as f64],
                    (Some((_, end)), None) => vec![end as f64],
                    (None, _) => Vec::new(),
                };
                if let Some(cycle) = Self::charts(ui, run, self.baseline.as_ref(), &markers) {
                    let extend = ui.input(|i| i.modifiers.shift);
                    self.selection.pick(history.index_at(cycle), history.intervals.len(), extend);
                }
            }
            Tab::Units => {
                egui::ScrollArea::vertical().show(ui, |ui| self.units_view.show(ui, run, &mut self.selection));
            }
            Tab::Architecture => self.diagram_view.show(ui, run, &mut self.selection),
            Tab::Summary => memory_chart::show(ui, run, &mut self.selection, self.baseline.as_ref()),
            Tab::Bvh => self.bvh_view.show(ui, run, &mut self.selection, self.render_state.as_ref()),
        }
    }

    /// `markers`: cycles marking the selection, drawn as vertical lines. Returns the cycle clicked in a chart.
    fn charts(ui: &mut Ui, run: &Run, baseline: Option<&Baseline>, markers: &[f64]) -> Option<f64> {
        let mut clicked = None;
        let bookmarks: Vec<f64> = run.bookmarks.iter().map(|b| b.cycle as f64).collect();
        let markers = &Marks { selection: markers, bookmarks: &bookmarks };
        let base_charts = baseline.map(|b| chart_specs(&b.run));
        egui::ScrollArea::vertical().show(ui, |ui| {
            if let Some(baseline) = baseline {
                ui.horizontal(|ui| {
                    ui.weak("Dashed lines:");
                    ui.label(format!("{} ({})", baseline.name, run_name(&baseline.run)));
                    ui.weak("· Stop comparing in the File menu hides them");
                });
            }
            ui.columns(2, |cols| {
                for spec in chart_specs(run) {
                    let base = base_charts.as_ref().and_then(|b| b.iter().find(|s| s.title == spec.title)).map_or(&[][..], |s| &s.lines[..]);
                    clicked = clicked.or(chart(&mut cols[spec.column], markers, spec.title, spec.unit, &spec.lines, base));
                }
            });
        });
        clicked
    }
}

impl eframe::App for ArchesApp {
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_events();
        self.receive_baseline();
        self.send_alerts(&ctx);

        // before the views read the selection this frame
        if let Some(run) = &self.run {
            let n = run.units.intervals.len();
            self.selection.keys(&ctx, n);
            let typing = ctx.memory(|m| m.focused().is_some());
            if !typing && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::B)) {
                self.add_bookmark();
            }
            if self.selection.advance(ctx.input(|i| i.stable_dt).min(0.1), n) {
                ctx.request_repaint();
            }
        }

        let can_save = self.source.is_some() && self.run.is_some();
        for result in snapshot::receive(&ctx) {
            self.report(result.map(|path| format!("saved {}", path.display())));
        }

        let mut open = ctx.input_mut(|i| i.consume_shortcut(&OPEN));
        let (mut export_series, mut export_units, mut export_bvh) = (false, false, false);
        let mut reopen = None;
        let mut save = ctx.input_mut(|i| i.consume_shortcut(&SAVE)) && can_save;
        let mut compare = false;
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());

        egui::Panel::top("status").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    open |= ui.add(egui::Button::new("Open recording…").shortcut_text(ui.ctx().format_shortcut(&OPEN))).clicked();
                    ui.menu_button("Open recent", |ui| {
                        if self.recent.is_empty() {
                            ui.weak("No recordings yet");
                        }
                        for path in &self.recent {
                            let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                            let button = ui
                                .add_enabled(path.exists(), egui::Button::new(name))
                                .on_hover_text(path.display().to_string())
                                .on_disabled_hover_text(format!("{} (not found)", path.display()));
                            if button.clicked() {
                                reopen = Some(path.clone());
                            }
                        }
                        if !self.recent.is_empty() {
                            ui.separator();
                            if ui.button("Clear list").clicked() {
                                self.recent.clear();
                            }
                        }
                    });
                    save |= ui.add_enabled(can_save, egui::Button::new("Save run as…").shortcut_text(ui.ctx().format_shortcut(&SAVE))).clicked();
                    ui.menu_button("Export", |ui| {
                        let has_run = self.run.is_some();
                        export_series |= ui
                            .add_enabled(has_run, egui::Button::new("Time series…"))
                            .on_hover_text("Every chart's series, one row per logging interval, as CSV or JSON (by file extension)")
                            .clicked();
                        export_units |= ui
                            .add_enabled(has_run, egui::Button::new("Per-unit data on view…"))
                            .on_hover_text("Every heatmap metric and raw counter of every unit, over the interval or range on view, as CSV or JSON")
                            .clicked();
                        let has_bvh = self.run.as_ref().is_some_and(|r| r.bvh.is_some());
                        export_bvh |= ui
                            .add_enabled(has_bvh, egui::Button::new("BVH data on view…"))
                            .on_hover_text(
                                "Every BVH node with its counters summed like the treemap's (from the start of the frame to the interval on view, or over a picked range), as CSV.                                  JSON also holds each finished pixel's cost and each traced ray's node-visit sequence",
                            )
                            .clicked();
                        ui.separator();
                        ui.weak("Right-click a chart or heatmap to export it as PNG or SVG, or the framebuffer to save it as PNG");
                    });
                    ui.separator();
                    let label = if self.loading_baseline.is_some() { "Reading the baseline…" } else { "Compare with recording…" };
                    compare |= ui
                        .add_enabled(self.loading_baseline.is_none(), egui::Button::new(label))
                        .on_hover_text("Load a second run as a baseline: its charts are drawn dashed under this run's, and its figures join the Summary")
                        .clicked();
                    if ui.add_enabled(self.baseline.is_some(), egui::Button::new("Stop comparing")).clicked() {
                        self.baseline = None;
                    }
                    ui.separator();
                    ui.checkbox(&mut self.notify, "Notify when a live run ends")
                        .on_hover_text("When the window is in the background: a desktop notification and a taskbar flash when a run finishes or its stream drops");
                    ui.checkbox(&mut self.animate_replays, "Animate replays")
                        .on_hover_text("Play recordings back one logging interval at a time instead of loading them at once");
                    ui.separator();
                    if ui.button("Quit").clicked() {
                        ui.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
            ui.add_space(4.0);
            self.top_bar(ui);
            ui.add_space(4.0);
        });

        // after the top bar, whose scrubber may have changed the selection
        self.frames.show_at(&ctx, self.selected_cycle());

        // native dialogs block, so run them after the menu has closed
        if open {
            self.open_dialog(frame);
        } else if save {
            self.save_dialog(frame);
        } else if compare {
            self.compare_dialog(frame, &ctx);
        } else if export_series || export_units || export_bvh {
            let what = if export_units { Export::Units } else if export_bvh { Export::Bvh } else { Export::Series };
            self.export_dialog(frame, what);
        } else if let Some(path) = reopen.or(dropped) {
            self.open_file(path);
        }

        if hovering_files {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop-overlay")));
            painter.rect_filled(screen, 0.0, Color32::from_black_alpha(180));
            painter.text(screen.center(), egui::Align2::CENTER_CENTER, "Drop a recording to open it", egui::FontId::proportional(28.0), Color32::WHITE);
        }
        egui::Panel::left("frame").resizable(true).default_size(440.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.side_panel(ui));
        });
        egui::CentralPanel::default().show(ui, |ui| self.central(ui));

        // asked for from right-click menus while drawing
        if let Some(request) = snapshot::take_request(&ctx) {
            self.chart_dialog(frame, &ctx, request);
        }
        if std::mem::take(&mut self.save_frame) {
            self.frame_dialog(frame);
        }

        // not while a note is being typed, which would append a list per keystroke
        if self.bookmarks_dirty && ctx.memory(|m| m.focused().is_none()) {
            self.save_bookmarks();
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.settings());
    }

    fn on_exit(&mut self) {
        self.save_bookmarks();
        // an unsaved live run only exists in a temporary file
        self.feed.discard_recording();
    }
}

/// e.g. "TRaX · sponza"
fn run_name(run: &Run) -> String {
    format!("{} · {}", run.hello.arch, run.hello.scene)
}

/// e.g. "45s", "2m 05s", "1h 02m".
fn duration(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
    }
}

/// e.g. "trax-sponza-256x256.arches"
fn default_file_name(run: &Run) -> String {
    format!("{}.arches", file_stem(run))
}

/// e.g. "trax-sponza-256x256"
fn file_stem(run: &Run) -> String {
    let h = &run.hello;
    let name = format!("{}-{}-{}x{}", h.arch, h.scene, h.framebuffer_width, h.framebuffer_height);
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c.to_ascii_lowercase() } else { '_' }).collect()
}

/// A file dialog owned by the app window, so it stays in front of it and blocks it like any modal dialog.
fn file_dialog(frame: &eframe::Frame) -> rfd::FileDialog {
    rfd::FileDialog::new().set_parent(frame)
}

fn png_dialog(frame: &eframe::Frame, name: &str) -> Option<PathBuf> {
    let mut path = file_dialog(frame).set_title("Save as PNG").set_file_name(name).add_filter("PNG image", &["png"]).save_file()?;
    if path.extension().is_none() {
        path.set_extension("png");
    }
    Some(path)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Threads-launched progress bar spanning the run so far in cycles, doubling as a
/// scrubber: click or drag to pick the interval the Units, Architecture and Charts tabs show.
/// `pixel_span`: cycles in which the hovered framebuffer pixel was first written, marked on the bar.
fn progress_scrubber(ui: &mut Ui, run: &Run, selection: &mut Selection, pixel_span: Option<(u64, u64)>) {
    let history = &run.units;
    let intervals = &history.intervals;
    let n = intervals.len();
    selection.update(history);

    let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    let sense = if n > 0 { egui::Sense::click_and_drag() } else { egui::Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    let end = run.cycle().max(1) as f64;
    let to_x = |cycle: f64| rect.left() + rect.width() * (cycle / end).clamp(0.0, 1.0) as f32;
    let to_cycle = |x: f32| ((x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64 * end;

    selection.pointer(ui, &response, n, |x| history.index_at(to_cycle(x)));

    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    painter.rect_filled(rect, visuals.widgets.inactive.corner_radius, visuals.extreme_bg_color);

    // drawn like an ordinary progress bar, although x is cycles rather than % launched
    let filled = egui::Rect::from_x_y_ranges(rect.left()..=rect.left() + rect.width() * run.launch_progress(), rect.y_range());
    painter.rect_filled(filled, visuals.widgets.inactive.corner_radius, visuals.selection.bg_fill);

    let span = selection.cycles(history);
    if let Some((start, end)) = span {
        let color = visuals.strong_text_color();
        let x1 = to_x(end as f64);
        let x0 = to_x(start as f64).min(x1 - 2.0);
        painter.rect_filled(egui::Rect::from_x_y_ranges(x0..=x1, rect.y_range()), 0.0, color.gamma_multiply(0.3));
        if selection.range().is_some() {
            painter.vline(x0, rect.y_range(), egui::Stroke::new(1.5, color));
        }
        // the handle sits on the end that moves
        let x = intervals.get(selection.selected).map_or(x1, |i| to_x(i.cycle as f64));
        painter.vline(x, rect.y_range(), egui::Stroke::new(1.5, color));
        let top = rect.top();
        painter.add(egui::Shape::convex_polygon(vec![egui::pos2(x - 5.0, top), egui::pos2(x + 5.0, top), egui::pos2(x, top + 6.0)], color, egui::Stroke::NONE));
    }

    if let Some((start, end)) = pixel_span {
        let x1 = to_x(end as f64);
        let x0 = to_x(start as f64).min(x1 - 2.0);
        let band = egui::Rect::from_x_y_ranges(x0..=x1, rect.bottom() - 5.0..=rect.bottom());
        painter.rect_filled(band, 0.0, Color32::from_rgb(230, 40, 200));
    }

    // flags on the top edge
    for bookmark in &run.bookmarks {
        let x = to_x(bookmark.cycle as f64);
        let top = rect.top();
        painter.vline(x, rect.y_range(), egui::Stroke::new(1.5, BOOKMARK));
        painter.add(egui::Shape::convex_polygon(vec![egui::pos2(x, top), egui::pos2(x + 7.0, top + 3.5), egui::pos2(x, top + 7.0)], BOOKMARK, egui::Stroke::NONE));
    }

    let mut text = match run.done {
        Some(_) => "done".to_owned(),
        None => format!("{:.0}% threads launched", run.launch_progress() * 100.0),
    };
    if selection.whole_run {
        text += " · viewing the whole run";
    } else if let Some((start, end)) = span.filter(|_| !selection.follow || selection.range().is_some()) {
        text += &format!(" · viewing cycles {}–{}", si(start as f64), si(end as f64));
    }
    painter.text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::TextStyle::Button.resolve(ui.style()), visuals.text_color());

    if let Some(pos) = response.hover_pos() {
        let hint = if n > 0 { " · click or drag to view this interval, shift-drag for a range · arrow keys step, Space plays" } else { "" };
        let near = run.bookmarks.iter().filter(|b| (to_x(b.cycle as f64) - pos.x).abs() <= 4.0).min_by_key(|b| (to_x(b.cycle as f64) - pos.x).abs() as u32);
        let text = match near {
            Some(b) if b.note.is_empty() => format!("Bookmark at cycle {}", si(b.cycle as f64)),
            Some(b) => format!("Bookmark at cycle {}: {}", si(b.cycle as f64), b.note),
            None => format!("cycle {}{hint}", si(to_cycle(pos.x))),
        };
        response.on_hover_text_at_pointer(text);
    }
}

/// Cycles marked with vertical lines in every chart.
struct Marks<'a> {
    selection: &'a [f64],
    bookmarks: &'a [f64],
}

/// One chart of the Charts tab, for one run.
struct ChartSpec<'a> {
    column: usize,
    title: &'static str,
    unit: &'static str,
    lines: Vec<(&'static str, &'a Series)>,
}

fn chart_specs(run: &Run) -> Vec<ChartSpec<'_>> {
    let spec = |column, title, unit, lines| ChartSpec { column, title, unit, lines };
    let mut specs = vec![
        spec(0, "Bandwidth utilization", "% of peak", vec![("DRAM", &run.bandwidth_util[0]), ("L3$", &run.bandwidth_util[1]), ("L2$", &run.bandwidth_util[2]), ("L1d$", &run.bandwidth_util[3])]),
        spec(1, "DRAM read bandwidth", "GB/s", vec![("DRAM", &run.dram_gbps)]),
        spec(0, "Hit rate", "%", levels(&run.hit_rate).to_vec()),
        spec(1, "Half-miss rate", "%", levels(&run.half_miss_rate).to_vec()),
        spec(0, "MSHR stalls", "% of bank-cycles", levels(&run.mshr_stall_rate).to_vec()),
        spec(1, "Instructions per cycle (chip)", "IPC", vec![("IPC", &run.ipc)]),
    ];
    if run.hello.has_rt_core != 0 {
        specs.push(spec(0, "Ray throughput", "MRays/s", vec![("RT core", &run.mrays_per_s)]));
    }
    specs.push(spec(1, "Simulation speed", "kHz", vec![("rate", &run.sim_rate_khz)]));
    specs
}

/// Returns the cycle clicked, if the chart was clicked. `baseline`: the same lines of the run compared against.
fn chart(ui: &mut Ui, markers: &Marks, title: &str, unit: &str, lines: &[(&str, &Series)], baseline: &[(&str, &Series)]) -> Option<f64> {
    let chart = ui.vertical(|ui| {
        ui.label(RichText::new(title).strong());
        Plot::new(title)
            .height(200.0)
            .legend(Legend::default())
            .link_axis("cycles", [true, false])
            .link_cursor("cycles", [true, false])
            .include_y(0.0)
            .allow_scroll(false)
            .y_axis_label(unit)
            // cycle labels like "80k" are short; egui_plot's default 60 px minimum spacing
            // hid them whenever the 10k ticks landed just under it
            .custom_x_axes(vec![egui_plot::AxisHints::new_x().formatter(|mark, _| si(mark.value)).label_spacing(32.0..=48.0)])
            .show(ui, |plot| {
                // unnamed, so the legend lists each unit once
                for &(name, series) in baseline {
                    plot.line(Line::new("", PlotPoints::Borrowed(&series.0)).color(series_color(name).gamma_multiply(0.8)).style(LineStyle::dashed_loose()));
                }
                // a level the architecture lacks (usually L3) has no points: leave it out of the legend
                for &(name, series) in lines.iter().filter(|(_, s)| !s.0.is_empty()) {
                    plot.line(Line::new(name, PlotPoints::Borrowed(&series.0)).color(series_color(name)));
                }
                // unnamed, so they stay out of the legend
                for &cycle in markers.selection {
                    plot.vline(VLine::new("", cycle).color(Color32::GRAY));
                }
                for &cycle in markers.bookmarks {
                    plot.vline(VLine::new("", cycle).color(BOOKMARK));
                }
                plot.response().clicked().then(|| plot.pointer_coordinate().map(|p| p.x)).flatten()
            })
    });
    // the PNG takes in the title and axes too
    snapshot::menu(ui, &chart.inner.response, chart.response.rect, title);
    ui.add_space(8.0);
    chart.inner.inner
}

/// Fixed color per unit so the same unit reads the same in every chart.
pub fn series_color(name: &str) -> Color32 {
    match name {
        "DRAM" => Color32::from_rgb(230, 90, 80),
        "L3$" => Color32::from_rgb(120, 200, 90),
        "L2$" => Color32::from_rgb(90, 150, 240),
        "L1d$" => Color32::from_rgb(240, 170, 60),
        _ => Color32::from_rgb(190, 140, 230),
    }
}

fn levels(series: &[Series; 3]) -> [(&'static str, &Series); 3] {
    [(CACHE_LEVELS[0], &series[0]), (CACHE_LEVELS[1], &series[1]), (CACHE_LEVELS[2], &series[2])]
}

/// The cumulative instruction mix, its rows split across two side-by-side tables.
pub fn instruction_table(ui: &mut Ui, run: &Run) {
    let mix = run.instruction_mix();
    if mix.is_empty() {
        return;
    }
    let total_issued: u64 = mix.iter().map(|m| m.1).sum();

    ui.label(RichText::new("Instruction mix (cumulative)").strong());
    let half = mix.len().div_ceil(2);
    ui.columns(2, |cols| {
        for (i, (col, rows)) in cols.iter_mut().zip(mix.chunks(half)).enumerate() {
            egui::Grid::new(("instr_mix", i)).num_columns(5).striped(true).min_col_width(60.0).show(col, |ui| {
                for header in ["Type", "Issued", "Share", "Resource stalls", "Data stalls"] {
                    ui.strong(header);
                }
                ui.end_row();
                for &(ref name, issued, resource, data) in rows {
                    ui.label(*name);
                    ui.label(si(issued as f64));
                    let share = issued as f32 / total_issued.max(1) as f32;
                    ui.add(egui::ProgressBar::new(share).desired_width(100.0).text(format!("{:.1}%", share * 100.0)));
                    ui.label(si(resource as f64));
                    ui.label(si(data as f64));
                    ui.end_row();
                }
            });
        }
    });
}

fn row(ui: &mut Ui, label: &str, value: String) {
    ui.label(label);
    ui.label(value);
    ui.end_row();
}

/// Formats with an SI suffix: 1234567 -> "1.23M".
pub fn si(value: f64) -> String {
    let abs = value.abs();
    let (scaled, suffix) = if abs >= 1e12 {
        (value / 1e12, "T")
    } else if abs >= 1e9 {
        (value / 1e9, "G")
    } else if abs >= 1e6 {
        (value / 1e6, "M")
    } else if abs >= 1e3 {
        (value / 1e3, "k")
    } else {
        return format!("{value:.0}");
    };
    format!("{scaled:.3}{suffix}").replace(".000", "")
}
