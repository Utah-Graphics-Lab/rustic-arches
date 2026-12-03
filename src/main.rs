#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod analysis;
mod app;
mod bvh;
mod bvh_view;
mod viewport;
mod diagram;
mod export;
mod frames;
mod heatmap;
mod memory_chart;
mod model;
mod net;
mod protocol;
mod selection;
mod snapshot;
mod roofline;
mod summary;
mod svg;
mod units;
mod units_view;

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use eframe::egui;

const USAGE: &str = "\
Rustic Arches: live visualizer for the Arches simulator

USAGE:
    RusticArches [OPTIONS]

OPTIONS:
    --listen <ADDR>          Address Arches connects to [default: 127.0.0.1:7878]
    --record <FILE>          Save each incoming stream to FILE (FILE.2, FILE.3, ... for later runs)
    --replay <FILE>          Open a recorded stream at startup
    --replay-interval <MS>   Delay between replayed logging intervals [default: 20]
    --tab <TAB>              Tab to open: charts, units, architecture, summary or bvh [default: the last one used]
    -h, --help               Print this help

Recordings can also be opened and saved from the File menu, or opened by dropping them on the window.
";

struct Args {
    listen: String,
    record: Option<PathBuf>,
    replay: Option<PathBuf>,
    replay_interval: Duration,
    /// Overrides the tab remembered from the last session.
    tab: Option<app::Tab>,
}

fn parse_args() -> anyhow::Result<Args> {
    let mut args = Args {
        listen: "127.0.0.1:7878".to_owned(),
        record: None,
        replay: None,
        replay_interval: Duration::from_millis(20),
        tab: None,
    };

    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        let mut value = || iter.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--listen" => args.listen = value()?,
            "--record" => args.record = Some(value()?.into()),
            "--replay" => args.replay = Some(value()?.into()),
            "--replay-interval" => args.replay_interval = Duration::from_millis(value()?.parse()?),
            "--tab" => {
                args.tab = Some(match value()?.as_str() {
                    "charts" => app::Tab::Charts,
                    "units" => app::Tab::Units,
                    "architecture" => app::Tab::Architecture,
                    "summary" => app::Tab::Summary,
                    "bvh" => app::Tab::Bvh,
                    other => bail!("unknown tab {other}; expected charts, units, architecture, summary or bvh"),
                })
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            _ => bail!("unknown argument {arg}\n\n{USAGE}"),
        }
    }
    Ok(args)
}

fn main() -> anyhow::Result<()> {
    let args = parse_args()?;

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Rustic Arches")
            .with_inner_size([1600.0, 1000.0])
            .with_icon(
                eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
                    .expect("bundled icon.png is a valid PNG"),
            ),
        ..Default::default()
    };

    eframe::run_native(
        "RusticArches",
        options,
        Box::new(move |cc| {
            let (tx, rx) = mpsc::channel();
            let ctx = cc.egui_ctx.clone();
            let feed = net::Feed::new(tx, move || ctx.request_repaint());
            net::spawn_listener(feed.clone(), args.listen, args.record);
            if let Some(path) = args.replay {
                net::spawn_replay(feed.clone(), path, Some(args.replay_interval));
            }
            let mut app = app::ArchesApp::new(rx, feed, args.tab, cc.storage);
            app.render_state = cc.wgpu_render_state.clone();
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
