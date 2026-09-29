use std::sync::mpsc::Receiver;

use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle, TextureOptions, Ui};
use egui_plot::{Legend, Line, Plot, PlotPoints};

use crate::model::{CACHE_LEVELS, Run, Series};
use crate::net::Event;
use crate::protocol::{Frame, Message};
use crate::units_view::UnitsView;

enum Status {
    Starting,
    Listening(String),
    Connected(String),
    Disconnected(String),
    Failed(String),
}

struct FrameView {
    texture: TextureHandle,
    cycle: u64,
}

pub struct ArchesApp {
    rx: Receiver<Event>,
    status: Status,
    listen_addr: Option<String>,
    run: Option<Run>,
    frame: Option<FrameView>,
    messages: Vec<String>,
    tab: Tab,
    units_view: UnitsView,
}

#[derive(PartialEq)]
enum Tab {
    Charts,
    Units,
}

impl ArchesApp {
    pub fn new(rx: Receiver<Event>) -> Self {
        Self {
            rx,
            status: Status::Starting,
            listen_addr: None,
            run: None,
            frame: None,
            messages: Vec::new(),
            tab: Tab::Charts,
            units_view: UnitsView::default(),
        }
    }

    fn note(&mut self, message: String) {
        const KEEP: usize = 50;
        self.messages.push(message);
        if self.messages.len() > KEEP {
            self.messages.remove(0);
        }
    }

    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Listening(addr) => {
                    self.status = Status::Listening(addr.clone());
                    self.listen_addr = Some(addr);
                }
                Event::Connected(peer) => {
                    self.note(format!("connected: {peer}"));
                    self.status = Status::Connected(peer);
                }
                Event::Disconnected(reason) => {
                    let text = match reason {
                        Some(reason) => format!("disconnected: {reason}"),
                        None => "stream ended".to_owned(),
                    };
                    self.note(text.clone());
                    self.status = Status::Disconnected(text);
                }
                Event::Error(e) => {
                    self.note(format!("error: {e}"));
                    if matches!(self.status, Status::Starting) {
                        self.status = Status::Failed(e);
                    }
                }
                Event::Message(message) => self.handle_message(ctx, message),
            }
        }
    }

    fn handle_message(&mut self, ctx: &egui::Context, message: Message) {
        match message {
            Message::Hello(hello) => {
                self.run = Some(Run::new(*hello));
                self.units_view = UnitsView::default();
                self.frame = None;
            }
            Message::Stats(stats) => match &mut self.run {
                Some(run) => run.ingest(*stats),
                None => self.note("STATS before HELLO, ignored".to_owned()),
            },
            Message::Frame(frame) => self.show_frame(ctx, frame),
            Message::Done(done) => {
                if let Some(run) = &mut self.run {
                    run.done = Some(done);
                }
            }
        }
    }

    fn show_frame(&mut self, ctx: &egui::Context, frame: Frame) {
        let (width, height) = (frame.width as usize, frame.height as usize);
        let row_bytes = width * 4;
        // Arches stores rows bottom-up; the kernel does not always write alpha.
        let mut rgba = Vec::with_capacity(frame.rgba.len());
        for row in frame.rgba.chunks_exact(row_bytes).rev() {
            rgba.extend(row.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, _]| [r, g, b, 255]));
        }
        let image = ColorImage::from_rgba_unmultiplied([width, height], &rgba);

        match &mut self.frame {
            Some(view) => {
                view.texture.set(image, TextureOptions::NEAREST);
                view.cycle = frame.cycle;
            }
            None => {
                let texture = ctx.load_texture("framebuffer", image, TextureOptions::NEAREST);
                self.frame = Some(FrameView { texture, cycle: frame.cycle });
            }
        }
    }

    fn top_bar(&self, ui: &mut Ui) {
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
            }
        });

        if let Some(run) = &self.run {
            let label = if run.done.is_some() { "done".to_owned() } else { "threads launched".to_owned() };
            ui.add(egui::ProgressBar::new(run.launch_progress()).show_percentage().text(label));
        }
    }

    fn side_panel(&self, ui: &mut Ui) {
        ui.heading("Framebuffer");
        match &self.frame {
            Some(view) => {
                ui.add(egui::Image::new(&view.texture).shrink_to_fit());
                ui.label(format!("snapshot at cycle {}", si(view.cycle as f64)));
            }
            None => {
                ui.label("no frame yet (every live-frame-interval logging intervals)");
            }
        }

        let Some(run) = &self.run else {
            ui.separator();
            ui.label("Start Arches to begin. It connects to this window automatically.");
            if let Some(addr) = &self.listen_addr {
                ui.label(format!("Listening on {addr} (Arches: --live-host / --live-port)."));
            }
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
        });
        ui.separator();

        match self.tab {
            Tab::Charts => Self::charts(ui, run),
            Tab::Units => {
                egui::ScrollArea::vertical().show(ui, |ui| self.units_view.show(ui, run));
            }
        }
    }

    fn charts(ui: &mut Ui, run: &Run) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.columns(2, |cols| {
                chart(
                    &mut cols[0],
                    "Bandwidth utilization",
                    "% of peak",
                    &[("DRAM", &run.bandwidth_util[0]), ("L3$", &run.bandwidth_util[1]), ("L2$", &run.bandwidth_util[2]), ("L1d$", &run.bandwidth_util[3])],
                );
                chart(&mut cols[1], "DRAM read bandwidth", "GB/s", &[("DRAM", &run.dram_gbps)]);

                chart(&mut cols[0], "Hit rate", "%", &levels(&run.hit_rate));
                chart(&mut cols[1], "Half-miss rate", "%", &levels(&run.half_miss_rate));

                chart(&mut cols[0], "MSHR stalls", "% of bank-cycles", &levels(&run.mshr_stall_rate));
                chart(&mut cols[1], "Instructions per cycle (chip)", "IPC", &[("IPC", &run.ipc)]);

                if run.hello.has_rt_core != 0 {
                    chart(&mut cols[0], "Ray throughput", "MRays/s", &[("RT core", &run.mrays_per_s)]);
                }
                chart(&mut cols[1], "Simulation speed", "kHz", &[("rate", &run.sim_rate_khz)]);
            });

            ui.add_space(8.0);
            instruction_table(ui, run);
        });
    }
}

impl eframe::App for ArchesApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_events(&ctx);

        egui::Panel::top("status").show(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui);
            ui.add_space(4.0);
        });
        egui::Panel::left("frame").resizable(true).default_size(440.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.side_panel(ui));
        });
        egui::CentralPanel::default().show(ui, |ui| self.central(ui));
    }
}

fn chart(ui: &mut Ui, title: &str, unit: &str, lines: &[(&str, &Series)]) {
    ui.label(RichText::new(title).strong());
    Plot::new(title)
        .height(200.0)
        .legend(Legend::default())
        .link_axis("cycles", [true, false])
        .link_cursor("cycles", [true, false])
        .include_y(0.0)
        .allow_scroll(false)
        .y_axis_label(unit)
        .x_axis_formatter(|mark, _| si(mark.value))
        .show(ui, |plot| {
            for &(name, series) in lines {
                plot.line(Line::new(name, PlotPoints::Borrowed(&series.0)).color(series_color(name)));
            }
        });
    ui.add_space(8.0);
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
