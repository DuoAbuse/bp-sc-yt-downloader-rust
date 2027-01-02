// Windowless like the pyw it replaces: without this the exe is
// console-subsystem (PE 3) and every launch from a console-less host
// allocates a fresh Windows Terminal. The app logs to its own pane;
// --version/--help still print when a console caller is attached.
#![windows_subsystem = "windows"]

mod archive;
mod bp_auth;
mod bp_client;
mod bp_download;
mod clean;
mod cli;
mod config;
mod download;
mod download_yt;
mod gate;
mod identity;
mod library;
mod links;
mod matcher;
mod model;
mod net;
mod plan;
mod routing;
mod sc_client;
mod sc_gate;
mod tags;
mod tidy;
mod tools;
mod ui;

use config::Config;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("bpdl {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // headless CLI twin (pyw main() @14273: argv non-empty → run_cli)
    if args.iter().any(|a| a == "--cli") {
        std::process::exit(cli::run(&args));
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!(
            "bpdl {} - Beatport / SoundCloud / YouTube downloader (Rust rewrite)\n\n\
             usage:\n  \
             bpdl              start the GUI\n  \
             bpdl --version    print version\n  \
             bpdl --cli ...    headless plan twin (see --cli --help)\n\n\
             config: %APPDATA%\\bpdl\\config.json",
            env!("CARGO_PKG_VERSION")
        );
        return Ok(());
    }

    let cfg = Config::load();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([1024.0, 640.0])
            .with_title("bpdl"),
        // glow (0.29's default) presents blank on this machine: update()
        // runs, frames paint, the swapchain never reaches the screen - a
        // white client area through resize/min-restore. wgpu is the
        // renderer eframe 0.30+ made the default for exactly this class
        // of driver trouble. (0.29 exposes it as a direct field; 0.30
        // moved it under `features`.)
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native("bpdl", options, Box::new(move |cc| {
        Ok(Box::new(ui::App::new(cc, cfg)))
    }))
}