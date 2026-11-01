use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, Key, KeyboardShortcut, Modifiers, RichText, Ui};
use egui_plot::{Legend, Line, Plot, PlotPoints, VLine};

use crate::model::{CACHE_LEVELS, Run, Series};
use crate::net::{self, Event, Feed, Tagged};
use crate::protocol::{Frame, Message};
use crate::diagram::DiagramView;
use crate::frames::Frames;
use crate::memory_chart;
use crate::selection::Selection;
use crate::units_view::UnitsView;

const OPEN: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::O);
const SAVE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::S);
/// Delay per logging interval when "Animate replays" is on.
const REPLAY_PACE: Duration = Duration::from_millis(20);

/// A live run finished or its stream dropped, to tell the user about when they are not looking.
struct Alert {
    title: String,
    body: String,
    critical: bool,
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
    /// Desktop notification and taskbar flash when a live run ends while the window is in the background.
    notify: bool,
    alerts: Vec<Alert>,
    /// When the latest STATS arrived, to count the time remaining down between intervals.
    stats_at: Option<Instant>,
    tab: Tab,
    units_view: UnitsView,
    diagram_view: DiagramView,
    /// Interval shown by the Units and Architecture tabs.
    selection: Selection,
}

#[derive(PartialEq)]
pub enum Tab {
    Charts,
    Units,
    Architecture,
    Summary,
}

impl ArchesApp {
    pub fn new(rx: Receiver<Tagged>, feed: Feed, tab: Tab) -> Self {
        Self {
            rx,
            feed,
            status: Status::Starting,
            listen_addr: None,
            source: None,
            run: None,
            frames: Frames::default(),
            pixel_span: None,
            messages: Vec::new(),
            save_note: None,
            animate_replays: false,
            notify: true,
            alerts: Vec::new(),
            stats_at: None,
            tab,
            units_view: UnitsView::default(),
            diagram_view: DiagramView::default(),
            selection: Selection::default(),
        }
    }

    fn open_file(&mut self, path: PathBuf) {
        self.save_note = None;
        net::spawn_replay(self.feed.clone(), path, self.animate_replays.then_some(REPLAY_PACE));
    }

    fn open_dialog(&mut self) {
        let picked = rfd::FileDialog::new()
            .set_title("Open Arches recording")
            .add_filter("Arches recording", &["arches"])
            .add_filter("All files", &["*"])
            .pick_file();
        if let Some(path) = picked {
            self.open_file(path);
        }
    }

    fn save_dialog(&mut self) {
        let (Some(source), Some(run)) = (&self.source, &self.run) else { return };
        let picked = rfd::FileDialog::new()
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
                    // the newest source takes over the view
                    let text = match &file {
                        Some(_) => format!("file: {peer}"),
                        None => format!("live: {peer}"),
                    };
                    self.note(format!("opened {text}"));
                    self.status = Status::Connected(text);
                    self.save_note = None;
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
                self.units_view = UnitsView::default();
                self.selection = Selection::default();
                self.frames = Frames::default();
            }
            Message::Stats(stats) => match &mut self.run {
                Some(run) => {
                    run.ingest(*stats);
                    self.stats_at = Some(Instant::now());
                }
                None => self.note("STATS before HELLO, ignored".to_owned()),
            },
            Message::Frame(frame) => self.add_frame(frame),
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
                    ui.weak("unsaved · File ▸ Save run as… to keep it");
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
            ui.horizontal(|ui| {
                selection.playback_controls(ui, run.units.intervals.len());
                progress_scrubber(ui, run, selection, self.pixel_span);
            });
        }
    }

    fn side_panel(&mut self, ui: &mut Ui) {
        ui.heading("Framebuffer");
        let pixel = self.frames.ui(ui);
        self.pixel_span = pixel.hovered;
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
            ui.label("Or open a saved run with File ▸ Open recording…, or drop one on this window.");
            self.message_log(ui);
            return;
        };

        ui.separator();
        egui::CollapsingHeader::new("Summary").default_open(true).show(ui, |ui| {
            egui::Grid::new("summary").num_columns(2).striped(true).show(ui, |ui| {
                let t = &run.totals;
                let cycles = run.cycle().max(1) as f64;
                let seconds = cycles / run.hello.core_clock_hz;
                row(ui, "Intervals", run.intervals.to_string());
                row(ui, "Simulated time", format!("{:.3} ms", seconds * 1e3));
                row(ui, "Avg IPC (chip)", format!("{:.1}", run.issued.iter().sum::<u64>() as f64 / cycles));
                row(ui, "DRAM read", format!("{} B ({:.1} GB/s)", si(t.dram_bytes_read as f64), t.dram_bytes_read as f64 / seconds / 1e9));
                for (level, name) in CACHE_LEVELS.iter().enumerate() {
                    let log = &t.caches[level];
                    let total = log.accesses().max(1) as f64;
                    row(
                        ui,
                        &format!("{name} hit / half / miss"),
                        format!(
                            "{:.1}% / {:.1}% / {:.1}%",
                            100.0 * log.hits as f64 / total,
                            100.0 * log.half_misses as f64 / total,
                            100.0 * log.misses as f64 / total
                        ),
                    );
                }
                if run.hello.has_rt_core != 0 {
                    row(ui, "Rays", si(t.rays as f64));
                }
                if let Some(done) = &run.done {
                    row(ui, "Frame time", format!("{:.3} ms", done.frame_time_s * 1e3));
                    row(ui, "MRays/s", format!("{:.0}", done.rays as f64 / done.frame_time_s / 1e6));
                    // Arches reports 0 W when no power model is configured
                    if let Some(power) = done.power_w.filter(|&p| p > 0.0) {
                        row(ui, "Power", format!("{power:.2} W"));
                    }
                    if let Some(energy) = done.energy_j.filter(|&e| e > 0.0) {
                        row(ui, "Energy", format!("{:.2} mJ", energy * 1e3));
                    }
                    row(ui, "Wall time", format!("{:.0} s", done.wall_time_s));
                }
            });
        });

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
            ui.selectable_value(&mut self.tab, Tab::Units, "Units");
            ui.selectable_value(&mut self.tab, Tab::Architecture, "Architecture");
            ui.selectable_value(&mut self.tab, Tab::Summary, "Summary");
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
                if let Some(cycle) = Self::charts(ui, run, &markers) {
                    let extend = ui.input(|i| i.modifiers.shift);
                    self.selection.pick(history.index_at(cycle), history.intervals.len(), extend);
                }
            }
            Tab::Units => {
                egui::ScrollArea::vertical().show(ui, |ui| self.units_view.show(ui, run, &mut self.selection));
            }
            Tab::Architecture => self.diagram_view.show(ui, run, &mut self.selection),
            Tab::Summary => memory_chart::show(ui, run, &mut self.selection),
        }
    }

    /// `markers`: cycles marking the selection, drawn as vertical lines. Returns the cycle clicked in a chart.
    fn charts(ui: &mut Ui, run: &Run, markers: &[f64]) -> Option<f64> {
        let mut clicked = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.columns(2, |cols| {
                clicked = chart(
                    &mut cols[0],
                    markers,
                    "Bandwidth utilization",
                    "% of peak",
                    &[("DRAM", &run.bandwidth_util[0]), ("L3$", &run.bandwidth_util[1]), ("L2$", &run.bandwidth_util[2]), ("L1d$", &run.bandwidth_util[3])],
                );
                clicked = clicked.or(chart(&mut cols[1], markers, "DRAM read bandwidth", "GB/s", &[("DRAM", &run.dram_gbps)]));

                clicked = clicked.or(chart(&mut cols[0], markers, "Hit rate", "%", &levels(&run.hit_rate)));
                clicked = clicked.or(chart(&mut cols[1], markers, "Half-miss rate", "%", &levels(&run.half_miss_rate)));

                clicked = clicked.or(chart(&mut cols[0], markers, "MSHR stalls", "% of bank-cycles", &levels(&run.mshr_stall_rate)));
                clicked = clicked.or(chart(&mut cols[1], markers, "Instructions per cycle (chip)", "IPC", &[("IPC", &run.ipc)]));

                if run.hello.has_rt_core != 0 {
                    clicked = clicked.or(chart(&mut cols[0], markers, "Ray throughput", "MRays/s", &[("RT core", &run.mrays_per_s)]));
                }
                clicked = clicked.or(chart(&mut cols[1], markers, "Simulation speed", "kHz", &[("rate", &run.sim_rate_khz)]));
            });

            ui.add_space(8.0);
            instruction_table(ui, run);
        });
        clicked
    }
}

impl eframe::App for ArchesApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_events();
        self.send_alerts(&ctx);

        // before the views read the selection this frame
        if let Some(run) = &self.run {
            let n = run.units.intervals.len();
            self.selection.keys(&ctx, n);
            if self.selection.advance(ctx.input(|i| i.stable_dt).min(0.1), n) {
                ctx.request_repaint();
            }
        }

        let can_save = self.source.is_some() && self.run.is_some();
        let mut open = ctx.input_mut(|i| i.consume_shortcut(&OPEN));
        let mut save = ctx.input_mut(|i| i.consume_shortcut(&SAVE)) && can_save;
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());

        egui::Panel::top("status").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    open |= ui.add(egui::Button::new("Open recording…").shortcut_text(ui.ctx().format_shortcut(&OPEN))).clicked();
                    save |= ui.add_enabled(can_save, egui::Button::new("Save run as…").shortcut_text(ui.ctx().format_shortcut(&SAVE))).clicked();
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
            self.open_dialog();
        } else if save {
            self.save_dialog();
        } else if let Some(path) = dropped {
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
    }

    fn on_exit(&mut self) {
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
    let h = &run.hello;
    let name = format!("{}-{}-{}x{}", h.arch, h.scene, h.framebuffer_width, h.framebuffer_height);
    let clean: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c.to_ascii_lowercase() } else { '_' }).collect();
    format!("{clean}.arches")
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
        response.on_hover_text_at_pointer(format!("cycle {}{hint}", si(to_cycle(pos.x))));
    }
}

/// Returns the cycle clicked, if the chart was clicked.
fn chart(ui: &mut Ui, markers: &[f64], title: &str, unit: &str, lines: &[(&str, &Series)]) -> Option<f64> {
    ui.label(RichText::new(title).strong());
    let clicked = Plot::new(title)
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
            for &(name, series) in lines {
                plot.line(Line::new(name, PlotPoints::Borrowed(&series.0)).color(series_color(name)));
            }
            for &cycle in markers {
                plot.vline(VLine::new("selection", cycle).color(Color32::GRAY));
            }
            plot.response().clicked().then(|| plot.pointer_coordinate().map(|p| p.x)).flatten()
        })
        .inner;
    ui.add_space(8.0);
    clicked
}

/// Fixed color per unit so the same unit reads the same in every chart.
fn series_color(name: &str) -> Color32 {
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

fn instruction_table(ui: &mut Ui, run: &Run) {
    let mix = run.instruction_mix();
    if mix.is_empty() {
        return;
    }
    let total_issued: u64 = mix.iter().map(|m| m.1).sum();

    ui.label(RichText::new("Instruction mix (cumulative)").strong());
    egui::Grid::new("instr_mix").num_columns(5).striped(true).min_col_width(80.0).show(ui, |ui| {
        for header in ["Type", "Issued", "Share", "Resource stalls", "Data stalls"] {
            ui.strong(header);
        }
        ui.end_row();
        for (name, issued, resource, data) in mix {
            ui.label(name);
            ui.label(si(issued as f64));
            let share = issued as f32 / total_issued.max(1) as f32;
            ui.add(egui::ProgressBar::new(share).desired_width(120.0).text(format!("{:.1}%", share * 100.0)));
            ui.label(si(resource as f64));
            ui.label(si(data as f64));
            ui.end_row();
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
