#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod classifier;
mod deadlock;
mod gamebanana;
mod models;
mod source2;
mod vpk;

use eframe::egui;

fn main() -> eframe::Result<()> {
    // Support optional 1-click install URL argument (e.g. hellcat-rs://https://gamebanana.com/dl/...,Mod,12345)
    let pending_one_click = std::env::args()
        .skip(1)
        .find_map(|arg| gamebanana::parse_one_click_url(&arg));

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1320.0, 820.0])
            .with_min_inner_size([960.0, 620.0])
            .with_title("HELLCAT-RS — Deadlock Mod Launcher"),
        ..Default::default()
    };

    eframe::run_native(
        "HELLCAT-RS",
        options,
        Box::new(move |cc| Ok(Box::new(app::HellcatApp::new(cc, pending_one_click)))),
    )
}
