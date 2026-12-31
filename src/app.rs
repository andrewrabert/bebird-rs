//! Main `egui` / `eframe` application implementing the full Bebird wireless camera UI
//! for Android and desktop targets.

#[cfg(target_os = "android")]
use crate::android::{AndroidPlatform, WifiRequestState};
use crate::media::{
    AsyncAviRecorder, FrameSnapshot, GalleryItem, GalleryKind, list_gallery, save_snapshot_jpeg,
    timestamped_path,
};
use crate::protocol::ble::{
    BLE_NOTIFY_CHAR_UUID, BLE_SERVICE_UUID, BLE_WRITE_CHAR_UUID, encode_ble_config_write,
};
use crate::protocol::discovery::{self, DiscoveredDevice, ScanReport};
use crate::protocol::{
    BatteryState, BatteryStatus, BoardInfo, ConnectionTarget, HF_DEFAULT_IP, ML_DEFAULT_IP,
    ModelSpec, ProtocolFamily, RemoteKeyEvent, SensorTelemetry, ToothCleanLeds, TweezerState,
    W30Status, identify_model,
};
use crate::session::{CameraSession, PortOverrides, SessionCommand, SessionEvent};
use crate::ui::icons::{
    Icon, paint_battery_glyph, paint_gyro_dial, paint_icon, paint_otoscope_emblem,
};
use crate::ui::theme;
use crate::ui::widgets::{
    self, Tone, accordion_card, action_button, badge_pill, icon_button, nav_tab_button,
    paint_toast, pill_chip, precision_slider, record_button, segmented_control, shutter_button,
    spec_tile, styled_text_input, toggle_switch, toggle_switch_row,
};
use crossbeam_channel::{Receiver, unbounded};
use eframe::egui;
use egui::{
    Align2, Color32, ColorImage, CornerRadius, FontId, Margin, Mesh, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2, pos2, vec2,
};
use std::collections::{HashMap, VecDeque};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::fmt::Write as _;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const HUD_AUTO_HIDE_DELAY: Duration = Duration::from_millis(3800);
const SHUTTER_FLASH_DURATION: Duration = Duration::from_millis(200);

/// Shortest signed angular difference from `from_deg` to `to_deg` in `(-180.0, 180.0]`.
fn shortest_angle_delta_deg(from_deg: f32, to_deg: f32) -> f32 {
    ((to_deg - from_deg + 540.0).rem_euclid(360.0)) - 180.0
}

/// Shortest-arc, low-latency circular filter for noisy gyro angles.
/// Uses a tight micro-jitter deadband and fast single-stage convergence so hand rotations
/// feel immediate while avoiding `0° <-> 360°` wraparound glitches.
#[derive(Debug, Clone)]
struct GyroSmoother {
    initialized: bool,
    target_deg: f32,
    display_deg: f32,
    last_tick: Instant,
}

impl Default for GyroSmoother {
    fn default() -> Self {
        Self {
            initialized: false,
            target_deg: 0.0,
            display_deg: 0.0,
            last_tick: Instant::now(),
        }
    }
}

impl GyroSmoother {
    fn reset(&mut self) {
        self.initialized = false;
        self.target_deg = 0.0;
        self.display_deg = 0.0;
        self.last_tick = Instant::now();
    }

    fn push_sample(&mut self, raw_deg: f32) {
        let wrapped = raw_deg.rem_euclid(360.0);
        if !self.initialized {
            self.initialized = true;
            self.target_deg = wrapped;
            self.display_deg = wrapped;
            self.last_tick = Instant::now();
            return;
        }
        let delta = shortest_angle_delta_deg(self.target_deg, wrapped);
        // Suppress sub-degree static integer jitter without adding multi-frame EMA lag.
        if delta.abs() >= 0.8 {
            self.target_deg = wrapped;
        } else {
            self.target_deg = (self.target_deg + delta * 0.25).rem_euclid(360.0);
        }
    }

    /// Advances the display angle rapidly toward the target.
    /// Returns `true` if still converging (caller should schedule another animation frame).
    fn tick(&mut self, now: Instant) -> bool {
        let dt = now
            .saturating_duration_since(self.last_tick)
            .as_secs_f32()
            .clamp(0.001, 0.1);
        self.last_tick = now;
        if !self.initialized {
            return false;
        }
        let delta = shortest_angle_delta_deg(self.display_deg, self.target_deg);
        let abs_d = delta.abs();
        if abs_d < 0.15 {
            self.display_deg = self.target_deg;
            return false;
        }
        let t = ((abs_d - 2.0) / 12.0).clamp(0.0, 1.0);
        let rate = 32.0 + t * 36.0;
        let alpha = 1.0 - (-rate * dt).exp();
        self.display_deg = (self.display_deg + delta * alpha).rem_euclid(360.0);
        true
    }

    const fn display_deg(&self) -> f32 {
        self.display_deg
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Live,
    Controls,
    Connect,
    Gallery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManualMode {
    Hf,
    Ml,
    RawUrl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GalleryFilter {
    All,
    Photos,
    Videos,
}

/// Complete application state for `bebird-rs`.
pub struct BebirdApp {
    #[cfg(target_os = "android")]
    android: Option<AndroidPlatform>,

    gallery_dir: PathBuf,
    tab: Tab,
    started_at: Instant,
    logo_tex: Option<TextureHandle>,

    // Active camera session
    session: Option<CameraSession>,
    connected_family: Option<ProtocolFamily>,
    connected_addr: String,

    // Discovery state
    passive_stop: Arc<AtomicBool>,
    discovery_rx: Receiver<DiscoveredDevice>,
    discovered: Vec<DiscoveredDevice>,
    scan_in_progress: bool,
    auto_connect_after_scan: bool,
    scan_rx: Option<Receiver<ScanReport>>,
    wifi_local_ips: Vec<Ipv4Addr>,
    wifi_gateways: Vec<Ipv4Addr>,
    wifi_status_line: String,
    #[cfg(target_os = "android")]
    last_wifi_req_state: WifiRequestState,
    #[cfg(target_os = "android")]
    last_wifi_poll: Instant,
    #[cfg(target_os = "android")]
    pending_wifi_scan_at: Option<Instant>,
    #[cfg(target_os = "android")]
    cached_safe_area: Option<([i32; 2], egui::SafeAreaInsets, Instant)>,
    #[cfg(target_os = "android")]
    p2p_ssid_prefix: String,
    #[cfg(target_os = "android")]
    p2p_exact_ssid: bool,
    #[cfg(target_os = "android")]
    p2p_passphrase: String,

    // Live video texture & viewport controls
    video_tex: Option<TextureHandle>,
    last_frame: Option<FrameSnapshot>,
    fps: f32,
    fps_frames: u32,
    fps_window_start: Instant,
    circular_mask: bool,
    mirror_ear: bool, // false = Right ear, true = Left ear (horizontal flip)
    gyro_stabilize: bool,
    manual_angle_offset: f32,
    zoom: f32,
    live_angle_deg: f32,
    inline_angle_seen: bool,
    gyro_smoother: GyroSmoother,
    hud_visible: bool,
    hud_last_activity: Instant,
    shutter_flash_at: Option<Instant>,
    last_top_hud_rect: Rect,
    last_bottom_hud_rect: Rect,

    // Camera & accessory state
    board_info: Option<BoardInfo>,
    board_info_editor: String,
    battery: Option<BatteryStatus>,
    remote_version: Option<i32>,
    brightness: u8,
    tweezers: TweezerState,
    led_on: bool,
    camera_effect: u8,
    motor_speed: u8,
    disinf_on: bool,
    magneto_on: bool,
    tooth_leds: ToothCleanLeds,
    ut_level: u32,
    aging_on: bool,
    w30_mode: u8,
    w30_power: u8,
    w30_status: Option<W30Status>,
    ebrush_input: String,
    sensor_telemetry: Option<SensorTelemetry>,
    last_remote_key: Option<RemoteKeyEvent>,

    // Connection / Wi-Fi / BLE / OTA form inputs
    manual_mode: ManualMode,
    manual_ip_or_url: String,
    wifi_ssid: String,
    wifi_password: String,
    wifi_mode: u8,
    wifi_save: bool,
    wifi_ap_list: String,
    wifi_connected_ap: String,
    wifi_self_ap: String,
    ble_json_input: String,
    ota_url: String,
    ota_ml_ip: String,
    ota_ml_port: String,

    // Media capture & gallery
    avi_writer: Option<(AsyncAviRecorder, Instant)>,
    gallery_items: Vec<GalleryItem>,
    gallery_filter: GalleryFilter,
    gallery_thumbs: HashMap<PathBuf, TextureHandle>,
    selected_photo_path: Option<PathBuf>,
    selected_photo_tex: Option<TextureHandle>,
    selected_photo_dims: Option<[usize; 2]>,

    // Status toast & diagnostic log
    toast: Option<(String, Instant)>,
    logs: VecDeque<String>,
}

impl BebirdApp {
    #[must_use]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        gallery_dir: PathBuf,
        #[cfg(target_os = "android")] android: Option<AndroidPlatform>,
    ) -> Self {
        theme::configure_theme(&cc.egui_ctx);
        let _ = std::fs::create_dir_all(&gallery_dir);

        let (disc_tx, disc_rx) = unbounded::<DiscoveredDevice>();
        let passive_stop = Arc::new(AtomicBool::new(false));
        let repaint_ctx = cc.egui_ctx.clone();
        discovery::spawn_passive_listeners(Arc::clone(&passive_stop), move |dev| {
            let _ = disc_tx.send(dev);
            repaint_ctx.request_repaint();
        });

        let logo_tex =
            image::load_from_memory_with_format(crate::APP_ICON_PNG, image::ImageFormat::Png)
                .ok()
                .map(|img| {
                    let rgba = img.to_rgba8();
                    let ci = ColorImage::from_rgba_unmultiplied(
                        [rgba.width() as usize, rgba.height() as usize],
                        rgba.as_raw(),
                    );
                    cc.egui_ctx
                        .load_texture("bebird_app_logo", ci, TextureOptions::LINEAR)
                });

        let gallery_items = list_gallery(&gallery_dir);
        let mut logs = VecDeque::with_capacity(80);
        logs.push_back("Passive listeners active on UDP :58099 (HF) and :52110 (ML)".into());

        Self {
            #[cfg(target_os = "android")]
            android,
            gallery_dir,
            tab: Tab::Live,
            started_at: Instant::now(),
            logo_tex,
            session: None,
            connected_family: None,
            connected_addr: String::new(),
            passive_stop,
            discovery_rx: disc_rx,
            discovered: Vec::new(),
            scan_in_progress: false,
            auto_connect_after_scan: false,
            scan_rx: None,
            wifi_local_ips: Vec::new(),
            wifi_gateways: Vec::new(),
            wifi_status_line: String::new(),
            #[cfg(target_os = "android")]
            last_wifi_req_state: WifiRequestState::Idle,
            #[cfg(target_os = "android")]
            last_wifi_poll: Instant::now(),
            #[cfg(target_os = "android")]
            pending_wifi_scan_at: None,
            #[cfg(target_os = "android")]
            cached_safe_area: None,
            #[cfg(target_os = "android")]
            p2p_ssid_prefix: "bebird".into(),
            #[cfg(target_os = "android")]
            p2p_exact_ssid: false,
            #[cfg(target_os = "android")]
            p2p_passphrase: String::new(),
            video_tex: None,
            last_frame: None,
            fps: 0.0,
            fps_frames: 0,
            fps_window_start: Instant::now(),
            circular_mask: false,
            mirror_ear: false,
            gyro_stabilize: true,
            manual_angle_offset: 0.0,
            zoom: 1.0,
            live_angle_deg: 0.0,
            inline_angle_seen: false,
            gyro_smoother: GyroSmoother::default(),
            hud_visible: true,
            hud_last_activity: Instant::now(),
            shutter_flash_at: None,
            last_top_hud_rect: Rect::NOTHING,
            last_bottom_hud_rect: Rect::NOTHING,
            board_info: None,
            board_info_editor: String::new(),
            battery: None,
            remote_version: None,
            brightness: 75,
            tweezers: TweezerState::Closed,
            led_on: true,
            camera_effect: 0,
            motor_speed: 0,
            disinf_on: false,
            magneto_on: false,
            tooth_leds: ToothCleanLeds::default(),
            ut_level: 0,
            aging_on: false,
            w30_mode: 1,
            w30_power: 1,
            w30_status: None,
            ebrush_input: String::new(),
            sensor_telemetry: None,
            last_remote_key: None,
            manual_mode: ManualMode::Hf,
            manual_ip_or_url: HF_DEFAULT_IP.to_string(),
            wifi_ssid: String::new(),
            wifi_password: String::new(),
            wifi_mode: 1,
            wifi_save: true,
            wifi_ap_list: String::new(),
            wifi_connected_ap: String::new(),
            wifi_self_ap: String::new(),
            ble_json_input: r#"{"wifi_5g":false}"#.into(),
            ota_url: "http://192.168.5.100:8080/firmware.bin".into(),
            ota_ml_ip: "192.168.10.100".into(),
            ota_ml_port: "8080".into(),
            avi_writer: None,
            gallery_items,
            gallery_filter: GalleryFilter::All,
            gallery_thumbs: HashMap::new(),
            selected_photo_path: None,
            selected_photo_tex: None,
            selected_photo_dims: None,
            toast: None,
            logs,
        }
    }

    fn log(&mut self, msg: impl Into<String>) {
        let s = msg.into();
        log::info!("{s}");
        if self.logs.len() >= 80 {
            self.logs.pop_front();
        }
        self.logs.push_back(s);
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        let s = msg.into();
        self.log(&s);
        self.toast = Some((s, Instant::now() + Duration::from_secs(3)));
    }

    #[cfg(target_os = "android")]
    fn request_app_only_camera_wifi(&mut self) {
        if let Some(android) = &self.android {
            match android.request_camera_wifi(
                self.p2p_ssid_prefix.trim(),
                self.p2p_exact_ssid,
                self.p2p_passphrase.trim(),
            ) {
                Ok(()) => {
                    self.last_wifi_req_state = WifiRequestState::Requesting;
                    self.show_toast(format!(
                        "Opening Android Wi-Fi chooser for '{}*'...",
                        self.p2p_ssid_prefix.trim()
                    ));
                }
                Err(err) => self.show_toast(format!("Wi-Fi chooser error: {err}")),
            }
        }
    }

    #[cfg(target_os = "android")]
    fn release_app_only_camera_wifi(&mut self) {
        self.disconnect();
        if let Some(android) = &self.android {
            let _ = android.release_camera_wifi();
            self.last_wifi_req_state = WifiRequestState::Idle;
            self.wifi_local_ips.clear();
            self.wifi_gateways.clear();
            self.wifi_status_line = "Released app-only camera Wi-Fi".into();
            self.show_toast("Released app-only camera Wi-Fi");
        }
    }

    #[cfg_attr(not(target_os = "android"), allow(clippy::unused_self))]
    fn refresh_wifi_binding(&mut self) {
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            if let Some(status) = android.poll_camera_wifi()
                && status.state == WifiRequestState::Connected
            {
                if !status.local_ips.is_empty() {
                    self.wifi_local_ips = status.local_ips;
                }
                if !status.gateways.is_empty() {
                    self.wifi_gateways = status.gateways;
                }
                self.wifi_status_line = status.message;
                return;
            }
            match android.bind_camera_wifi() {
                Ok(info) => {
                    self.wifi_local_ips = info.local_ips;
                    self.wifi_gateways = info.gateways;
                    self.wifi_status_line = info.summary.clone();
                    self.log(info.summary);
                }
                Err(err) => {
                    self.wifi_status_line = format!("Wi-Fi bind error: {err}");
                    self.log(self.wifi_status_line.clone());
                }
            }
        }
    }

    fn start_active_scan(&mut self, ctx: &egui::Context, auto_connect: bool) {
        if self.scan_in_progress {
            return;
        }
        self.refresh_wifi_binding();
        self.scan_in_progress = true;
        self.auto_connect_after_scan = auto_connect;
        self.log("Scanning for HF (:58090) and ML (:50000) cameras...");
        let (tx, rx) = unbounded();
        self.scan_rx = Some(rx);
        let repaint = ctx.clone();
        let local_ips = self.wifi_local_ips.clone();
        let gateways = self.wifi_gateways.clone();
        std::thread::spawn(move || {
            let report = discovery::active_scan(&local_ips, &gateways, Duration::from_millis(900));
            let _ = tx.send(report);
            repaint.request_repaint();
        });
    }

    fn connect_target(
        &mut self,
        ctx: &egui::Context,
        target: ConnectionTarget,
        ports: PortOverrides,
        initial_info: Option<BoardInfo>,
    ) {
        self.disconnect();
        let is_loopback = matches!(
            &target,
            ConnectionTarget::Ml { ip } | ConnectionTarget::Hf { ip, .. } if ip.is_loopback()
        );
        if !is_loopback {
            self.refresh_wifi_binding();
        }
        if let Some(info) = &initial_info {
            self.board_info = Some(info.clone());
            self.board_info_editor = serde_json::to_string_pretty(info).unwrap_or_default();
        }
        let local_ip = if is_loopback {
            Some(Ipv4Addr::LOCALHOST)
        } else {
            #[cfg(target_os = "android")]
            let p2p_bound = self.last_wifi_req_state == WifiRequestState::Connected;
            #[cfg(not(target_os = "android"))]
            let p2p_bound = false;

            if p2p_bound {
                None
            } else {
                match &target {
                    ConnectionTarget::Ml { ip } | ConnectionTarget::Hf { ip, .. } => {
                        discovery::local_ipv4_for_same_subnet(*ip, &self.wifi_local_ips)
                    }
                    ConnectionTarget::RawStream { .. } => None,
                }
            }
        };
        self.log(format!(
            "Connecting to {} (bind local_ip={local_ip:?})...",
            target.display_address()
        ));
        self.session = Some(CameraSession::start(
            target,
            local_ip,
            ports,
            initial_info,
            Some(ctx),
        ));
        self.tab = Tab::Live;
    }

    fn disconnect(&mut self) {
        self.stop_recording();
        self.session = None;
        self.connected_family = None;
        self.connected_addr.clear();
        self.video_tex = None;
        self.last_frame = None;
        self.battery = None;
        self.sensor_telemetry = None;
        self.w30_status = None;
        self.fps = 0.0;
        self.inline_angle_seen = false;
        self.gyro_smoother.reset();
        self.hud_visible = true;
        self.hud_last_activity = Instant::now();
    }

    fn send_cmd(&mut self, cmd: SessionCommand) {
        if let Some(session) = &self.session {
            session.send(cmd);
        } else {
            self.show_toast("Not connected to a camera");
        }
    }

    fn take_snapshot(&mut self) {
        let Some(frame) = &self.last_frame else {
            self.show_toast("No video frame available yet");
            return;
        };
        match save_snapshot_jpeg(&self.gallery_dir, &frame.raw_jpeg) {
            Ok(path) => {
                self.shutter_flash_at = Some(Instant::now());
                self.gallery_items = list_gallery(&self.gallery_dir);
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("photo.jpg");
                self.show_toast(format!("Saved {name}"));
            }
            Err(err) => self.show_toast(format!("Snapshot failed: {err}")),
        }
    }

    fn toggle_recording(&mut self) {
        if self.avi_writer.is_some() {
            self.stop_recording();
            return;
        }
        let Some(frame) = &self.last_frame else {
            self.show_toast("Wait for live video before recording");
            return;
        };
        let path = timestamped_path(&self.gallery_dir, "bebird_video", "avi");
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let fps = self.fps.round().clamp(10.0, 30.0) as u32;
        #[allow(clippy::cast_possible_truncation)]
        match AsyncAviRecorder::create(path, frame.width as u32, frame.height as u32, fps) {
            Ok(writer) => {
                self.avi_writer = Some((writer, Instant::now()));
                self.show_toast("Recording started");
            }
            Err(err) => self.show_toast(format!("Record failed: {err}")),
        }
    }

    fn stop_recording(&mut self) {
        if let Some((writer, _)) = self.avi_writer.take() {
            match writer.finish() {
                Ok((path, frames)) => {
                    self.gallery_items = list_gallery(&self.gallery_dir);
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("video.avi");
                    self.show_toast(format!("Saved {name} ({frames} frames)"));
                }
                Err(err) => self.show_toast(format!("Finalize AVI failed: {err}")),
            }
        }
    }

    fn open_gallery_photo(&mut self, ctx: &egui::Context, path: &PathBuf) {
        if let Ok(bytes) = std::fs::read(path)
            && let Ok(img) = image::load_from_memory(&bytes)
        {
            let rgba = img.to_rgba8();
            let w = rgba.width() as usize;
            let h = rgba.height() as usize;
            let ci = ColorImage::from_rgba_unmultiplied([w, h], rgba.as_raw());
            self.selected_photo_tex =
                Some(ctx.load_texture("gallery_preview", ci, TextureOptions::LINEAR));
            self.selected_photo_path = Some(path.clone());
            self.selected_photo_dims = Some([w, h]);
        }
    }

    fn delete_gallery_item(&mut self, path: &PathBuf) {
        let _ = std::fs::remove_file(path);
        self.gallery_thumbs.remove(path);
        if self.selected_photo_path.as_ref() == Some(path) {
            self.selected_photo_path = None;
            self.selected_photo_tex = None;
            self.selected_photo_dims = None;
        }
        self.gallery_items = list_gallery(&self.gallery_dir);
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "android")]
        {
            let poll_interval = match self.last_wifi_req_state {
                WifiRequestState::Requesting => Some(Duration::from_millis(200)),
                WifiRequestState::Connected => Some(Duration::from_millis(1000)),
                WifiRequestState::Idle
                | WifiRequestState::Unavailable
                | WifiRequestState::Lost
                | WifiRequestState::Error => None,
            };
            if let Some(interval) = poll_interval
                && self.last_wifi_poll.elapsed() >= interval
            {
                self.last_wifi_poll = Instant::now();
                if let Some(status) = self
                    .android
                    .as_ref()
                    .and_then(AndroidPlatform::poll_camera_wifi)
                {
                    if !status.local_ips.is_empty() {
                        self.wifi_local_ips = status.local_ips;
                    }
                    if !status.gateways.is_empty() {
                        self.wifi_gateways = status.gateways;
                    }
                    if status.state != self.last_wifi_req_state {
                        self.last_wifi_req_state = status.state;
                        self.wifi_status_line = status.message.clone();
                        self.log(status.message.clone());
                        match status.state {
                            WifiRequestState::Connected => {
                                self.show_toast("Camera Wi-Fi connected — discovering device...");
                                self.pending_wifi_scan_at =
                                    Some(Instant::now() + Duration::from_millis(350));
                            }
                            WifiRequestState::Unavailable
                            | WifiRequestState::Lost
                            | WifiRequestState::Error => {
                                self.pending_wifi_scan_at = None;
                                self.show_toast(status.message);
                            }
                            WifiRequestState::Idle | WifiRequestState::Requesting => {}
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "android")]
        if let Some(at) = self.pending_wifi_scan_at
            && Instant::now() >= at
        {
            self.pending_wifi_scan_at = None;
            self.start_active_scan(ctx, true);
        }

        while let Ok(dev) = self.discovery_rx.try_recv() {
            self.merge_discovered(dev);
        }

        if let Some(rx) = &self.scan_rx
            && let Ok(report) = rx.try_recv()
        {
            let count = report.devices.len();
            for line in report.diagnostics {
                self.log(line);
            }
            let first = report.devices.first().cloned();
            for dev in report.devices {
                self.merge_discovered(dev);
            }
            self.scan_in_progress = false;
            self.scan_rx = None;
            let auto = std::mem::take(&mut self.auto_connect_after_scan);
            self.log(format!("Active scan complete: {count} device(s) responded"));
            if auto {
                if let Some(dev) = first {
                    let target = match dev.family {
                        ProtocolFamily::Hf => ConnectionTarget::Hf {
                            ip: dev.ip,
                            stream_url: None,
                        },
                        ProtocolFamily::Ml => ConnectionTarget::Ml { ip: dev.ip },
                    };
                    self.connect_target(ctx, target, PortOverrides::default(), dev.board_info);
                } else {
                    self.show_toast("No camera found — check Connect tab");
                    self.tab = Tab::Connect;
                }
            }
        }

        let mut events = Vec::new();
        let mut latest_frame = None;
        if let Some(session) = &self.session {
            events = session.drain_events();
            latest_frame = session.latest_frame();
        }

        for ev in events {
            match ev {
                SessionEvent::Connected { family, address } => {
                    self.connected_family = family;
                    self.connected_addr = address;
                }
                SessionEvent::BoardInfo(info) => {
                    let info = *info;
                    if let Some(rot) = info.rotate_angle {
                        #[allow(clippy::cast_precision_loss)]
                        {
                            self.manual_angle_offset = rot as f32;
                        }
                    }
                    self.board_info_editor =
                        serde_json::to_string_pretty(&info).unwrap_or_default();
                    self.board_info = Some(info);
                }
                SessionEvent::Battery(b) => self.battery = Some(b),
                SessionEvent::Brightness(v) => self.brightness = v,
                SessionEvent::Tweezers(t) => self.tweezers = t,
                SessionEvent::ToothCleanLeds(l) => self.tooth_leds = l,
                SessionEvent::UtLevel(lvl) =>
                {
                    #[allow(clippy::cast_sign_loss)]
                    if lvl >= 0 {
                        self.ut_level = lvl as u32;
                    }
                }
                SessionEvent::Aging(a) => self.aging_on = a,
                SessionEvent::RemoteVersion(v) => self.remote_version = Some(v),
                SessionEvent::Sensor(s) => {
                    // Prefer frame-synchronized inline video angle when available so out-of-band
                    // UDP 58098 packets do not fight or jitter the video frame's orientation.
                    if !self.inline_angle_seen {
                        let raw = f32::from(s.angle_deg);
                        self.live_angle_deg = raw;
                        self.gyro_smoother.push_sample(raw);
                    }
                    self.sensor_telemetry = Some(s);
                }
                SessionEvent::W30Status(w) => self.w30_status = Some(w),
                SessionEvent::RemoteKey(k) => {
                    self.last_remote_key = Some(k);
                    self.show_toast(format!(
                        "Remote button pressed (key={}, cnt={})",
                        k.key_val, k.press_count
                    ));
                }
                SessionEvent::WifiApList(list) => self.wifi_ap_list = list,
                SessionEvent::WifiInfo { connected, self_ap } => {
                    self.wifi_connected_ap = connected;
                    self.wifi_self_ap = self_ap;
                }
                SessionEvent::Log(s) => self.log(s),
                SessionEvent::Error(e) => self.log(format!("ERROR: {e}")),
                SessionEvent::Disconnected => {
                    self.connected_family = None;
                }
            }
        }

        if let Some(frame) = latest_frame {
            if let Some(angle) = frame.angle_deg {
                self.inline_angle_seen = true;
                self.live_angle_deg = angle;
                self.gyro_smoother.push_sample(angle);
            }
            if let Some((writer, _)) = &self.avi_writer {
                writer.push_frame(frame.raw_jpeg.clone());
            }

            match &mut self.video_tex {
                Some(tex) => tex.set(frame.image, TextureOptions::LINEAR),
                None => {
                    self.video_tex = Some(ctx.load_texture(
                        "bebird_live_video",
                        frame.image,
                        TextureOptions::LINEAR,
                    ));
                }
            }
            self.last_frame = Some(FrameSnapshot {
                width: frame.width,
                height: frame.height,
                raw_jpeg: frame.raw_jpeg,
            });

            self.fps_frames += 1;
            let elapsed = self.fps_window_start.elapsed().as_secs_f32();
            if elapsed >= 0.5 {
                #[allow(clippy::cast_precision_loss)]
                {
                    self.fps = self.fps_frames as f32 / elapsed;
                }
                self.fps_frames = 0;
                self.fps_window_start = Instant::now();
            }
        }

        if let Some((_, until)) = &self.toast
            && Instant::now() >= *until
        {
            self.toast = None;
        }
        if let Some(at) = self.shutter_flash_at
            && at.elapsed() >= SHUTTER_FLASH_DURATION
        {
            self.shutter_flash_at = None;
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.selected_photo_path.is_some() {
                self.selected_photo_path = None;
                self.selected_photo_tex = None;
                self.selected_photo_dims = None;
            } else if self.tab == Tab::Controls {
                self.tab = Tab::Live;
                self.touch_hud();
            }
        }
        if matches!(self.tab, Tab::Live | Tab::Controls) && self.session.is_some() {
            if ctx.input(|i| i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::P)) {
                self.take_snapshot();
                self.touch_hud();
            }
            if ctx.input(|i| i.key_pressed(egui::Key::R)) {
                self.toggle_recording();
                self.touch_hud();
            }
            if ctx.input(|i| i.key_pressed(egui::Key::G)) {
                self.gyro_stabilize = !self.gyro_stabilize;
                self.touch_hud();
            }
            if ctx.input(|i| i.key_pressed(egui::Key::M)) {
                self.mirror_ear = !self.mirror_ear;
                self.touch_hud();
            }
            if ctx.input(|i| i.key_pressed(egui::Key::C)) {
                self.circular_mask = !self.circular_mask;
                self.touch_hud();
            }
        }
    }

    fn merge_discovered(&mut self, dev: DiscoveredDevice) {
        if let Some(existing) = self
            .discovered
            .iter_mut()
            .find(|d| d.ip == dev.ip && d.family == dev.family)
        {
            existing.last_seen = dev.last_seen;
            existing.source = dev.source;
            if dev.board_info.is_some() {
                existing.board_info = dev.board_info;
            }
        } else {
            self.discovered.push(dev);
        }
    }

    fn touch_hud(&mut self) {
        self.hud_visible = true;
        self.hud_last_activity = Instant::now();
    }

    fn is_live_streaming(&self) -> bool {
        self.tab == Tab::Live && self.session.is_some() && self.video_tex.is_some()
    }

    fn active_model_label(&self) -> String {
        let spec = identify_model(self.board_info.as_ref(), self.remote_version);
        spec.map_or_else(
            || {
                self.board_info.as_ref().map_or_else(
                    || self.connected_addr.clone(),
                    |b| b.display_model().to_string(),
                )
            },
            |m: &ModelSpec| m.canonical_name.to_string(),
        )
    }

    // ── Top Telemetry Header Bar ─────────────────────────────────────────────

    fn draw_top_bar(&mut self, ui: &mut egui::Ui, floating: bool, opacity: f32) {
        let frame = if floating {
            theme::hud_glass_frame(opacity, 16, Margin::symmetric(12, 7))
        } else {
            egui::Frame::new()
                .fill(theme::SURFACE_BAR)
                .stroke(Stroke::new(1.0, Color32::TRANSPARENT))
                .inner_margin(Margin::symmetric(14, 9))
        };

        let resp = frame.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                let connected = self.session.is_some();
                let streaming = connected && self.video_tex.is_some();
                let t = self.started_at.elapsed().as_secs_f32();
                let pulse = (t * 3.0).sin().mul_add(0.5, 0.5);

                // Live status indicator dot with ambient halo
                let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                let dot_c = dot_rect.center();
                let dot_col = if streaming {
                    theme::SUCCESS
                } else if connected || self.scan_in_progress {
                    theme::ACCENT
                } else {
                    theme::TEXT_MUTED
                };
                if streaming || connected || self.scan_in_progress {
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let halo_a = ((45.0 + pulse * 55.0) * opacity) as u8;
                    ui.painter().circle_filled(
                        dot_c,
                        6.2,
                        Color32::from_rgba_unmultiplied(
                            dot_col.r(),
                            dot_col.g(),
                            dot_col.b(),
                            halo_a,
                        ),
                    );
                }
                ui.painter()
                    .circle_filled(dot_c, 3.8, theme::scale_alpha(dot_col, opacity));

                if connected {
                    let fam = self
                        .connected_family
                        .map_or("RAW", ProtocolFamily::short_label);
                    badge_pill(ui, fam, Tone::Accent, opacity);

                    let model = self.active_model_label();
                    ui.label(
                        RichText::new(model)
                            .strong()
                            .size(14.5)
                            .color(theme::scale_alpha(theme::TEXT_PRIMARY, opacity)),
                    );

                    if self.fps > 0.1 {
                        ui.label(
                            RichText::new(format!("{:.0} fps", self.fps))
                                .monospace()
                                .size(11.5)
                                .color(theme::scale_alpha(theme::TEXT_MUTED, opacity)),
                        );
                    }
                } else {
                    ui.label(
                        RichText::new("bebird-rs")
                            .strong()
                            .size(15.0)
                            .color(theme::scale_alpha(theme::TEXT_PRIMARY, opacity)),
                    );
                    if self.scan_in_progress {
                        badge_pill(ui, "Scanning", Tone::Accent, opacity);
                    } else if !self.discovered.is_empty() {
                        badge_pill(
                            ui,
                            &format!("{} Ready", self.discovered.len()),
                            Tone::Success,
                            opacity,
                        );
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;

                    // Drawn battery glyph + crisp percentage
                    if let Some(b) = self.battery {
                        let color = match b.state {
                            BatteryState::Charging => theme::ACCENT_BRIGHT,
                            BatteryState::Disconnected => theme::DANGER,
                            BatteryState::Discharging if b.percent <= 20 => theme::DANGER,
                            BatteryState::Discharging if b.percent <= 40 => theme::WARN,
                            BatteryState::Discharging => theme::SUCCESS,
                        };
                        let pct_lbl = ui.label(
                            RichText::new(format!("{}%", b.percent))
                                .monospace()
                                .strong()
                                .size(12.5)
                                .color(theme::scale_alpha(color, opacity)),
                        );
                        let (bat_rect, bat_resp) =
                            ui.allocate_exact_size(vec2(24.0, 12.5), Sense::hover());
                        paint_battery_glyph(
                            ui.painter(),
                            bat_rect,
                            b.percent,
                            b.state == BatteryState::Charging,
                            theme::scale_alpha(color, opacity),
                        );
                        if let Some(mv) = b.voltage_mv {
                            let tip = format!("{:.2} V ({:?})", f32::from(mv) / 1000.0, b.state);
                            pct_lbl.on_hover_text(&tip);
                            bat_resp.on_hover_text(&tip);
                        }
                    }

                    // Live gyro horizon dial + degree readout
                    if connected {
                        let deg = self.gyro_smoother.display_deg();
                        ui.label(
                            RichText::new(format!("{deg:5.1}°"))
                                .monospace()
                                .size(12.0)
                                .color(theme::scale_alpha(theme::TEXT_SECONDARY, opacity)),
                        );
                        let (dial_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        paint_gyro_dial(
                            ui.painter(),
                            dial_rect.center(),
                            6.5,
                            deg,
                            theme::scale_alpha(
                                if self.gyro_stabilize {
                                    theme::ACCENT_BRIGHT
                                } else {
                                    theme::TEXT_MUTED
                                },
                                opacity,
                            ),
                        );
                    }

                    // Live pulsing REC timer pill
                    if let Some((_, started)) = &self.avi_writer {
                        let secs = started.elapsed().as_secs();
                        let label = format!("{:02}:{:02}", secs / 60, secs % 60);
                        let (rec_rect, _) =
                            ui.allocate_exact_size(vec2(66.0, 22.0), Sense::hover());
                        ui.painter().rect(
                            rec_rect,
                            CornerRadius::same(11),
                            theme::scale_alpha(theme::DANGER_SOFT, opacity),
                            Stroke::new(1.0, theme::scale_alpha(theme::DANGER_BORDER, opacity)),
                            StrokeKind::Inside,
                        );
                        let blink = (t * 4.5).sin() > -0.2;
                        if blink {
                            ui.painter().circle_filled(
                                pos2(rec_rect.min.x + 11.0, rec_rect.center().y),
                                3.5,
                                theme::scale_alpha(theme::DANGER, opacity),
                            );
                        }
                        ui.painter().text(
                            pos2(rec_rect.min.x + 21.0, rec_rect.center().y),
                            Align2::LEFT_CENTER,
                            label,
                            FontId::monospace(11.5),
                            theme::scale_alpha(theme::DANGER, opacity),
                        );
                    }
                });
            });
        });

        // Subtle hairline divider below non-floating header
        if !floating {
            let r = resp.response.rect;
            ui.painter().line_segment(
                [pos2(r.min.x, r.max.y), pos2(r.max.x, r.max.y)],
                Stroke::new(1.0, theme::BORDER_SUBTLE),
            );
        }
    }

    // ── Bottom Navigation Bar ────────────────────────────────────────────────

    fn draw_bottom_nav(&mut self, ui: &mut egui::Ui, floating: bool, opacity: f32) {
        let frame = if floating {
            theme::hud_glass_frame(opacity, 16, Margin::symmetric(6, 5))
        } else {
            egui::Frame::new()
                .fill(theme::SURFACE_BAR)
                .inner_margin(Margin::symmetric(8, 5))
        };
        let resp = frame.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let disc_badge = if self.session.is_none() {
                self.discovered.len()
            } else {
                0
            };
            let tabs = [
                (Tab::Live, Icon::Live, "Live", 0),
                (Tab::Controls, Icon::Controls, "Controls", 0),
                (Tab::Connect, Icon::Wifi, "Connect", disc_badge),
                (
                    Tab::Gallery,
                    Icon::Gallery,
                    "Gallery",
                    self.gallery_items.len(),
                ),
            ];
            ui.columns(4, |cols| {
                for (idx, (tab, icon, label, badge)) in tabs.into_iter().enumerate() {
                    let active = self.tab == tab;
                    if nav_tab_button(&mut cols[idx], icon, label, active, badge, opacity).clicked()
                    {
                        if self.tab == Tab::Controls && tab == Tab::Controls {
                            self.tab = Tab::Live;
                        } else {
                            self.tab = tab;
                        }
                        self.touch_hud();
                        if self.tab == Tab::Gallery {
                            self.gallery_items = list_gallery(&self.gallery_dir);
                        }
                    }
                }
            });
        });

        if !floating {
            let r = resp.response.rect;
            ui.painter().line_segment(
                [pos2(r.min.x, r.min.y), pos2(r.max.x, r.min.y)],
                Stroke::new(1.0, theme::BORDER_SUBTLE),
            );
        }
    }

    // ── Full-Window Live Optical Viewport ────────────────────────────────────

    fn draw_live_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        safe: Rect,
        excluded_rects: &[Rect],
    ) {
        let vp_rect = ui.max_rect();
        let resp = ui.allocate_rect(vp_rect, Sense::click_and_drag());
        ui.painter().rect_filled(vp_rect, 0.0, theme::VIEWPORT_BG);

        let pointer_over_overlay = resp
            .hover_pos()
            .or_else(|| resp.interact_pointer_pos())
            .is_some_and(|p| excluded_rects.iter().any(|r| r.contains(p)));

        if resp.hovered() && !pointer_over_overlay {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.1 {
                self.zoom = (self.zoom + scroll * 0.004).clamp(1.0, 4.0);
                self.hud_last_activity = Instant::now();
            }
            let pinch = ui.input(egui::InputState::zoom_delta);
            if (pinch - 1.0).abs() > 0.001 {
                self.zoom = (self.zoom * pinch).clamp(1.0, 4.0);
                self.hud_last_activity = Instant::now();
            }
        }

        let streaming = self.session.is_some() && self.video_tex.is_some();
        if resp.clicked() && !pointer_over_overlay {
            if self.tab == Tab::Controls {
                self.tab = Tab::Live;
                self.touch_hud();
            } else if streaming {
                self.hud_visible = !self.hud_visible;
                if self.hud_visible {
                    self.hud_last_activity = Instant::now();
                }
            }
        }

        if let Some(tex) = &self.video_tex
            && self.session.is_some()
        {
            let total_angle_deg = if self.gyro_stabilize {
                -(self.gyro_smoother.display_deg() + self.manual_angle_offset)
            } else {
                -self.manual_angle_offset
            };
            paint_otoscope_viewport(
                ui.painter(),
                vp_rect,
                tex,
                total_angle_deg.to_radians(),
                self.mirror_ear,
                self.zoom,
                self.circular_mask,
            );

            // Tactile camera shutter flash feedback
            if let Some(at) = self.shutter_flash_at {
                let prog = (at.elapsed().as_secs_f32() / SHUTTER_FLASH_DURATION.as_secs_f32())
                    .clamp(0.0, 1.0);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let alpha = ((1.0 - prog) * (1.0 - prog) * 145.0) as u8;
                ui.painter().rect_filled(
                    vp_rect,
                    0.0,
                    Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                );
            }
        } else if self.session.is_some() {
            self.draw_connecting_overlay(ui, safe);
        } else {
            self.draw_welcome_overlay(ui, ctx, safe);
        }

        // Minimal floating recording pill even when the HUD is auto-hidden
        if streaming
            && !self.hud_visible
            && let Some((_, started)) = &self.avi_writer
        {
            let secs = started.elapsed().as_secs();
            let pill =
                Rect::from_min_size(pos2(safe.min.x + 14.0, safe.min.y + 12.0), vec2(96.0, 28.0));
            ui.painter().rect(
                pill,
                CornerRadius::same(14),
                Color32::from_rgba_unmultiplied(
                    theme::HUD_GLASS_RGB.0,
                    theme::HUD_GLASS_RGB.1,
                    theme::HUD_GLASS_RGB.2,
                    215,
                ),
                Stroke::new(1.0, theme::DANGER_BORDER),
                StrokeKind::Inside,
            );
            let blink = (self.started_at.elapsed().as_secs_f32() * 4.5).sin() > -0.2;
            if blink {
                ui.painter().circle_filled(
                    pos2(pill.min.x + 14.0, pill.center().y),
                    4.0,
                    theme::DANGER,
                );
            }
            ui.painter().text(
                pos2(pill.min.x + 25.0, pill.center().y),
                Align2::LEFT_CENTER,
                format!("REC {:02}:{:02}", secs / 60, secs % 60),
                FontId::monospace(11.5),
                theme::DANGER,
            );
        }

        // Floating Toast Notification with gentle fade-out
        if let Some((msg, until)) = &self.toast {
            let rem = until
                .saturating_duration_since(Instant::now())
                .as_secs_f32();
            let alpha = (rem / 0.35).clamp(0.0, 1.0);
            let toast_y = if !streaming || self.hud_visible {
                safe.top() + 74.0
            } else {
                safe.top() + 28.0
            };
            paint_toast(
                ui.painter(),
                pos2(safe.center().x, toast_y),
                (safe.width() - 32.0).min(380.0),
                msg,
                alpha,
            );
        }
    }

    fn draw_welcome_overlay(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, safe: Rect) {
        let pulse_t = (self.started_at.elapsed().as_secs_f32() * 0.55).fract();
        let card_w = (safe.width() - 32.0).min(390.0);
        // Center optically in the vertical corridor between floating top bar and bottom nav
        let top_edge = safe.min.y + 62.0;
        let bot_edge = (safe.max.y - 74.0).max(top_edge + 260.0);
        let card_h = (bot_edge - top_edge).min(410.0);
        let center_y = f32::midpoint(top_edge, bot_edge);
        let card_rect =
            Rect::from_center_size(pos2(safe.center().x, center_y), vec2(card_w, card_h));

        ui.scope_builder(egui::UiBuilder::new().max_rect(card_rect), |ui| {
            ui.vertical_centered(|ui| {
                theme::sheet_glass_frame(20, Margin::symmetric(22, 22)).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        // Official app logo rendered from assets/icon.svg
                        let (emblem_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(92.0), Sense::hover());
                        paint_otoscope_emblem(
                            ui.painter(),
                            emblem_rect.center(),
                            38.0,
                            pulse_t,
                            self.scan_in_progress,
                            self.logo_tex.as_ref(),
                        );

                        ui.add_space(10.0);
                        let heading = if self.scan_in_progress {
                            "Searching for Camera..."
                        } else {
                            "Ready to Connect"
                        };
                        ui.label(
                            RichText::new(heading)
                                .strong()
                                .size(19.0)
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Power on your Bebird otoscope and join its Wi-Fi network to start live viewing.",
                            )
                            .size(13.0)
                            .color(theme::TEXT_SECONDARY),
                        );

                        // If passive discovery already found a device, offer a 1-tap connect card!
                        if let Some(dev) = self.discovered.first().cloned() {
                            ui.add_space(14.0);
                            let model = dev
                                .board_info
                                .as_ref()
                                .and_then(BoardInfo::model_spec)
                                .map_or_else(
                                    || {
                                        dev.board_info.as_ref().map_or(
                                            "Bebird Camera",
                                            BoardInfo::display_model,
                                        )
                                    },
                                    |m| m.canonical_name,
                                );
                            let label = format!("Connect to {model} ({})", dev.ip);
                            if action_button(
                                ui,
                                Some(Icon::Wifi),
                                &label,
                                Tone::Success,
                                true,
                                vec2(ui.available_width(), 42.0),
                            )
                            .clicked()
                            {
                                let target = match dev.family {
                                    ProtocolFamily::Hf => ConnectionTarget::Hf {
                                        ip: dev.ip,
                                        stream_url: None,
                                    },
                                    ProtocolFamily::Ml => ConnectionTarget::Ml { ip: dev.ip },
                                };
                                self.connect_target(
                                    ctx,
                                    target,
                                    PortOverrides::default(),
                                    dev.board_info,
                                );
                            }
                        }

                        ui.add_space(14.0);
                        #[cfg(target_os = "android")]
                        {
                            if action_button(
                                ui,
                                Some(Icon::Wifi),
                                "Connect Camera Wi-Fi (App-Only)",
                                Tone::Success,
                                true,
                                vec2(ui.available_width(), 42.0),
                            )
                            .clicked()
                            {
                                self.request_app_only_camera_wifi();
                            }
                            ui.add_space(8.0);
                        }

                        let scan_lbl = if self.scan_in_progress {
                            "Scanning Network..."
                        } else {
                            "Auto Connect"
                        };
                        ui.add_enabled_ui(!self.scan_in_progress, |ui| {
                            if action_button(
                                ui,
                                Some(Icon::Scan),
                                scan_lbl,
                                Tone::Accent,
                                true,
                                vec2(ui.available_width(), 42.0),
                            )
                            .clicked()
                            {
                                self.start_active_scan(ctx, true);
                            }
                        });

                        ui.add_space(8.0);
                        if action_button(
                            ui,
                            Some(Icon::Sliders),
                            "Manual Setup & Diagnostics",
                            Tone::Neutral,
                            false,
                            vec2(ui.available_width(), 36.0),
                        )
                        .clicked()
                        {
                            self.tab = Tab::Connect;
                        }
                    });
                });
            });
        });
    }

    fn draw_connecting_overlay(&mut self, ui: &mut egui::Ui, safe: Rect) {
        let pulse_t = (self.started_at.elapsed().as_secs_f32() * 0.7).fract();
        let card_w = (safe.width() - 32.0).min(420.0);
        let top_edge = safe.min.y + 62.0;
        let bot_edge = (safe.max.y - 74.0).max(top_edge + 260.0);
        let card_h = (bot_edge - top_edge).min(380.0);
        let center_y = f32::midpoint(top_edge, bot_edge);
        let card_rect =
            Rect::from_center_size(pos2(safe.center().x, center_y), vec2(card_w, card_h));

        ui.scope_builder(egui::UiBuilder::new().max_rect(card_rect), |ui| {
            theme::sheet_glass_frame(20, Margin::symmetric(20, 18)).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    let (emblem_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(80.0), Sense::hover());
                    paint_otoscope_emblem(
                        ui.painter(),
                        emblem_rect.center(),
                        32.0,
                        pulse_t,
                        true,
                        self.logo_tex.as_ref(),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!("Connecting to {}", self.connected_addr))
                            .strong()
                            .size(16.5)
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.add_space(6.0);

                    // 3-step live progress pills
                    let has_info = self.board_info.is_some();
                    ui.horizontal(|ui| {
                        let pad = ((ui.available_width() - 220.0) * 0.5).max(0.0);
                        ui.add_space(pad);
                        badge_pill(ui, "1. Link", Tone::Success, 1.0);
                        badge_pill(
                            ui,
                            "2. Handshake",
                            if has_info {
                                Tone::Success
                            } else {
                                Tone::Accent
                            },
                            1.0,
                        );
                        badge_pill(
                            ui,
                            "3. Video",
                            if has_info {
                                Tone::Accent
                            } else {
                                Tone::Neutral
                            },
                            1.0,
                        );
                    });

                    if !self.wifi_status_line.is_empty() {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(&self.wifi_status_line)
                                .size(11.5)
                                .color(theme::TEXT_MUTED),
                        );
                    }
                });

                ui.add_space(10.0);
                // Compact dark diagnostic trace
                egui::Frame::new()
                    .fill(Color32::from_gray(13))
                    .corner_radius(CornerRadius::same(10))
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        for line in self.logs.iter().rev().take(4).rev() {
                            let col = log_line_color(line);
                            ui.label(RichText::new(line).monospace().size(11.0).color(col));
                        }
                    });

                ui.add_space(12.0);
                if action_button(
                    ui,
                    Some(Icon::Close),
                    "Cancel Connection",
                    Tone::Danger,
                    false,
                    vec2(ui.available_width(), 36.0),
                )
                .clicked()
                {
                    self.disconnect();
                }
            });
        });
    }

    // ── Floating Live Camera Dock ────────────────────────────────────────────

    fn draw_floating_live_controls(&mut self, ui: &mut egui::Ui, opacity: f32) {
        let mut interacted = false;
        let wide_hud = ui.available_width() >= 470.0;

        theme::hud_glass_frame(opacity, 18, Margin::symmetric(14, 11)).show(ui, |ui| {
            ui.set_min_width(ui.available_width());

            // Row 1: Pro Camera Action Strip — [Tweezers]  [Shutter] [Record]  [L | R Ear]
            let row_w = ui.available_width();
            let side_w = ((row_w - 128.0) * 0.5).clamp(76.0, 145.0);
            let compact_sides = side_w < 108.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;

                // Left: Tweezers quick actuator pill
                let tw_open = self.tweezers == TweezerState::Open;
                ui.allocate_ui_with_layout(
                    vec2(side_w, 48.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        let lbl = match (tw_open, compact_sides) {
                            (true, true) => "Open",
                            (false, true) => "Twz",
                            (true, false) => "Twz Open",
                            (false, false) => "Tweezers",
                        };
                        if action_button(
                            ui,
                            Some(Icon::Tweezers),
                            lbl,
                            if tw_open {
                                Tone::Success
                            } else {
                                Tone::Neutral
                            },
                            false,
                            vec2(side_w, 36.0),
                        )
                        .clicked()
                        {
                            let next = self.tweezers.toggled();
                            self.tweezers = next;
                            self.send_cmd(SessionCommand::SetTweezers(next));
                            interacted = true;
                        }
                    },
                );

                // Center: Shutter + Record pair
                let center_w = (row_w - side_w * 2.0 - 16.0).max(112.0);
                ui.allocate_ui_with_layout(
                    vec2(center_w, 48.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        let pair_w = 48.0 + 12.0 + 44.0;
                        let lead = ((center_w - pair_w) * 0.5).max(0.0);
                        if lead > 0.0 {
                            ui.add_space((lead - 12.0).max(0.0));
                        }
                        if shutter_button(ui, 48.0, opacity).clicked() {
                            self.take_snapshot();
                            interacted = true;
                        }
                        let rec = self.avi_writer.is_some();
                        if record_button(ui, rec, 44.0, opacity).clicked() {
                            self.toggle_recording();
                            interacted = true;
                        }
                    },
                );

                // Right: L | R Ear mirror segmented toggle
                ui.allocate_ui_with_layout(
                    vec2(side_w, 48.0),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        let mut ear = self.mirror_ear;
                        let opts = if compact_sides {
                            [(true, "L"), (false, "R")]
                        } else {
                            [(true, "L Ear"), (false, "R Ear")]
                        };
                        if segmented_control(ui, "hud_ear_seg", &mut ear, &opts, 36.0, opacity) {
                            self.mirror_ear = ear;
                            interacted = true;
                        }
                    },
                );
            });

            ui.add_space(8.0);

            // Row 2: Precision LED & Zoom Sliders (side-by-side on wide, stacked on phones)
            if wide_hud {
                ui.columns(2, |cols| {
                    interacted |= self.draw_led_precision_slider(&mut cols[0], "hud_led", opacity);
                    interacted |=
                        self.draw_zoom_precision_slider(&mut cols[1], "hud_zoom", opacity);
                });
            } else {
                interacted |= self.draw_led_precision_slider(ui, "hud_led_m", opacity);
                ui.add_space(2.0);
                interacted |= self.draw_zoom_precision_slider(ui, "hud_zoom_m", opacity);
            }

            ui.add_space(8.0);

            // Row 3: Balanced Quick Tool Chips + Disconnect icon on right
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if pill_chip(
                    ui,
                    Some(Icon::Gyro),
                    "Gyro",
                    self.gyro_stabilize,
                    Tone::Accent,
                    opacity,
                )
                .clicked()
                {
                    self.gyro_stabilize = !self.gyro_stabilize;
                    interacted = true;
                }

                if pill_chip(
                    ui,
                    Some(Icon::CircleMask),
                    "Lens Mask",
                    self.circular_mask,
                    Tone::Accent,
                    opacity,
                )
                .clicked()
                {
                    self.circular_mask = !self.circular_mask;
                    interacted = true;
                }

                if pill_chip(
                    ui,
                    Some(Icon::RotateCw),
                    "+90°",
                    false,
                    Tone::Neutral,
                    opacity,
                )
                .clicked()
                {
                    self.manual_angle_offset = (self.manual_angle_offset + 90.0) % 360.0;
                    interacted = true;
                }

                if self.session.is_some() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(
                            ui,
                            Icon::Power,
                            30.0,
                            Tone::Danger,
                            "Disconnect camera",
                            opacity,
                        )
                        .clicked()
                        {
                            self.disconnect();
                            interacted = true;
                        }
                    });
                }
            });
        });

        if interacted {
            self.hud_last_activity = Instant::now();
        }
    }

    fn draw_led_precision_slider(&mut self, ui: &mut egui::Ui, id: &str, opacity: f32) -> bool {
        let mut val = f32::from(self.brightness);
        let text = format!("{}%", self.brightness);
        let (resp, _) = precision_slider(
            ui,
            id,
            Some(Icon::Sun),
            None,
            &mut val,
            0.0..=100.0,
            &text,
            None,
            opacity,
        );
        let mut interacted = false;
        if resp.changed() {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let next = val.round().clamp(0.0, 100.0) as u8;
            if next != self.brightness {
                self.brightness = next;
                self.send_cmd(SessionCommand::SetBrightness {
                    value: next,
                    commit: false,
                });
            }
            interacted = true;
        }
        if resp.dragged() {
            interacted = true;
        }
        if resp.drag_stopped() {
            self.send_cmd(SessionCommand::SetBrightness {
                value: self.brightness,
                commit: true,
            });
            interacted = true;
        }
        interacted
    }

    fn draw_zoom_precision_slider(&mut self, ui: &mut egui::Ui, id: &str, opacity: f32) -> bool {
        let text = format!("{:.2}x", self.zoom);
        let reset_tip = (self.zoom > 1.01).then_some("Tap to reset to 1.00x");
        let (resp, reset_clicked) = precision_slider(
            ui,
            id,
            Some(Icon::Zoom),
            None,
            &mut self.zoom,
            1.0..=4.0,
            &text,
            reset_tip,
            opacity,
        );
        if reset_clicked && self.zoom > 1.01 {
            self.zoom = 1.0;
            return true;
        }
        resp.changed() || resp.dragged()
    }

    // ── Floating Controls Sheet / Drawer ─────────────────────────────────────

    fn draw_controls_tab(&mut self, ui: &mut egui::Ui, is_bottom_sheet: bool) {
        theme::sheet_glass_frame(18, Margin::symmetric(14, 12)).show(ui, |ui| {
            ui.set_min_width(ui.available_width());

            // Mobile bottom-sheet grab handle
            if is_bottom_sheet {
                let (h_rect, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                let bar = Rect::from_center_size(h_rect.center(), vec2(38.0, 4.0));
                ui.painter()
                    .rect_filled(bar, CornerRadius::same(2), theme::BORDER_HIGHLIGHT);
                ui.add_space(4.0);
            }

            // Sheet Header
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(
                        RichText::new("Camera Controls")
                            .strong()
                            .size(16.0)
                            .color(theme::TEXT_PRIMARY),
                    );
                    let sub = if self.session.is_some() {
                        format!("Live adjustments • {}", self.active_model_label())
                    } else {
                        "Preview & hardware parameters".to_string()
                    };
                    ui.label(RichText::new(sub).size(11.5).color(theme::TEXT_MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icon_button(ui, Icon::Close, 30.0, Tone::Neutral, "Close (Esc)", 1.0)
                        .clicked()
                    {
                        self.tab = Tab::Live;
                        self.touch_hud();
                    }
                });
            });
            ui.add_space(10.0);

            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 10.0;

                    // 1. Optics, Lighting & View
                    accordion_card(
                        ui,
                        "ctrl_optics",
                        Icon::Sun,
                        "Optics, Lighting & View",
                        Some(&format!("{}%", self.brightness)),
                        true,
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 8.0;

                            // LED Brightness slider + Read icon button
                            ui.horizontal(|ui| {
                                let slider_w = (ui.available_width() - 36.0).max(120.0);
                                ui.allocate_ui(vec2(slider_w, 28.0), |ui| {
                                    self.draw_led_precision_slider(ui, "ctrl_led", 1.0);
                                });
                                if icon_button(
                                    ui,
                                    Icon::Refresh,
                                    28.0,
                                    Tone::Neutral,
                                    "Query camera LED brightness",
                                    1.0,
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::QueryBrightness);
                                }
                            });

                            // LED Power segmented control
                            let mut led = self.led_on;
                            if segmented_control(
                                ui,
                                "ctrl_led_pwr",
                                &mut led,
                                &[(true, "LED On"), (false, "LED Off")],
                                32.0,
                                1.0,
                            ) {
                                self.led_on = led;
                                self.send_cmd(SessionCommand::TriggerLed(0, u8::from(led)));
                            }

                            // Camera Effect slider
                            let mut eff = f32::from(self.camera_effect);
                            let eff_text = format!("#{}", self.camera_effect);
                            let (eff_resp, _) = precision_slider(
                                ui,
                                "ctrl_eff",
                                None,
                                Some("Effect"),
                                &mut eff,
                                0.0..=5.0,
                                &eff_text,
                                None,
                                1.0,
                            );
                            if eff_resp.changed() {
                                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                                let next = eff.round().clamp(0.0, 5.0) as u8;
                                if next != self.camera_effect {
                                    self.camera_effect = next;
                                    self.send_cmd(SessionCommand::SetCameraEffect(next));
                                }
                            }

                            // Zoom precision slider
                            self.draw_zoom_precision_slider(ui, "ctrl_zoom", 1.0);

                            // Rotation precision slider + +90 deg button
                            ui.horizontal(|ui| {
                                let slider_w = (ui.available_width() - 36.0).max(120.0);
                                ui.allocate_ui(vec2(slider_w, 28.0), |ui| {
                                    let rot_text = format!("{:.0}°", self.manual_angle_offset);
                                    let reset_tip = (self.manual_angle_offset.abs() > 0.1)
                                        .then_some("Tap to reset to 0°");
                                    let (_, reset) = precision_slider(
                                        ui,
                                        "ctrl_rot",
                                        Some(Icon::RotateCw),
                                        None,
                                        &mut self.manual_angle_offset,
                                        -180.0..=180.0,
                                        &rot_text,
                                        reset_tip,
                                        1.0,
                                    );
                                    if reset {
                                        self.manual_angle_offset = 0.0;
                                    }
                                });
                                if icon_button(
                                    ui,
                                    Icon::RotateCw,
                                    28.0,
                                    Tone::Neutral,
                                    "Rotate +90°",
                                    1.0,
                                )
                                .clicked()
                                {
                                    self.manual_angle_offset =
                                        ((self.manual_angle_offset + 90.0 + 180.0)
                                            .rem_euclid(360.0))
                                            - 180.0;
                                }
                            });

                            ui.add_space(2.0);
                            toggle_switch_row(ui, "Gyro Stabilization", &mut self.gyro_stabilize);
                            toggle_switch_row(ui, "Left Ear Mirror", &mut self.mirror_ear);
                            toggle_switch_row(ui, "Circular Lens Mask", &mut self.circular_mask);
                        },
                    );

                    // 2. Tweezers Actuator
                    let tw_badge = match self.tweezers {
                        TweezerState::Open => "Open",
                        TweezerState::Closed => "Closed",
                    };
                    accordion_card(
                        ui,
                        "ctrl_tweezers",
                        Icon::Tweezers,
                        "Tweezers Actuator",
                        Some(tw_badge),
                        true,
                        |ui| {
                            ui.horizontal(|ui| {
                                let seg_w = (ui.available_width() - 36.0).max(120.0);
                                ui.allocate_ui(vec2(seg_w, 34.0), |ui| {
                                    let mut tw = self.tweezers;
                                    if segmented_control(
                                        ui,
                                        "ctrl_twz_seg",
                                        &mut tw,
                                        &[
                                            (TweezerState::Open, "Open"),
                                            (TweezerState::Closed, "Closed"),
                                        ],
                                        34.0,
                                        1.0,
                                    ) {
                                        self.tweezers = tw;
                                        self.send_cmd(SessionCommand::SetTweezers(tw));
                                    }
                                });
                                if icon_button(
                                    ui,
                                    Icon::Refresh,
                                    32.0,
                                    Tone::Neutral,
                                    "Query actuator state",
                                    1.0,
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::QueryTweezers);
                                }
                            });
                        },
                    );

                    // 3. Hardware & Capabilities Spec Card
                    if self.board_info.is_some() || self.remote_version.is_some() {
                        let spec = identify_model(self.board_info.as_ref(), self.remote_version);
                        let name = self.active_model_label();
                        let tier_badge = spec.map(|m| m.sensor_tier_label());
                        accordion_card(
                            ui,
                            "ctrl_hw",
                            Icon::Cpu,
                            &format!("Hardware — {name}"),
                            tier_badge,
                            false,
                            |ui| {
                                let soc = self
                                    .board_info
                                    .as_ref()
                                    .and_then(|b| b.soc.as_deref())
                                    .unwrap_or("—");
                                let fw = self
                                    .board_info
                                    .as_ref()
                                    .and_then(|b| b.firmware.as_deref())
                                    .unwrap_or("—");
                                let hw = self
                                    .board_info
                                    .as_ref()
                                    .and_then(|b| b.hardware.as_deref())
                                    .unwrap_or("—");
                                let wifi5 = self
                                    .board_info
                                    .as_ref()
                                    .is_some_and(BoardInfo::supports_wifi_5g);
                                let cat = spec.map_or("Otoscope", |m| m.category.label());
                                let pid = spec.map_or_else(
                                    || "—".to_string(),
                                    |m| format!("#{}", m.product_id),
                                );

                                ui.columns(2, |cols| {
                                    spec_tile(&mut cols[0], "Product ID", &pid);
                                    spec_tile(&mut cols[1], "Category", cat);
                                });
                                ui.add_space(6.0);
                                ui.columns(2, |cols| {
                                    spec_tile(&mut cols[0], "SoC", soc);
                                    spec_tile(&mut cols[1], "Firmware", fw);
                                });
                                ui.add_space(6.0);
                                ui.columns(2, |cols| {
                                    spec_tile(&mut cols[0], "Hardware", hw);
                                    spec_tile(
                                        &mut cols[1],
                                        "5 GHz Wi-Fi",
                                        if wifi5 { "Supported" } else { "2.4 GHz Only" },
                                    );
                                });

                                if let Some(m) = spec {
                                    let mut caps = Vec::new();
                                    if let Some(fam) = self.connected_family
                                        && m.can_adjust_light(fam, self.board_info.as_ref())
                                    {
                                        caps.push("LED Dimming");
                                    }
                                    if m.has_tweezers {
                                        caps.push("Tweezers");
                                    }
                                    if m.should_crop_circle(self.board_info.as_ref()) {
                                        caps.push("Circular Crop");
                                    }
                                    if m.encrypted_ap {
                                        caps.push("WPA2 AP");
                                    }
                                    if self
                                        .board_info
                                        .as_ref()
                                        .and_then(|b| b.float_angle)
                                        .unwrap_or(false)
                                    {
                                        caps.push("Float Gyro");
                                    }
                                    if !caps.is_empty() {
                                        ui.add_space(8.0);
                                        ui.horizontal_wrapped(|ui| {
                                            for cap in caps {
                                                badge_pill(ui, cap, Tone::Success, 1.0);
                                            }
                                        });
                                    }
                                }
                            },
                        );
                    }

                    // 4. Oral Care, Motor & Disinfection
                    accordion_card(
                        ui,
                        "ctrl_oral",
                        Icon::Sliders,
                        "Oral Care, Motor & UV",
                        None,
                        false,
                        |ui| {
                            ui.label(
                                RichText::new("ML 4-Channel Tooth-Clean LEDs")
                                    .size(12.0)
                                    .strong()
                                    .color(theme::TEXT_SECONDARY),
                            );
                            let mut leds = self.tooth_leds;
                            let mut changed = false;

                            let ch = |ui: &mut egui::Ui, id: &str, name: &str, v: &mut u8| {
                                let mut f = f32::from(*v);
                                let txt = format!("{v}");
                                let (r, _) = precision_slider(
                                    ui,
                                    id,
                                    None,
                                    Some(name),
                                    &mut f,
                                    0.0..=255.0,
                                    &txt,
                                    None,
                                    1.0,
                                );
                                if r.changed() {
                                    #[allow(
                                        clippy::cast_possible_truncation,
                                        clippy::cast_sign_loss
                                    )]
                                    let next = f.round().clamp(0.0, 255.0) as u8;
                                    if next != *v {
                                        *v = next;
                                        return true;
                                    }
                                }
                                false
                            };
                            changed |= ch(ui, "tc_cam", "Camera", &mut leds.camera);
                            changed |= ch(ui, "tc_blu", "Blue", &mut leds.blue);
                            changed |= ch(ui, "tc_wht", "White", &mut leds.white);
                            changed |= ch(ui, "tc_wrm", "Warm", &mut leds.warm_blue);
                            if changed {
                                self.tooth_leds = leds;
                                self.send_cmd(SessionCommand::SetToothCleanLed(leds));
                            }
                            ui.horizontal(|ui| {
                                if action_button(
                                    ui,
                                    Some(Icon::Check),
                                    "Apply LEDs",
                                    Tone::Accent,
                                    false,
                                    vec2(108.0, 32.0),
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::SetToothCleanLed(
                                        self.tooth_leds,
                                    ));
                                }
                                if action_button(
                                    ui,
                                    Some(Icon::Refresh),
                                    "Read",
                                    Tone::Neutral,
                                    false,
                                    vec2(82.0, 32.0),
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::QueryToothCleanLed);
                                }
                            });

                            ui.add_space(6.0);
                            // Ultrasonic level
                            ui.horizontal(|ui| {
                                let slider_w = (ui.available_width() - 36.0).max(120.0);
                                ui.allocate_ui(vec2(slider_w, 28.0), |ui| {
                                    #[allow(clippy::cast_precision_loss)]
                                    let mut ut = self.ut_level as f32;
                                    let txt = format!("Lv {}", self.ut_level);
                                    let (r, _) = precision_slider(
                                        ui,
                                        "ctrl_ut",
                                        None,
                                        Some("Ultrasonic"),
                                        &mut ut,
                                        0.0..=5.0,
                                        &txt,
                                        None,
                                        1.0,
                                    );
                                    if r.changed() {
                                        #[allow(
                                            clippy::cast_possible_truncation,
                                            clippy::cast_sign_loss
                                        )]
                                        let next = ut.round().clamp(0.0, 5.0) as u32;
                                        if next != self.ut_level {
                                            self.ut_level = next;
                                            self.send_cmd(SessionCommand::SetUtLevel(next));
                                        }
                                    }
                                });
                                if icon_button(
                                    ui,
                                    Icon::Refresh,
                                    28.0,
                                    Tone::Neutral,
                                    "Query ultrasonic level",
                                    1.0,
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::QueryUtLevel);
                                }
                            });

                            // Motor speed
                            let mut spd = f32::from(self.motor_speed);
                            let spd_txt = format!("{}%", self.motor_speed);
                            let (spd_r, _) = precision_slider(
                                ui,
                                "ctrl_motor",
                                None,
                                Some("Motor"),
                                &mut spd,
                                0.0..=100.0,
                                &spd_txt,
                                None,
                                1.0,
                            );
                            if spd_r.changed() {
                                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                                let next = spd.round().clamp(0.0, 100.0) as u8;
                                if next != self.motor_speed {
                                    self.motor_speed = next;
                                    self.send_cmd(SessionCommand::SetMotorSpeed(next));
                                }
                            }

                            if toggle_switch_row(ui, "UV Disinfection (66 55)", &mut self.disinf_on)
                                .changed()
                            {
                                self.send_cmd(SessionCommand::SetDisinfection(self.disinf_on));
                            }
                            if toggle_switch_row(
                                ui,
                                "Magnetometer Check (66 56)",
                                &mut self.magneto_on,
                            )
                            .changed()
                            {
                                self.send_cmd(SessionCommand::SetMagnetoCheck(self.magneto_on));
                            }

                            ui.horizontal(|ui| {
                                let w = (ui.available_width() - 78.0).max(80.0);
                                ui.add_sized(
                                    vec2(w, 32.0),
                                    styled_text_input(
                                        &mut self.ebrush_input,
                                        "E-Brush payload",
                                        false,
                                    ),
                                );
                                if action_button(
                                    ui,
                                    None,
                                    "Send",
                                    Tone::Accent,
                                    false,
                                    vec2(68.0, 32.0),
                                )
                                .clicked()
                                {
                                    let data = self.ebrush_input.clone();
                                    self.send_cmd(SessionCommand::TriggerEBrush(data));
                                }
                            });
                        },
                    );

                    // 5. W30 Controls
                    accordion_card(
                        ui,
                        "ctrl_w30",
                        Icon::Wrench,
                        "W30 Device Controls",
                        None,
                        false,
                        |ui| {
                            let mut m = f32::from(self.w30_mode);
                            let m_txt = format!("M{}", self.w30_mode);
                            if precision_slider(
                                ui,
                                "ctrl_w30_mode",
                                None,
                                Some("Mode"),
                                &mut m,
                                0.0..=5.0,
                                &m_txt,
                                None,
                                1.0,
                            )
                            .0
                            .changed()
                            {
                                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                                let next = m.round().clamp(0.0, 5.0) as u8;
                                if next != self.w30_mode {
                                    self.w30_mode = next;
                                    self.send_cmd(SessionCommand::W30ChangeMode(next));
                                }
                            }

                            let mut p = f32::from(self.w30_power);
                            let p_txt = format!("P{}", self.w30_power);
                            if precision_slider(
                                ui,
                                "ctrl_w30_pwr",
                                None,
                                Some("Power"),
                                &mut p,
                                0.0..=5.0,
                                &p_txt,
                                None,
                                1.0,
                            )
                            .0
                            .changed()
                            {
                                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                                let next = p.round().clamp(0.0, 5.0) as u8;
                                if next != self.w30_power {
                                    self.w30_power = next;
                                    self.send_cmd(SessionCommand::W30ChangePower(next));
                                }
                            }

                            ui.horizontal_wrapped(|ui| {
                                if action_button(
                                    ui,
                                    None,
                                    "Mach Stop/Alt",
                                    Tone::Neutral,
                                    false,
                                    vec2(115.0, 32.0),
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::W30ChangeMach(0xAB, 0));
                                }
                                if action_button(
                                    ui,
                                    Some(Icon::Refresh),
                                    "Query Status",
                                    Tone::Neutral,
                                    false,
                                    vec2(115.0, 32.0),
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::W30QueryInfo);
                                }
                            });
                            if let Some(st) = &self.w30_status {
                                ui.label(
                                    RichText::new(format!("Status: {:02X?}", st.bytes))
                                        .monospace()
                                        .size(11.0)
                                        .color(theme::TEXT_SECONDARY),
                                );
                            }
                        },
                    );

                    // 6. Telemetry, Factory Modes & Power
                    accordion_card(
                        ui,
                        "ctrl_sys",
                        Icon::Power,
                        "Telemetry, Diagnostics & Power",
                        None,
                        false,
                        |ui| {
                            if let Some(s) = &self.sensor_telemetry {
                                ui.label(
                                    RichText::new(format!(
                                        "UDP 58098: angle={}°  aux={:?}  extra={}",
                                        s.angle_deg, s.aux, s.extra
                                    ))
                                    .monospace()
                                    .size(11.5)
                                    .color(theme::ACCENT_BRIGHT),
                                );
                            } else {
                                ui.label(
                                    RichText::new("No UDP 58098 sensor packets received yet.")
                                        .size(12.0)
                                        .color(theme::TEXT_MUTED),
                                );
                            }
                            if let Some(k) = &self.last_remote_key {
                                ui.label(
                                    RichText::new(format!(
                                        "ML Remote Key: key={}  count={}",
                                        k.key_val, k.press_count
                                    ))
                                    .monospace()
                                    .size(11.5)
                                    .color(theme::TEXT_SECONDARY),
                                );
                            }
                            if let Some(v) = self.remote_version {
                                ui.label(
                                    RichText::new(format!("ML Firmware Version: {v}"))
                                        .monospace()
                                        .size(11.5)
                                        .color(theme::TEXT_SECONDARY),
                                );
                            }

                            ui.add_space(4.0);
                            if toggle_switch_row(ui, "ML Aging Mode (0x1058)", &mut self.aging_on)
                                .changed()
                            {
                                self.send_cmd(SessionCommand::SetAging(self.aging_on));
                            }

                            ui.horizontal_wrapped(|ui| {
                                if action_button(
                                    ui,
                                    None,
                                    "HF Reliability ON",
                                    Tone::Neutral,
                                    false,
                                    vec2(128.0, 32.0),
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::TriggerReliability(1));
                                }
                                if action_button(
                                    ui,
                                    None,
                                    "HF Reliability OFF",
                                    Tone::Neutral,
                                    false,
                                    vec2(128.0, 32.0),
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::TriggerReliability(0));
                                }
                            });

                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                if action_button(
                                    ui,
                                    Some(Icon::Refresh),
                                    "HF Reboot",
                                    Tone::Warn,
                                    false,
                                    vec2(104.0, 34.0),
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::Reboot);
                                }
                                if action_button(
                                    ui,
                                    Some(Icon::Power),
                                    "ML Power Off",
                                    Tone::Warn,
                                    false,
                                    vec2(114.0, 34.0),
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::PowerOff);
                                }
                                if action_button(
                                    ui,
                                    Some(Icon::Trash),
                                    "Factory Reset",
                                    Tone::Danger,
                                    false,
                                    vec2(116.0, 34.0),
                                )
                                .clicked()
                                {
                                    self.send_cmd(SessionCommand::ResetDefault);
                                }
                            });
                        },
                    );
                });
        });
    }

    // ── Connect, Discovery & Provisioning Tab ────────────────────────────────

    fn draw_connect_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let avail_w = ui.available_width();
                let content_w = (avail_w - 28.0).clamp(280.0, 680.0);
                let side_pad = ((avail_w - content_w) * 0.5).max(14.0);

                egui::Frame::new()
                    .inner_margin(Margin {
                        left: cast_i8(side_pad),
                        right: cast_i8(side_pad),
                        top: 14,
                        bottom: 18,
                    })
                    .show(ui, |ui| {
                        ui.set_max_width(content_w);
                        ui.spacing_mut().item_spacing.y = 12.0;

                        // Page Header + Primary Scan CTA
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    RichText::new("Camera Connections")
                                        .strong()
                                        .size(20.0)
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new("Discover HF & ML cameras or configure Wi-Fi")
                                        .size(12.5)
                                        .color(theme::TEXT_MUTED),
                                );
                            });

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if self.session.is_some()
                                    && action_button(
                                        ui,
                                        Some(Icon::Power),
                                        "Disconnect",
                                        Tone::Danger,
                                        false,
                                        vec2(106.0, 36.0),
                                    )
                                    .clicked()
                                {
                                    self.disconnect();
                                }
                                let scan_lbl = if self.scan_in_progress {
                                    "Scanning..."
                                } else {
                                    "Scan"
                                };
                                ui.add_enabled_ui(!self.scan_in_progress, |ui| {
                                    if action_button(
                                        ui,
                                        Some(Icon::Scan),
                                        scan_lbl,
                                        Tone::Accent,
                                        true,
                                        vec2(96.0, 36.0),
                                    )
                                    .clicked()
                                    {
                                        self.start_active_scan(ctx, false);
                                    }
                                });
                            });
                        });

                        // Android App-Only Camera Wi-Fi Card
                        #[cfg(target_os = "android")]
                        if self.android.is_some() {
                            egui::Frame::new()
                                .fill(theme::SURFACE_CARD)
                                .corner_radius(CornerRadius::same(14))
                                .stroke(Stroke::new(1.0, theme::SUCCESS_BORDER))
                                .inner_margin(Margin::symmetric(14, 12))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y = 8.0;
                                    ui.horizontal(|ui| {
                                        let (ic_r, _) =
                                            ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                                        paint_icon(ui.painter(), ic_r, Icon::Wifi, theme::SUCCESS);
                                        ui.label(
                                            RichText::new("App-Only Camera Wi-Fi")
                                                .strong()
                                                .size(14.5)
                                                .color(theme::TEXT_PRIMARY),
                                        );
                                        badge_pill(ui, "Dual-STA Safe", Tone::Success, 1.0);
                                    });
                                    ui.label(
                                        RichText::new(
                                            "Connects only bebird-rs to the camera SoftAP while keeping your phone's main internet active.",
                                        )
                                        .size(12.0)
                                        .color(theme::TEXT_SECONDARY),
                                    );
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new("Preset:")
                                                .size(12.0)
                                                .color(theme::TEXT_MUTED),
                                        );
                                        for preset in ["bebird", "Bebird", "BEBIRD", "xlife"] {
                                            if pill_chip(
                                                ui,
                                                None,
                                                preset,
                                                self.p2p_ssid_prefix == preset,
                                                Tone::Success,
                                                1.0,
                                            )
                                            .clicked()
                                            {
                                                self.p2p_ssid_prefix = preset.into();
                                                self.p2p_exact_ssid = false;
                                            }
                                        }
                                    });
                                    ui.horizontal(|ui| {
                                        let w = (ui.available_width() - 96.0).max(100.0);
                                        ui.add_sized(
                                            vec2(w, 34.0),
                                            styled_text_input(
                                                &mut self.p2p_ssid_prefix,
                                                "SSID prefix",
                                                false,
                                            ),
                                        );
                                        ui.label(
                                            RichText::new("Exact")
                                                .size(12.0)
                                                .color(theme::TEXT_SECONDARY),
                                        );
                                        toggle_switch(ui, &mut self.p2p_exact_ssid);
                                    });
                                    ui.add_sized(
                                        vec2(ui.available_width(), 34.0),
                                        styled_text_input(
                                            &mut self.p2p_passphrase,
                                            "WPA2 password (optional)",
                                            true,
                                        ),
                                    );
                                    if action_button(
                                        ui,
                                        Some(Icon::Wifi),
                                        "Connect Camera Wi-Fi",
                                        Tone::Success,
                                        true,
                                        vec2(ui.available_width(), 40.0),
                                    )
                                    .clicked()
                                    {
                                        self.request_app_only_camera_wifi();
                                    }
                                    ui.horizontal_wrapped(|ui| {
                                        if action_button(
                                            ui,
                                            None,
                                            "Release Link",
                                            Tone::Neutral,
                                            false,
                                            vec2(104.0, 32.0),
                                        )
                                        .clicked()
                                        {
                                            self.release_app_only_camera_wifi();
                                        }
                                        if action_button(
                                            ui,
                                            None,
                                            "Bind Existing Wi-Fi",
                                            Tone::Neutral,
                                            false,
                                            vec2(138.0, 32.0),
                                        )
                                        .clicked()
                                        {
                                            self.refresh_wifi_binding();
                                            self.show_toast(self.wifi_status_line.clone());
                                        }
                                        if action_button(
                                            ui,
                                            None,
                                            "Permissions",
                                            Tone::Neutral,
                                            false,
                                            vec2(98.0, 32.0),
                                        )
                                        .clicked()
                                            && let Some(a) = &self.android
                                        {
                                            let _ = a.request_discovery_permissions();
                                        }
                                    });
                                });
                        }

                        // Discovered Cameras Card
                        let disc_badge = format!("{}", self.discovered.len());
                        accordion_card(
                            ui,
                            "conn_discovered",
                            Icon::Radio,
                            "Discovered Cameras",
                            Some(&disc_badge),
                            true,
                            |ui| {
                                if self.discovered.is_empty() {
                                    ui.vertical_centered(|ui| {
                                        ui.add_space(6.0);
                                        ui.label(
                                            RichText::new("No cameras discovered yet")
                                                .strong()
                                                .size(13.5)
                                                .color(theme::TEXT_SECONDARY),
                                        );
                                        ui.label(
                                            RichText::new(
                                                "Join your camera's Wi-Fi (192.168.5.x or 192.168.10.x) and tap Scan.",
                                            )
                                            .size(12.0)
                                            .color(theme::TEXT_MUTED),
                                        );
                                        ui.add_space(6.0);
                                    });
                                } else {
                                    let devs = self.discovered.clone();
                                    for dev in devs {
                                        let is_active = self.session.is_some()
                                            && self.connected_addr == dev.ip.to_string();
                                        theme::item_card_frame(is_active).show(ui, |ui| {
                                            ui.set_min_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                ui.vertical(|ui| {
                                                    ui.spacing_mut().item_spacing.y = 3.0;
                                                    let spec = dev
                                                        .board_info
                                                        .as_ref()
                                                        .and_then(BoardInfo::model_spec);
                                                    let model = spec.map_or_else(
                                                        || {
                                                            dev.board_info.as_ref().map_or(
                                                                "Unknown Camera",
                                                                BoardInfo::display_model,
                                                            )
                                                        },
                                                        |m| m.canonical_name,
                                                    );
                                                    ui.horizontal(|ui| {
                                                        badge_pill(
                                                            ui,
                                                            dev.family.short_label(),
                                                            Tone::Accent,
                                                            1.0,
                                                        );
                                                        ui.label(
                                                            RichText::new(model)
                                                                .strong()
                                                                .size(14.5)
                                                                .color(theme::TEXT_PRIMARY),
                                                        );
                                                        if let Some(m) = spec {
                                                            badge_pill(
                                                                ui,
                                                                m.sensor_tier_label(),
                                                                Tone::Neutral,
                                                                1.0,
                                                            );
                                                        }
                                                    });

                                                    let fw = dev
                                                        .board_info
                                                        .as_ref()
                                                        .and_then(|b| b.firmware.as_deref())
                                                        .unwrap_or("—");
                                                    let soc = dev
                                                        .board_info
                                                        .as_ref()
                                                        .and_then(|b| b.soc.as_deref())
                                                        .unwrap_or("—");
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{}  •  SoC {soc}  •  FW {fw}  •  {}",
                                                            dev.ip, dev.source
                                                        ))
                                                        .monospace()
                                                        .size(11.0)
                                                        .color(theme::TEXT_MUTED),
                                                    );
                                                });

                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if is_active {
                                                            badge_pill(
                                                                ui,
                                                                "Connected",
                                                                Tone::Success,
                                                                1.0,
                                                            );
                                                        } else if action_button(
                                                            ui,
                                                            None,
                                                            "Connect",
                                                            Tone::Accent,
                                                            true,
                                                            vec2(88.0, 34.0),
                                                        )
                                                        .clicked()
                                                        {
                                                            let target = match dev.family {
                                                                ProtocolFamily::Hf => {
                                                                    ConnectionTarget::Hf {
                                                                        ip: dev.ip,
                                                                        stream_url: None,
                                                                    }
                                                                }
                                                                ProtocolFamily::Ml => {
                                                                    ConnectionTarget::Ml {
                                                                        ip: dev.ip,
                                                                    }
                                                                }
                                                            };
                                                            self.connect_target(
                                                                ctx,
                                                                target,
                                                                PortOverrides::default(),
                                                                dev.board_info.clone(),
                                                            );
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                        ui.add_space(6.0);
                                    }
                                }
                            },
                        );

                        // Manual Connection Card
                        accordion_card(
                            ui,
                            "conn_manual",
                            Icon::Sliders,
                            "Manual Connection",
                            None,
                            true,
                            |ui| {
                                let prev = self.manual_mode;
                                if segmented_control(
                                    ui,
                                    "manual_mode_seg",
                                    &mut self.manual_mode,
                                    &[
                                        (ManualMode::Hf, "HF (5.1)"),
                                        (ManualMode::Ml, "ML (10.123)"),
                                        (ManualMode::RawUrl, "MJPEG URL"),
                                    ],
                                    34.0,
                                    1.0,
                                ) && self.manual_mode != prev
                                {
                                    self.manual_ip_or_url = match self.manual_mode {
                                        ManualMode::Hf => HF_DEFAULT_IP.to_string(),
                                        ManualMode::Ml => ML_DEFAULT_IP.to_string(),
                                        ManualMode::RawUrl => {
                                            "http://192.168.5.1:8080/stream".into()
                                        }
                                    };
                                }
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    let field_w = (ui.available_width() - 102.0).max(120.0);
                                    ui.add_sized(
                                        vec2(field_w, 36.0),
                                        styled_text_input(
                                            &mut self.manual_ip_or_url,
                                            "IP address or stream URL",
                                            false,
                                        ),
                                    );
                                    if action_button(
                                        ui,
                                        None,
                                        "Connect",
                                        Tone::Accent,
                                        true,
                                        vec2(92.0, 36.0),
                                    )
                                    .clicked()
                                    {
                                        match self.manual_mode {
                                            ManualMode::Hf => {
                                                if let Ok(ip) =
                                                    self.manual_ip_or_url.trim().parse::<Ipv4Addr>()
                                                {
                                                    self.connect_target(
                                                        ctx,
                                                        ConnectionTarget::Hf {
                                                            ip,
                                                            stream_url: None,
                                                        },
                                                        PortOverrides::default(),
                                                        None,
                                                    );
                                                } else {
                                                    self.show_toast("Invalid IPv4 address");
                                                }
                                            }
                                            ManualMode::Ml => {
                                                if let Ok(ip) =
                                                    self.manual_ip_or_url.trim().parse::<Ipv4Addr>()
                                                {
                                                    self.connect_target(
                                                        ctx,
                                                        ConnectionTarget::Ml { ip },
                                                        PortOverrides::default(),
                                                        None,
                                                    );
                                                } else {
                                                    self.show_toast("Invalid IPv4 address");
                                                }
                                            }
                                            ManualMode::RawUrl => {
                                                let url = self.manual_ip_or_url.trim().to_string();
                                                self.connect_target(
                                                    ctx,
                                                    ConnectionTarget::RawStream { url },
                                                    PortOverrides::default(),
                                                    None,
                                                );
                                            }
                                        }
                                    }
                                });
                            },
                        );

                        // Wi-Fi AP / STA Provisioning
                        accordion_card(
                            ui,
                            "conn_wifi_prov",
                            Icon::Wifi,
                            "Wi-Fi STA / SoftAP Provisioning",
                            None,
                            false,
                            |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    if action_button(
                                        ui,
                                        Some(Icon::Scan),
                                        "Scan APs",
                                        Tone::Neutral,
                                        false,
                                        vec2(102.0, 32.0),
                                    )
                                    .clicked()
                                    {
                                        self.send_cmd(SessionCommand::ScanWifiAps);
                                    }
                                    if action_button(
                                        ui,
                                        Some(Icon::Refresh),
                                        "Wi-Fi Info",
                                        Tone::Neutral,
                                        false,
                                        vec2(102.0, 32.0),
                                    )
                                    .clicked()
                                    {
                                        self.send_cmd(SessionCommand::QueryWifiInfo);
                                    }
                                    if action_button(
                                        ui,
                                        Some(Icon::Radio),
                                        "Start SoftAP",
                                        Tone::Neutral,
                                        false,
                                        vec2(114.0, 32.0),
                                    )
                                    .clicked()
                                    {
                                        self.send_cmd(SessionCommand::StartSoftAp);
                                    }
                                });

                                if !self.wifi_connected_ap.is_empty()
                                    || !self.wifi_self_ap.is_empty()
                                {
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "Connected: {}  |  Self AP: {}",
                                            self.wifi_connected_ap, self.wifi_self_ap
                                        ))
                                        .monospace()
                                        .size(11.5)
                                        .color(theme::ACCENT_BRIGHT),
                                    );
                                }
                                if !self.wifi_ap_list.is_empty() {
                                    ui.label(
                                        RichText::new(&self.wifi_ap_list)
                                            .monospace()
                                            .size(11.5)
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                }
                                ui.add_space(6.0);
                                ui.add_sized(
                                    vec2(ui.available_width(), 34.0),
                                    styled_text_input(&mut self.wifi_ssid, "Target SSID", false),
                                );
                                ui.add_space(6.0);
                                ui.add_sized(
                                    vec2(ui.available_width(), 34.0),
                                    styled_text_input(
                                        &mut self.wifi_password,
                                        "Wi-Fi Password",
                                        true,
                                    ),
                                );
                                ui.add_space(8.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new("Save").size(12.5).color(theme::TEXT_SECONDARY),
                                    );
                                    toggle_switch(ui, &mut self.wifi_save);
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new("ML Mode:")
                                            .size(12.5)
                                            .color(theme::TEXT_SECONDARY),
                                    );
                                    ui.add(egui::DragValue::new(&mut self.wifi_mode).range(0..=3));
                                    if action_button(
                                        ui,
                                        None,
                                        "Connect AP",
                                        Tone::Accent,
                                        false,
                                        vec2(102.0, 32.0),
                                    )
                                    .clicked()
                                    {
                                        let ssid = self.wifi_ssid.clone();
                                        let password = self.wifi_password.clone();
                                        let mode = self.wifi_mode;
                                        let save = self.wifi_save;
                                        self.send_cmd(SessionCommand::ConnectWifiAp {
                                            mode,
                                            ssid,
                                            password,
                                            save,
                                        });
                                    }
                                    if action_button(
                                        ui,
                                        None,
                                        "Forget AP",
                                        Tone::Danger,
                                        false,
                                        vec2(92.0, 32.0),
                                    )
                                    .clicked()
                                    {
                                        let ssid = self.wifi_ssid.clone();
                                        self.send_cmd(SessionCommand::ForgetWifiAp(ssid));
                                    }
                                });
                            },
                        );

                        // Board Info JSON Editor
                        accordion_card(
                            ui,
                            "conn_board_json",
                            Icon::Cpu,
                            "Board Info JSON",
                            None,
                            false,
                            |ui| {
                                ui.horizontal(|ui| {
                                    if action_button(
                                        ui,
                                        Some(Icon::Refresh),
                                        "Refresh",
                                        Tone::Neutral,
                                        false,
                                        vec2(96.0, 32.0),
                                    )
                                    .clicked()
                                    {
                                        self.send_cmd(SessionCommand::RefreshBoardInfo);
                                    }
                                    if action_button(
                                        ui,
                                        Some(Icon::Check),
                                        "Write to Device",
                                        Tone::Warn,
                                        false,
                                        vec2(132.0, 32.0),
                                    )
                                    .clicked()
                                    {
                                        let json = self.board_info_editor.clone();
                                        self.send_cmd(SessionCommand::UpdateBoardInfoJson(json));
                                    }
                                });
                                ui.add_space(6.0);
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.board_info_editor)
                                        .code_editor()
                                        .desired_rows(7)
                                        .desired_width(f32::INFINITY),
                                );
                            },
                        );

                        // Firmware OTA
                        accordion_card(
                            ui,
                            "conn_ota",
                            Icon::Download,
                            "Firmware OTA Update",
                            None,
                            false,
                            |ui| {
                                ui.add_sized(
                                    vec2(ui.available_width(), 34.0),
                                    styled_text_input(&mut self.ota_url, "Firmware HTTP URL", false),
                                );
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    let ip_w = (ui.available_width() - 98.0).max(100.0);
                                    ui.add_sized(
                                        vec2(ip_w, 34.0),
                                        styled_text_input(
                                            &mut self.ota_ml_ip,
                                            "ML Server IP",
                                            false,
                                        ),
                                    );
                                    ui.add_sized(
                                        vec2(88.0, 34.0),
                                        styled_text_input(&mut self.ota_ml_port, "Port", false),
                                    );
                                });
                                ui.add_space(8.0);
                                if action_button(
                                    ui,
                                    Some(Icon::Download),
                                    "Start OTA Update",
                                    Tone::Warn,
                                    false,
                                    vec2(156.0, 34.0),
                                )
                                .clicked()
                                {
                                    let ml_ip = self.ota_ml_ip.trim().parse::<Ipv4Addr>().ok();
                                    let ml_port =
                                        self.ota_ml_port.trim().parse::<u16>().unwrap_or(8080);
                                    let url = self.ota_url.clone();
                                    self.send_cmd(SessionCommand::StartOta {
                                        url,
                                        ml_ip,
                                        ml_port,
                                    });
                                }
                            },
                        );

                        // BLE GATT Provisioning
                        accordion_card(
                            ui,
                            "conn_ble",
                            Icon::Bluetooth,
                            "BLE GATT Provisioning (0xFE01)",
                            None,
                            false,
                            |ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Service: {BLE_SERVICE_UUID}\nWrite:   {BLE_WRITE_CHAR_UUID}\nNotify:  {BLE_NOTIFY_CHAR_UUID}"
                                    ))
                                    .monospace()
                                    .size(11.0)
                                    .color(theme::TEXT_MUTED),
                                );
                                ui.add_space(6.0);
                                ui.add_sized(
                                    vec2(ui.available_width(), 34.0),
                                    styled_text_input(
                                        &mut self.ble_json_input,
                                        "Config JSON",
                                        false,
                                    ),
                                );
                                let wire = encode_ble_config_write(&self.ble_json_input);
                                let mut hex = String::with_capacity(wire.len() * 3);
                                for b in &wire {
                                    let _ = write!(hex, "{b:02X} ");
                                }
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(format!("0xFE02 ({} B): {hex}", wire.len()))
                                        .monospace()
                                        .size(11.0)
                                        .color(theme::ACCENT_BRIGHT),
                                );
                            },
                        );

                        // Protocol Log Console
                        let log_count = format!("{}", self.logs.len());
                        accordion_card(
                            ui,
                            "conn_logs",
                            Icon::Terminal,
                            "Protocol Log",
                            Some(&log_count),
                            true,
                            |ui| {
                                if !self.wifi_status_line.is_empty() {
                                    ui.label(
                                        RichText::new(&self.wifi_status_line)
                                            .monospace()
                                            .size(11.5)
                                            .color(theme::SUCCESS),
                                    );
                                    ui.add_space(4.0);
                                }
                                ui.horizontal(|ui| {
                                    if action_button(
                                        ui,
                                        Some(Icon::Copy),
                                        "Copy Logs",
                                        Tone::Neutral,
                                        false,
                                        vec2(106.0, 30.0),
                                    )
                                    .clicked()
                                    {
                                        let all = self
                                            .logs
                                            .iter()
                                            .cloned()
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                        ctx.copy_text(all);
                                        self.show_toast("Copied protocol logs");
                                    }
                                    if action_button(
                                        ui,
                                        Some(Icon::Trash),
                                        "Clear",
                                        Tone::Neutral,
                                        false,
                                        vec2(82.0, 30.0),
                                    )
                                    .clicked()
                                    {
                                        self.logs.clear();
                                    }
                                });
                                ui.add_space(6.0);
                                egui::Frame::new()
                                    .fill(Color32::from_gray(13))
                                    .corner_radius(CornerRadius::same(10))
                                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                    .inner_margin(Margin::symmetric(10, 8))
                                    .show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        egui::ScrollArea::vertical()
                                            .max_height(210.0)
                                            .auto_shrink([false, true])
                                            .show(ui, |ui| {
                                                if self.logs.is_empty() {
                                                    ui.label(
                                                        RichText::new("No log entries.")
                                                            .monospace()
                                                            .size(11.0)
                                                            .color(theme::TEXT_MUTED),
                                                    );
                                                } else {
                                                    for line in self.logs.iter().rev().take(50) {
                                                        ui.label(
                                                            RichText::new(line)
                                                                .monospace()
                                                                .size(11.0)
                                                                .color(log_line_color(line)),
                                                        );
                                                    }
                                                }
                                            });
                                    });
                            },
                        );
                    });
            });
    }

    // ── Media Gallery Tab & Lightbox ─────────────────────────────────────────

    fn ensure_gallery_thumbs(&mut self, ctx: &egui::Context, visible_paths: &[PathBuf]) {
        // Load at most 2 new thumbnails per frame to keep UI scrolling silky smooth
        let mut loaded = 0usize;
        for path in visible_paths {
            if self.gallery_thumbs.contains_key(path) {
                continue;
            }
            if let Ok(bytes) = std::fs::read(path)
                && let Ok(img) = image::load_from_memory(&bytes)
            {
                let thumb = img.thumbnail(320, 240).to_rgba8();
                let ci = ColorImage::from_rgba_unmultiplied(
                    [thumb.width() as usize, thumb.height() as usize],
                    thumb.as_raw(),
                );
                let key = format!("thumb_{}", path.display());
                let handle = ctx.load_texture(key, ci, TextureOptions::LINEAR);
                self.gallery_thumbs.insert(path.clone(), handle);
                loaded += 1;
                if loaded >= 2 {
                    ctx.request_repaint();
                    break;
                }
            }
        }
    }

    fn draw_gallery_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let photo_count = self
            .gallery_items
            .iter()
            .filter(|i| i.kind == GalleryKind::Photo)
            .count();
        let video_count = self.gallery_items.len().saturating_sub(photo_count);

        let filtered: Vec<GalleryItem> = self
            .gallery_items
            .iter()
            .filter(|item| match self.gallery_filter {
                GalleryFilter::All => true,
                GalleryFilter::Photos => item.kind == GalleryKind::Photo,
                GalleryFilter::Videos => item.kind == GalleryKind::Video,
            })
            .cloned()
            .collect();

        let photo_paths: Vec<PathBuf> = filtered
            .iter()
            .filter(|i| i.kind == GalleryKind::Photo)
            .map(|i| i.path.clone())
            .collect();
        self.ensure_gallery_thumbs(ctx, &photo_paths);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let avail_w = ui.available_width();
                let content_w = (avail_w - 28.0).clamp(280.0, 820.0);
                let side_pad = ((avail_w - content_w) * 0.5).max(14.0);

                egui::Frame::new()
                    .inner_margin(Margin {
                        left: cast_i8(side_pad),
                        right: cast_i8(side_pad),
                        top: 14,
                        bottom: 18,
                    })
                    .show(ui, |ui| {
                        ui.set_max_width(content_w);
                        ui.spacing_mut().item_spacing.y = 12.0;

                        // Header
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    RichText::new("Media Gallery")
                                        .strong()
                                        .size(20.0)
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{photo_count} photo{}  •  {video_count} video{}  •  {}",
                                        if photo_count == 1 { "" } else { "s" },
                                        if video_count == 1 { "" } else { "s" },
                                        self.gallery_dir.display()
                                    ))
                                    .size(11.5)
                                    .color(theme::TEXT_MUTED),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_button(
                                    ui,
                                    Icon::Refresh,
                                    34.0,
                                    Tone::Neutral,
                                    "Refresh gallery",
                                    1.0,
                                )
                                .clicked()
                                {
                                    self.gallery_items = list_gallery(&self.gallery_dir);
                                }
                            });
                        });

                        // Filter Segmented Control
                        let all_lbl = format!("All ({})", self.gallery_items.len());
                        let pho_lbl = format!("Photos ({photo_count})");
                        let vid_lbl = format!("Videos ({video_count})");
                        segmented_control(
                            ui,
                            "gallery_filter_seg",
                            &mut self.gallery_filter,
                            &[
                                (GalleryFilter::All, all_lbl.as_str()),
                                (GalleryFilter::Photos, pho_lbl.as_str()),
                                (GalleryFilter::Videos, vid_lbl.as_str()),
                            ],
                            34.0,
                            1.0,
                        );

                        // Empty state
                        if filtered.is_empty() {
                            theme::card_frame(Margin::symmetric(20, 32)).show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.vertical_centered(|ui| {
                                    let (ic_r, _) =
                                        ui.allocate_exact_size(Vec2::splat(42.0), Sense::hover());
                                    paint_icon(ui.painter(), ic_r, Icon::Gallery, theme::TEXT_MUTED);
                                    ui.add_space(10.0);
                                    ui.label(
                                        RichText::new("No captures yet")
                                            .strong()
                                            .size(15.5)
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(
                                            "Photos and MJPEG AVI recordings captured from Live View will appear here.",
                                        )
                                        .size(12.5)
                                        .color(theme::TEXT_MUTED),
                                    );
                                });
                            });
                            return;
                        }

                        // Responsive thumbnail grid (2 cols on phone, 3 on tablet, 4 on wide desktop)
                        let cols = if content_w >= 720.0 {
                            4
                        } else if content_w >= 480.0 {
                            3
                        } else {
                            2
                        };
                        let gap = 10.0;
                        #[allow(clippy::cast_precision_loss)]
                        let card_w = ((content_w - gap * (cols - 1) as f32) / cols as f32).max(120.0);
                        let thumb_h = (card_w * 0.72).clamp(96.0, 180.0);

                        let mut to_open: Option<PathBuf> = None;
                        let mut to_delete: Option<PathBuf> = None;

                        for chunk in filtered.chunks(cols) {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                for item in chunk {
                                    let is_selected =
                                        self.selected_photo_path.as_ref() == Some(&item.path);
                                    egui::Frame::new()
                                        .fill(theme::SURFACE_CARD)
                                        .corner_radius(CornerRadius::same(13))
                                        .stroke(Stroke::new(
                                            1.0,
                                            if is_selected {
                                                theme::ACCENT_BORDER
                                            } else {
                                                theme::BORDER_SUBTLE
                                            },
                                        ))
                                        .inner_margin(Margin::same(6))
                                        .show(ui, |ui| {
                                            ui.set_width(card_w - 12.0);
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 6.0;
                                                let media_w = ui.available_width();
                                                let (media_rect, media_resp) =
                                                    ui.allocate_exact_size(
                                                        vec2(media_w, thumb_h),
                                                        Sense::click(),
                                                    );

                                                // Rounded dark backdrop
                                                ui.painter().rect_filled(
                                                    media_rect,
                                                    CornerRadius::same(9),
                                                    Color32::from_gray(13),
                                                );

                                                match item.kind {
                                                    GalleryKind::Photo => {
                                                        if let Some(tex) =
                                                            self.gallery_thumbs.get(&item.path)
                                                        {
                                                            paint_cover_image(
                                                                ui.painter(),
                                                                media_rect,
                                                                tex,
                                                                9.0,
                                                            );
                                                        } else {
                                                            let ic_r = Rect::from_center_size(
                                                                media_rect.center(),
                                                                Vec2::splat(26.0),
                                                            );
                                                            paint_icon(
                                                                ui.painter(),
                                                                ic_r,
                                                                Icon::Photo,
                                                                theme::TEXT_MUTED,
                                                            );
                                                        }
                                                        if media_resp.clicked() {
                                                            to_open = Some(item.path.clone());
                                                        }
                                                    }
                                                    GalleryKind::Video => {
                                                        let ic_r = Rect::from_center_size(
                                                            pos2(
                                                                media_rect.center().x,
                                                                media_rect.center().y - 6.0,
                                                            ),
                                                            Vec2::splat(30.0),
                                                        );
                                                        paint_icon(
                                                            ui.painter(),
                                                            ic_r,
                                                            Icon::Film,
                                                            theme::ACCENT_BRIGHT,
                                                        );
                                                        ui.painter().text(
                                                            pos2(
                                                                media_rect.center().x,
                                                                media_rect.center().y + 20.0,
                                                            ),
                                                            Align2::CENTER_CENTER,
                                                            "MJPEG AVI",
                                                            FontId::monospace(10.5),
                                                            theme::TEXT_MUTED,
                                                        );
                                                    }
                                                }

                                                // Top-left format pill badge inside media frame
                                                let kind_lbl = match item.kind {
                                                    GalleryKind::Photo => "JPG",
                                                    GalleryKind::Video => "AVI",
                                                };
                                                let pill_r = Rect::from_min_size(
                                                    pos2(
                                                        media_rect.min.x + 6.0,
                                                        media_rect.min.y + 6.0,
                                                    ),
                                                    vec2(34.0, 18.0),
                                                );
                                                ui.painter().rect_filled(
                                                    pill_r,
                                                    CornerRadius::same(6),
                                                    Color32::from_rgba_unmultiplied(14, 14, 14, 200),
                                                );
                                                ui.painter().text(
                                                    pill_r.center(),
                                                    Align2::CENTER_CENTER,
                                                    kind_lbl,
                                                    FontId::monospace(10.0),
                                                    if item.kind == GalleryKind::Photo {
                                                        theme::ACCENT_BRIGHT
                                                    } else {
                                                        theme::SUCCESS
                                                    },
                                                );

                                                // Hover border highlight for photos
                                                if item.kind == GalleryKind::Photo
                                                    && media_resp.hovered()
                                                {
                                                    ui.painter().rect_stroke(
                                                        media_rect,
                                                        CornerRadius::same(9),
                                                        Stroke::new(1.5, theme::ACCENT_BORDER),
                                                        StrokeKind::Inside,
                                                    );
                                                }

                                                // Metadata footer row
                                                ui.horizontal(|ui| {
                                                    ui.vertical(|ui| {
                                                        ui.spacing_mut().item_spacing.y = 1.0;
                                                        ui.label(
                                                            RichText::new(
                                                                widgets::format_epoch_short(
                                                                    item.modified_epoch_secs,
                                                                ),
                                                            )
                                                            .size(11.0)
                                                            .color(theme::TEXT_PRIMARY),
                                                        );
                                                        ui.label(
                                                            RichText::new(widgets::format_bytes(
                                                                item.size_bytes,
                                                            ))
                                                            .monospace()
                                                            .size(10.5)
                                                            .color(theme::TEXT_MUTED),
                                                        );
                                                    });
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            if icon_button(
                                                                ui,
                                                                Icon::Trash,
                                                                26.0,
                                                                Tone::Danger,
                                                                "Delete file",
                                                                1.0,
                                                            )
                                                            .clicked()
                                                            {
                                                                to_delete = Some(item.path.clone());
                                                            }
                                                        },
                                                    );
                                                });
                                            });
                                        });
                                }
                            });
                        }

                        if let Some(p) = to_open {
                            self.open_gallery_photo(ctx, &p);
                        }
                        if let Some(p) = to_delete {
                            self.delete_gallery_item(&p);
                        }
                    });
            });

        // Full-screen Lightbox Preview Overlay
        if self.selected_photo_tex.is_some() {
            self.draw_gallery_lightbox(ctx, &photo_paths);
        }
    }

    fn draw_gallery_lightbox(&mut self, ctx: &egui::Context, photo_paths: &[PathBuf]) {
        let Some(selected_path) = self.selected_photo_path.clone() else {
            return;
        };
        let Some(tex) = self.selected_photo_tex.clone() else {
            return;
        };
        let safe = ctx.content_rect();

        egui::Area::new(egui::Id::unique("gallery_lightbox"))
            .order(egui::Order::Foreground)
            .fixed_pos(safe.min)
            .show(ctx, |ui| {
                ui.set_min_size(safe.size());
                ui.set_max_size(safe.size());
                let bg_resp = ui.allocate_rect(safe, Sense::click());
                ui.painter()
                    .rect_filled(safe, 0.0, Color32::from_rgba_unmultiplied(9, 9, 9, 232));

                let modal_w = (safe.width() - 28.0).min(760.0);
                let modal_h = (safe.height() - 36.0).min(640.0);
                let modal_rect = Rect::from_center_size(safe.center(), vec2(modal_w, modal_h));

                let mut close_now = bg_resp.clicked()
                    && bg_resp
                        .interact_pointer_pos()
                        .is_none_or(|p| !modal_rect.contains(p));
                let mut nav_target: Option<PathBuf> = None;
                let mut delete_now = false;

                let cur_idx = photo_paths.iter().position(|p| p == &selected_path);
                let prev_path = cur_idx
                    .and_then(|i| i.checked_sub(1))
                    .and_then(|i| photo_paths.get(i))
                    .cloned();
                let next_path = cur_idx.and_then(|i| photo_paths.get(i + 1)).cloned();

                ui.scope_builder(egui::UiBuilder::new().max_rect(modal_rect), |ui| {
                    theme::sheet_glass_frame(18, Margin::same(14)).show(ui, |ui| {
                        ui.set_min_size(modal_rect.size() - vec2(28.0, 28.0));
                        ui.vertical(|ui| {
                            // Top bar: filename + dims + close
                            ui.horizontal(|ui| {
                                let name = selected_path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("photo.jpg");
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    ui.label(
                                        RichText::new(name)
                                            .strong()
                                            .size(14.0)
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                    if let Some([w, h]) = self.selected_photo_dims {
                                        ui.label(
                                            RichText::new(format!("{w} × {h} px"))
                                                .monospace()
                                                .size(11.0)
                                                .color(theme::TEXT_MUTED),
                                        );
                                    }
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if icon_button(
                                            ui,
                                            Icon::Close,
                                            32.0,
                                            Tone::Neutral,
                                            "Close (Esc)",
                                            1.0,
                                        )
                                        .clicked()
                                        {
                                            close_now = true;
                                        }
                                        if icon_button(
                                            ui,
                                            Icon::Trash,
                                            32.0,
                                            Tone::Danger,
                                            "Delete photo",
                                            1.0,
                                        )
                                        .clicked()
                                        {
                                            delete_now = true;
                                        }
                                    },
                                );
                            });

                            ui.add_space(10.0);

                            // Framed full photo area
                            let img_h = (ui.available_height() - 48.0).max(160.0);
                            let img_w = ui.available_width();
                            let (frame_rect, _) =
                                ui.allocate_exact_size(vec2(img_w, img_h), Sense::hover());
                            ui.painter().rect_filled(
                                frame_rect,
                                CornerRadius::same(12),
                                theme::VIEWPORT_BG,
                            );
                            let tsz = tex.resolution_vec2();
                            let scale = (frame_rect.width() / tsz.x.max(1.0))
                                .min(frame_rect.height() / tsz.y.max(1.0));
                            let draw_rect =
                                Rect::from_center_size(frame_rect.center(), tsz * scale);
                            ui.painter().image(
                                tex.id(),
                                draw_rect,
                                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );

                            ui.add_space(10.0);

                            // Bottom prev/next navigation bar
                            ui.horizontal(|ui| {
                                ui.add_enabled_ui(prev_path.is_some(), |ui| {
                                    if action_button(
                                        ui,
                                        Some(Icon::ChevronLeft),
                                        "Previous",
                                        Tone::Neutral,
                                        false,
                                        vec2(108.0, 34.0),
                                    )
                                    .clicked()
                                    {
                                        nav_target.clone_from(&prev_path);
                                    }
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.add_enabled_ui(next_path.is_some(), |ui| {
                                            if action_button(
                                                ui,
                                                Some(Icon::ChevronRight),
                                                "Next",
                                                Tone::Neutral,
                                                false,
                                                vec2(96.0, 34.0),
                                            )
                                            .clicked()
                                            {
                                                nav_target.clone_from(&next_path);
                                            }
                                        });
                                    },
                                );
                            });
                        });
                    });
                });

                if delete_now {
                    self.delete_gallery_item(&selected_path);
                } else if close_now {
                    self.selected_photo_path = None;
                    self.selected_photo_tex = None;
                    self.selected_photo_dims = None;
                } else if let Some(target) = nav_target {
                    self.open_gallery_photo(ctx, &target);
                }
            });
    }
}

impl Drop for BebirdApp {
    fn drop(&mut self) {
        self.passive_stop.store(true, Ordering::Relaxed);
        self.stop_recording();
    }
}

impl eframe::App for BebirdApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        #[cfg(target_os = "android")]
        if let Some(android) = &self.android {
            let ppp = ctx.pixels_per_point();
            #[allow(clippy::cast_possible_truncation)]
            let screen_key = raw_input.screen_rect.map_or([0, 0], |r| {
                [
                    (r.width() * ppp).round() as i32,
                    (r.height() * ppp).round() as i32,
                ]
            });
            let needs_refresh = match self.cached_safe_area {
                Some((key, _, at)) => key != screen_key || at.elapsed() >= Duration::from_secs(2),
                None => true,
            };
            if needs_refresh && let Ok(kept) = android.safe_area_pixels() {
                let insets = egui::SafeAreaInsets(kept / ppp);
                self.cached_safe_area = Some((screen_key, insets, Instant::now()));
            }
            if let Some((_, insets, _)) = self.cached_safe_area {
                raw_input.safe_area_insets = Some(insets);
            }
        }
        #[cfg(not(target_os = "android"))]
        let _ = (ctx, raw_input);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::BG_BASE.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_background(&ctx);
        self.handle_shortcuts(&ctx);

        let now = Instant::now();
        let angle_animating = self.gyro_stabilize && self.gyro_smoother.tick(now);

        let live_streaming = self.is_live_streaming();
        if live_streaming
            && self.hud_visible
            && now.saturating_duration_since(self.hud_last_activity) >= HUD_AUTO_HIDE_DELAY
        {
            self.hud_visible = false;
        }

        let controls_open = self.tab == Tab::Controls;
        let show_hud = controls_open || !live_streaming || self.hud_visible;
        let hud_alpha = ctx.animate_bool(widgets::anim_id("hud_fade"), show_hud);
        let hud_fading = hud_alpha > 0.01 && hud_alpha < 0.99;

        #[cfg(target_os = "android")]
        let wifi_pending = self.last_wifi_req_state == WifiRequestState::Requesting
            || self.pending_wifi_scan_at.is_some();
        #[cfg(not(target_os = "android"))]
        let wifi_pending = false;

        let visual_anim = angle_animating
            || hud_fading
            || self.shutter_flash_at.is_some()
            || self.scan_in_progress
            || (self.session.is_some() && self.video_tex.is_none());

        if visual_anim {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if wifi_pending || self.toast.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        } else if self.avi_writer.is_some() || (live_streaming && self.hud_visible) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        let full_rect = ui.max_rect();
        ui.painter().rect_filled(full_rect, 0.0, theme::BG_BASE);

        let safe = ctx.content_rect();
        let top_h = 44.0;
        let bottom_h = 58.0;

        if matches!(self.tab, Tab::Live | Tab::Controls) {
            let hud_margin = 10.0;
            let hud_w = (safe.width() - hud_margin * 2.0).min(620.0);
            let hud_x0 = safe.center().x - hud_w * 0.5;
            let top_y0 = safe.min.y + 8.0;
            let nav_y0 = safe.max.y - 8.0 - bottom_h;

            let is_wide_sheet = safe.width() >= 640.0;
            let controls_sheet_rect = if controls_open {
                let avail_top = top_y0 + top_h + 10.0;
                let avail_bot = (nav_y0 - 8.0).max(avail_top + 140.0);
                if is_wide_sheet {
                    let sheet_w = (safe.width() * 0.42).clamp(320.0, 395.0);
                    Rect::from_min_max(
                        pos2(safe.max.x - hud_margin - sheet_w, avail_top),
                        pos2(safe.max.x - hud_margin, avail_bot),
                    )
                } else {
                    let sheet_h = ((avail_bot - avail_top) * 0.54)
                        .clamp(240.0, (avail_bot - avail_top).max(240.0));
                    Rect::from_min_max(
                        pos2(hud_x0, (avail_bot - sheet_h).max(avail_top)),
                        pos2(hud_x0 + hud_w, avail_bot),
                    )
                }
            } else {
                Rect::NOTHING
            };

            let mut excluded = Vec::new();
            if show_hud {
                if self.last_top_hud_rect != Rect::NOTHING {
                    excluded.push(self.last_top_hud_rect);
                }
                if controls_open {
                    excluded.push(controls_sheet_rect);
                }
                if self.last_bottom_hud_rect != Rect::NOTHING {
                    excluded.push(self.last_bottom_hud_rect);
                }
            }

            // Full-window live video viewport
            ui.scope_builder(egui::UiBuilder::new().max_rect(full_rect), |ui| {
                self.draw_live_tab(ui, &ctx, safe, &excluded);
            });

            // Floating HUD overlays on Foreground layer with smooth fade opacity
            if hud_alpha > 0.02 {
                let top_resp = egui::Area::new(egui::Id::unique("floating_top_bar"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(pos2(hud_x0, top_y0))
                    .interactable(show_hud)
                    .show(&ctx, |ui| {
                        ui.multiply_opacity(hud_alpha);
                        ui.set_min_width(hud_w);
                        ui.set_max_width(hud_w);
                        self.draw_top_bar(ui, true, 1.0);
                    });
                self.last_top_hud_rect = top_resp.response.rect;

                if controls_open {
                    egui::Area::new(egui::Id::unique("floating_controls_sheet"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(controls_sheet_rect.min)
                        .show(&ctx, |ui| {
                            ui.set_min_size(controls_sheet_rect.size());
                            ui.set_max_size(controls_sheet_rect.size());
                            self.draw_controls_tab(ui, !is_wide_sheet);
                        });

                    let nav_resp = egui::Area::new(egui::Id::unique("floating_controls_nav"))
                        .order(egui::Order::Foreground)
                        .pivot(Align2::CENTER_BOTTOM)
                        .fixed_pos(pos2(safe.center().x, safe.max.y - 8.0))
                        .show(&ctx, |ui| {
                            ui.set_min_width(hud_w);
                            ui.set_max_width(hud_w);
                            self.draw_bottom_nav(ui, true, 1.0);
                        });
                    self.last_bottom_hud_rect = nav_resp.response.rect;
                } else {
                    let bot_resp = egui::Area::new(egui::Id::unique("floating_bottom_hud"))
                        .order(egui::Order::Foreground)
                        .pivot(Align2::CENTER_BOTTOM)
                        .fixed_pos(pos2(safe.center().x, safe.max.y - 8.0))
                        .interactable(show_hud)
                        .show(&ctx, |ui| {
                            ui.multiply_opacity(hud_alpha);
                            ui.set_min_width(hud_w);
                            ui.set_max_width(hud_w);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 7.0;
                                if live_streaming {
                                    self.draw_floating_live_controls(ui, 1.0);
                                }
                                self.draw_bottom_nav(ui, true, 1.0);
                            });
                        });
                    self.last_bottom_hud_rect = bot_resp.response.rect;
                }
            }
        } else {
            let top_rect = Rect::from_min_max(safe.min, pos2(safe.max.x, safe.min.y + top_h));
            let bottom_rect = Rect::from_min_max(pos2(safe.min.x, safe.max.y - bottom_h), safe.max);
            let body_rect = Rect::from_min_max(
                pos2(safe.min.x, top_rect.max.y),
                pos2(safe.max.x, bottom_rect.min.y),
            );

            ui.scope_builder(egui::UiBuilder::new().max_rect(top_rect), |ui| {
                self.draw_top_bar(ui, false, 1.0);
            });

            ui.scope_builder(
                egui::UiBuilder::new().max_rect(body_rect),
                |ui| match self.tab {
                    Tab::Live | Tab::Controls => unreachable!(),
                    Tab::Connect => self.draw_connect_tab(ui, &ctx),
                    Tab::Gallery => self.draw_gallery_tab(ui, &ctx),
                },
            );

            ui.scope_builder(egui::UiBuilder::new().max_rect(bottom_rect), |ui| {
                self.draw_bottom_nav(ui, false, 1.0);
            });
        }
    }
}

/// Renders the live camera texture using a GPU-accelerated `egui::Mesh` with rotation,
/// left/right ear horizontal mirroring, digital zoom, and optional circular optical lens mask.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn paint_otoscope_viewport(
    painter: &egui::Painter,
    rect: Rect,
    tex: &TextureHandle,
    angle_rad: f32,
    mirror_x: bool,
    zoom: f32,
    circular: bool,
) {
    let clipped = painter.with_clip_rect(rect);
    let center = rect.center();
    let tex_size = tex.resolution_vec2();
    let tex_w = tex_size.x.max(1.0);
    let tex_h = tex_size.y.max(1.0);
    let zoom = zoom.max(1.0);

    let apply_circle = circular && zoom <= 1.01;
    let mut mesh = Mesh::with_texture(tex.id());

    if apply_circle {
        let min_side = tex_w.min(tex_h);
        let uv_scale_x = min_side / tex_w;
        let uv_scale_y = min_side / tex_h;
        let (sin_a, cos_a) = angle_rad.sin_cos();
        let map_uv = |nx: f32, ny: f32| -> Pos2 {
            let mx = if mirror_x { -nx } else { nx };
            let rx = mx * cos_a - ny * sin_a;
            let ry = mx * sin_a + ny * cos_a;
            pos2(
                (0.5 + rx * 0.5 * uv_scale_x).clamp(0.0, 1.0),
                (0.5 + ry * 0.5 * uv_scale_y).clamp(0.0, 1.0),
            )
        };

        let radius = (rect.width().min(rect.height()) * 0.46).max(20.0);
        let segments: u32 = 72;
        mesh.vertices.push(egui::epaint::Vertex {
            pos: center,
            uv: map_uv(0.0, 0.0),
            color: Color32::WHITE,
        });

        for i in 0..=segments {
            let theta = (i as f32 / segments as f32) * TAU;
            let (s, c) = theta.sin_cos();
            let pos = pos2(center.x + c * radius, center.y + s * radius);
            let uv = map_uv(c, s);
            mesh.vertices.push(egui::epaint::Vertex {
                pos,
                uv,
                color: Color32::WHITE,
            });
            if i > 0 {
                mesh.indices.extend_from_slice(&[0, i, i + 1]);
            }
        }
        clipped.add(egui::Shape::mesh(mesh));

        // Refined optical bezel ring + subtle outer ambient halo + cardinal ticks
        clipped.circle_stroke(
            center,
            radius + 4.0,
            Stroke::new(3.0, Color32::from_rgba_unmultiplied(56, 189, 248, 28)),
        );
        clipped.circle_stroke(
            center,
            radius + 0.5,
            Stroke::new(1.5, Color32::from_rgba_unmultiplied(125, 232, 248, 175)),
        );
        for k in 0..4 {
            let a = (k as f32) * FRAC_PI_2;
            let (sa, ca) = a.sin_cos();
            clipped.line_segment(
                [
                    pos2(
                        center.x + ca * (radius - 7.0),
                        center.y + sa * (radius - 7.0),
                    ),
                    pos2(
                        center.x + ca * (radius + 1.0),
                        center.y + sa * (radius + 1.0),
                    ),
                ],
                Stroke::new(1.5, Color32::from_rgba_unmultiplied(186, 245, 255, 190)),
            );
        }
    } else {
        let base_scale = (rect.width() / tex_w).min(rect.height() / tex_h);
        let half_w = tex_w * base_scale * zoom * 0.5;
        let half_h = tex_h * base_scale * zoom * 0.5;

        let (sin_r, cos_r) = (-angle_rad).sin_cos();
        let corners = [
            (-half_w, -half_h, pos2(0.0, 0.0)),
            (half_w, -half_h, pos2(1.0, 0.0)),
            (half_w, half_h, pos2(1.0, 1.0)),
            (-half_w, half_h, pos2(0.0, 1.0)),
        ];
        for (lx, ly, uv) in corners {
            let mut rx = lx * cos_r - ly * sin_r;
            let ry = lx * sin_r + ly * cos_r;
            if mirror_x {
                rx = -rx;
            }
            mesh.vertices.push(egui::epaint::Vertex {
                pos: pos2(center.x + rx, center.y + ry),
                uv,
                color: Color32::WHITE,
            });
        }
        mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        clipped.add(egui::Shape::mesh(mesh));
    }
}

/// Paints a texture center-cropped ("object-fit: cover") with crisp GPU-rounded corners.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn paint_cover_image(painter: &egui::Painter, rect: Rect, tex: &TextureHandle, radius: f32) {
    let tsz = tex.resolution_vec2();
    let tex_aspect = tsz.x.max(1.0) / tsz.y.max(1.0);
    let box_aspect = rect.width().max(1.0) / rect.height().max(1.0);
    let uv = if tex_aspect > box_aspect {
        let keep = box_aspect / tex_aspect;
        let pad = (1.0 - keep) * 0.5;
        Rect::from_min_max(pos2(pad, 0.0), pos2(1.0 - pad, 1.0))
    } else {
        let keep = tex_aspect / box_aspect;
        let pad = (1.0 - keep) * 0.5;
        Rect::from_min_max(pos2(0.0, pad), pos2(1.0, 1.0 - pad))
    };
    let shape = egui::epaint::RectShape::filled(
        rect,
        CornerRadius::same(radius.round() as u8),
        Color32::WHITE,
    )
    .with_texture(tex.id(), uv);
    painter.add(shape);
}

fn log_line_color(line: &str) -> Color32 {
    if line.contains("ERROR") || line.contains("failed") || line.contains("error") {
        theme::DANGER
    } else if line.contains("OK") || line.contains("connected") || line.contains("identified") {
        theme::SUCCESS
    } else {
        theme::TEXT_SECONDARY
    }
}

#[allow(clippy::cast_possible_truncation)]
fn cast_i8(v: f32) -> i8 {
    v.round().clamp(0.0, 120.0) as i8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gyro_smoother_takes_shortest_arc_across_zero_wrap() {
        let mut s = GyroSmoother::default();
        s.push_sample(359.0);
        assert!((s.display_deg() - 359.0).abs() < 0.01);

        s.push_sample(3.0);
        let t0 = s.last_tick;
        for step in 1..=30 {
            s.tick(t0 + Duration::from_millis(step * 16));
        }
        let d = shortest_angle_delta_deg(359.0, s.display_deg());
        assert!(d > 0.0 && d <= 4.1, "expected small positive arc, got {d}");
    }

    #[test]
    fn format_helpers_produce_clean_labels() {
        assert_eq!(widgets::format_bytes(512), "512 B");
        assert_eq!(widgets::format_bytes(42 * 1024), "42.0 KB");
        assert_eq!(widgets::format_bytes(2 * 1_048_576), "2.0 MB");
        assert_eq!(widgets::format_epoch_short(0), "Unknown date");
        assert_eq!(
            widgets::format_epoch_short(1_700_000_000),
            "2023-11-14 22:13"
        );
    }

    #[test]
    fn ui_widgets_and_viewports_render_across_screen_sizes() {
        let ctx = egui::Context::default();
        theme::configure_theme(&ctx);
        let tex = ctx.load_texture(
            "test_frame",
            ColorImage::filled([64, 48], Color32::from_rgb(30, 80, 120)),
            TextureOptions::LINEAR,
        );

        for (w, h) in [(360.0_f32, 740.0_f32), (460.0, 840.0), (960.0, 720.0)] {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(w, h))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let rect = ui.max_rect();
                paint_otoscope_viewport(ui.painter(), rect, &tex, 0.35, false, 1.0, true);
                paint_otoscope_viewport(ui.painter(), rect, &tex, 0.35, true, 1.8, false);
                paint_otoscope_emblem(ui.painter(), rect.center(), 32.0, 0.4, true, Some(&tex));

                let mut sw = true;
                let mut seg = 0u8;
                let mut val = 50.0_f32;
                let _ = toggle_switch_row(ui, "Gyro Stabilization", &mut sw);
                let _ = segmented_control(ui, "t_seg", &mut seg, &[(0, "L"), (1, "R")], 34.0, 1.0);
                let _ = precision_slider(
                    ui,
                    "t_sld",
                    Some(Icon::Sun),
                    Some("LED"),
                    &mut val,
                    0.0..=100.0,
                    "50%",
                    None,
                    1.0,
                );
                let _ = shutter_button(ui, 48.0, 1.0);
                let _ = record_button(ui, true, 44.0, 1.0);
                let _ = pill_chip(ui, Some(Icon::Gyro), "Gyro", true, Tone::Accent, 1.0);
                let _ = action_button(
                    ui,
                    Some(Icon::Scan),
                    "Auto Connect",
                    Tone::Accent,
                    true,
                    vec2(160.0, 40.0),
                );
                accordion_card(ui, "t_acc", Icon::Cpu, "Specs", Some("HD"), true, |ui| {
                    spec_tile(ui, "SoC", "BK7252N");
                });
            });
            assert!(
                !output.shapes.is_empty(),
                "expected painted shapes for {w}x{h}"
            );
            output.textures_delta.clear();
        }
    }
}
