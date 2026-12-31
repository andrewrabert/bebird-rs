//! `bebird-rs`: Clean-room Rust/egui wireless camera client for Bebird otoscope/endoscope
//! devices (both BlackBee/ML and BebirdTube/HF protocol families), targeting Android and desktop.

#[cfg(target_os = "android")]
pub mod android;
pub mod app;
pub mod error;
pub mod media;
pub mod protocol;
pub mod session;
pub mod ui;

pub use app::BebirdApp;
pub use error::{Error, Result};

use std::path::PathBuf;

/// Launches the desktop `eframe` window.
#[cfg(not(target_os = "android"))]
pub fn run_desktop() -> eframe::Result {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    let gallery_dir = default_desktop_gallery_dir();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("bebird-rs")
        .with_app_id("bebird-rs")
        .with_inner_size([460.0, 840.0])
        .with_min_inner_size([360.0, 580.0]);
    if let Some(icon) = load_desktop_window_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            surface: eframe::egui_wgpu::SurfaceConfig {
                // AutoNoVsync picks Immediate -> Mailbox -> Fifo (lowest latency without panicking),
                // and frame latency 1 avoids queuing multiple frames in the swapchain.
                present_mode: eframe::wgpu::PresentMode::AutoNoVsync,
                desired_maximum_frame_latency: Some(1),
            },
            ..eframe::egui_wgpu::WgpuConfiguration::default()
        },
        ..eframe::NativeOptions::default()
    };

    eframe::run_native(
        "bebird-rs",
        options,
        Box::new(move |cc| Ok(Box::new(BebirdApp::new(cc, gallery_dir)))),
    )
}

/// Embedded 256×256 PNG rasterized from `assets/icon.svg` by `build.rs`.
pub const APP_ICON_PNG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/app_icon.png"));

#[cfg(not(target_os = "android"))]
fn load_desktop_window_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory_with_format(APP_ICON_PNG, image::ImageFormat::Png).ok()?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(egui::IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}

#[cfg(not(target_os = "android"))]
fn default_desktop_gallery_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join("Pictures")
        .join("bebird-rs")
}

/// Android `NativeActivity` entry point invoked by `cargo-apk` / `android-activity`.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
extern "Rust" fn android_main(app: winit::platform::android::activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("bebird-rs"),
    );

    let gallery_dir = app
        .external_data_path()
        .or_else(|| app.internal_data_path())
        .unwrap_or_else(|| PathBuf::from("/data/local/tmp"))
        .join("captures");

    let platform = android::AndroidPlatform::new(app.clone());

    // Some Android Vulkan drivers abort on debug shader metadata emitted in debug builds;
    // strip `InstanceFlags::DEBUG` just as in synthrs.
    let mut graphics = eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    graphics
        .instance_descriptor
        .flags
        .remove(eframe::wgpu::InstanceFlags::DEBUG);

    let options = eframe::NativeOptions {
        android_app: Some(app),
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            surface: eframe::egui_wgpu::SurfaceConfig {
                present_mode: eframe::wgpu::PresentMode::AutoNoVsync,
                desired_maximum_frame_latency: Some(1),
            },
            wgpu_setup: eframe::egui_wgpu::WgpuSetup::CreateNew(graphics),
            ..eframe::egui_wgpu::WgpuConfiguration::default()
        },
        ..eframe::NativeOptions::default()
    };

    if let Err(err) = eframe::run_native(
        "bebird-rs",
        options,
        Box::new(move |cc| Ok(Box::new(BebirdApp::new(cc, gallery_dir, Some(platform))))),
    ) {
        log::error!("eframe exited on Android: {err}");
    }
    // Winit only allows creating one EventLoop per process. Exit cleanly when the
    // NativeActivity finishes so reopening the app starts a fresh process instead of
    // panicking with `WinitEventLoop(RecreationAttempt)`.
    std::process::exit(0);
}
