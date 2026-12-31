//! Main `egui` / `eframe` application implementing the full Bebird wireless camera UI
//! for Android and desktop targets.

#[cfg(target_os = "android")]
use crate::android::{AndroidPlatform, WifiRequestState};
use crate::media::{
    DecodedFrame, GalleryItem, GalleryKind, MjpegAviWriter, list_gallery, save_snapshot_jpeg,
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
use crossbeam_channel::{Receiver, unbounded};
use eframe::egui;
use egui::{
    Color32, ColorImage, Mesh, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions,
    Vec2,
};
use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::fmt::Write as _;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const BG_DARK: Color32 = Color32::from_rgb(14, 16, 22);
const PANEL_BG: Color32 = Color32::from_rgb(22, 26, 34);
const FLOAT_BG: Color32 = Color32::from_rgba_premultiplied(16, 20, 28, 205);
const FLOAT_BORDER: Color32 = Color32::from_rgba_premultiplied(80, 100, 130, 110);
const ACCENT: Color32 = Color32::from_rgb(56, 189, 248);
const SUCCESS: Color32 = Color32::from_rgb(52, 211, 153);
const WARN: Color32 = Color32::from_rgb(251, 191, 36);
const DANGER: Color32 = Color32::from_rgb(248, 113, 113);

const HUD_AUTO_HIDE_DELAY: Duration = Duration::from_millis(3500);

/// Shortest signed angular difference from `from_deg` to `to_deg` in `(-180.0, 180.0]`.
fn shortest_angle_delta_deg(from_deg: f32, to_deg: f32) -> f32 {
    ((to_deg - from_deg + 540.0).rem_euclid(360.0)) - 180.0
}

/// Shortest-arc, velocity-adaptive circular exponential smoother for noisy gyro angles.
/// Eliminates integer-degree jitter while staying responsive to deliberate rotations and
/// avoiding `0° <-> 360°` wraparound glitches.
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
        let abs_d = delta.abs();
        if abs_d >= 2.0 {
            // Blend new sample into filtered target (rejects single-frame spikes while tracking turns)
            let w = if abs_d >= 12.0 { 0.7 } else { 0.45 };
            self.target_deg = (self.target_deg + delta * w).rem_euclid(360.0);
        } else {
            // Very gentle drift tracking inside the 2° jitter band
            self.target_deg = (self.target_deg + delta * 0.12).rem_euclid(360.0);
        }
    }

    /// Advances the display angle smoothly toward the filtered target.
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
        if abs_d < 0.05 {
            self.display_deg = self.target_deg;
            return false;
        }
        // Smoothly ramp smoothing rate from calm (5.5/s) for micro-jitter to snappy (14/s) for turns
        let t = ((abs_d - 4.0) / 14.0).clamp(0.0, 1.0);
        let rate = 5.5 + t * 8.5;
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

/// Complete application state for `bebird-rs`.
pub struct BebirdApp {
    #[cfg(target_os = "android")]
    android: Option<AndroidPlatform>,

    gallery_dir: PathBuf,
    tab: Tab,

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
    pending_wifi_scan_at: Option<Instant>,
    #[cfg(target_os = "android")]
    p2p_ssid_prefix: String,
    #[cfg(target_os = "android")]
    p2p_exact_ssid: bool,
    #[cfg(target_os = "android")]
    p2p_passphrase: String,

    // Live video texture & viewport controls
    video_tex: Option<TextureHandle>,
    last_frame: Option<DecodedFrame>,
    fps: f32,
    fps_frames: u32,
    fps_window_start: Instant,
    circular_mask: bool,
    mirror_ear: bool, // false = Right ear, true = Left ear (horizontal flip)
    gyro_stabilize: bool,
    manual_angle_offset: f32,
    zoom: f32,
    live_angle_deg: f32,
    gyro_smoother: GyroSmoother,
    hud_visible: bool,
    hud_last_activity: Instant,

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
    avi_writer: Option<(MjpegAviWriter, Instant)>,
    gallery_items: Vec<GalleryItem>,
    selected_photo_path: Option<PathBuf>,
    selected_photo_tex: Option<TextureHandle>,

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
        configure_theme(&cc.egui_ctx);
        let _ = std::fs::create_dir_all(&gallery_dir);

        let (disc_tx, disc_rx) = unbounded::<DiscoveredDevice>();
        let passive_stop = Arc::new(AtomicBool::new(false));
        let repaint_ctx = cc.egui_ctx.clone();
        discovery::spawn_passive_listeners(Arc::clone(&passive_stop), move |dev| {
            let _ = disc_tx.send(dev);
            repaint_ctx.request_repaint();
        });

        let gallery_items = list_gallery(&gallery_dir);
        let mut logs = VecDeque::with_capacity(80);
        logs.push_back("Passive listeners active on UDP :58099 (HF) and :52110 (ML)".into());

        Self {
            #[cfg(target_os = "android")]
            android,
            gallery_dir,
            tab: Tab::Live,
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
            pending_wifi_scan_at: None,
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
            gyro_smoother: GyroSmoother::default(),
            hud_visible: true,
            hud_last_activity: Instant::now(),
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
            selected_photo_path: None,
            selected_photo_tex: None,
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
            // If an app-only WifiNetworkSpecifier link is already connected, keep its binding/IPs.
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
            // Bind client sockets explicitly to 127.0.0.1:0 so loopback traffic always
            // routes over `lo`, even if Android's ConnectivityManager.bindProcessToNetwork()
            // is currently bound to a Wi-Fi interface.
            Some(Ipv4Addr::LOCALHOST)
        } else {
            #[cfg(target_os = "android")]
            let p2p_bound = self.last_wifi_req_state == WifiRequestState::Connected;
            #[cfg(not(target_os = "android"))]
            let p2p_bound = false;

            if p2p_bound {
                // Match BebirdTube.Init(58090): bind to 0.0.0.0:0 so Android's
                // ConnectivityManager.bindProcessToNetwork(network) routes sockets cleanly.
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
        self.battery = None;
        self.sensor_telemetry = None;
        self.w30_status = None;
        self.fps = 0.0;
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
                self.gallery_items = list_gallery(&self.gallery_dir);
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("photo.jpg");
                self.show_toast(format!("Saved snapshot {name}"));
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
        match MjpegAviWriter::create(path, frame.width as u32, frame.height as u32, fps) {
            Ok(writer) => {
                self.avi_writer = Some((writer, Instant::now()));
                self.show_toast("Recording MJPEG AVI...");
            }
            Err(err) => self.show_toast(format!("Record failed: {err}")),
        }
    }

    fn stop_recording(&mut self) {
        if let Some((mut writer, _)) = self.avi_writer.take() {
            let frames = writer.frame_count();
            match writer.finish() {
                Ok(path) => {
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

    fn poll_background(&mut self, ctx: &egui::Context) {
        // Poll Android app-only WifiNetworkSpecifier link state transitions
        #[cfg(target_os = "android")]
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
                        self.show_toast("App-only camera Wi-Fi connected — settling link...");
                        self.pending_wifi_scan_at =
                            Some(Instant::now() + Duration::from_millis(600));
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
        #[cfg(target_os = "android")]
        if let Some(at) = self.pending_wifi_scan_at
            && Instant::now() >= at
        {
            self.pending_wifi_scan_at = None;
            self.start_active_scan(ctx, true);
        }

        // Passive discovery updates
        while let Ok(dev) = self.discovery_rx.try_recv() {
            self.merge_discovered(dev);
        }

        // Active scan completion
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
                    self.show_toast("No camera found — check Connect tab logs");
                    self.tab = Tab::Connect;
                }
            }
        }

        // Session events & frames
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
                    let raw = f32::from(s.angle_deg);
                    self.live_angle_deg = raw;
                    self.gyro_smoother.push_sample(raw);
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
                self.live_angle_deg = angle;
                self.gyro_smoother.push_sample(angle);
            }
            if let Some((writer, _)) = &mut self.avi_writer {
                let _ = writer.write_frame(&frame.raw_jpeg);
            }

            let image =
                ColorImage::from_rgba_unmultiplied([frame.width, frame.height], &frame.rgba);
            match &mut self.video_tex {
                Some(tex) => tex.set(image, TextureOptions::LINEAR),
                None => {
                    self.video_tex =
                        Some(ctx.load_texture("bebird_live_video", image, TextureOptions::LINEAR));
                }
            }
            self.last_frame = Some(frame);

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

        // Clear expired toast
        if let Some((_, until)) = &self.toast
            && Instant::now() >= *until
        {
            self.toast = None;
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

    fn draw_top_bar(&mut self, ui: &mut egui::Ui, floating: bool) {
        let frame = if floating {
            egui::Frame::new()
                .fill(FLOAT_BG)
                .corner_radius(14.0)
                .stroke(Stroke::new(1.0, FLOAT_BORDER))
                .inner_margin(egui::Margin::symmetric(12, 7))
        } else {
            egui::Frame::new()
                .fill(PANEL_BG)
                .inner_margin(egui::Margin::symmetric(12, 8))
        };
        frame.show(ui, |ui| {
            ui.horizontal(|ui| {
                let connected = self.session.is_some();
                let dot_color = if connected { SUCCESS } else { Color32::GRAY };
                let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                ui.painter()
                    .circle_filled(dot_rect.center(), 4.5, dot_color);

                let title = if connected {
                    let fam = self
                        .connected_family
                        .map_or("RAW", ProtocolFamily::short_label);
                    let spec = identify_model(self.board_info.as_ref(), self.remote_version);
                    let model = spec.map_or_else(
                        || {
                            self.board_info
                                .as_ref()
                                .map_or(self.connected_addr.as_str(), BoardInfo::display_model)
                        },
                        |m: &ModelSpec| m.canonical_name,
                    );
                    format!("[{fam}] {model}")
                } else {
                    "bebird-rs".to_string()
                };
                ui.label(
                    RichText::new(title)
                        .strong()
                        .size(15.0)
                        .color(Color32::WHITE),
                );

                if connected && self.fps > 0.1 {
                    ui.label(
                        RichText::new(format!("{:.0} fps", self.fps))
                            .small()
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Battery badge
                    if let Some(b) = self.battery {
                        let color = match b.state {
                            BatteryState::Charging => ACCENT,
                            BatteryState::Disconnected => DANGER,
                            BatteryState::Discharging if b.percent <= 20 => DANGER,
                            BatteryState::Discharging if b.percent <= 40 => WARN,
                            BatteryState::Discharging => SUCCESS,
                        };
                        let bolt = if b.state == BatteryState::Charging {
                            " ⚡"
                        } else {
                            ""
                        };
                        let label = if let Some(mv) = b.voltage_mv {
                            format!("{}%{bolt} ({:.2}V)", b.percent, f32::from(mv) / 1000.0)
                        } else {
                            format!("{}%{bolt}", b.percent)
                        };
                        ui.label(RichText::new(label).strong().color(color));
                    }

                    // Recording timer badge
                    if let Some((_, started)) = &self.avi_writer {
                        let secs = started.elapsed().as_secs();
                        ui.label(
                            RichText::new(format!("REC {:02}:{:02}", secs / 60, secs % 60))
                                .strong()
                                .color(DANGER),
                        );
                    }

                    // Live gyro readout
                    if self.session.is_some() {
                        ui.label(
                            RichText::new(format!("{:.1}°", self.gyro_smoother.display_deg()))
                                .color(Color32::from_rgb(186, 230, 253)),
                        );
                    }
                });
            });
        });
    }

    fn draw_bottom_nav(&mut self, ui: &mut egui::Ui, floating: bool) {
        let frame = if floating {
            egui::Frame::new()
                .fill(FLOAT_BG)
                .corner_radius(14.0)
                .stroke(Stroke::new(1.0, FLOAT_BORDER))
                .inner_margin(egui::Margin::symmetric(8, 6))
        } else {
            egui::Frame::new()
                .fill(PANEL_BG)
                .inner_margin(egui::Margin::symmetric(8, 6))
        };
        frame.show(ui, |ui| {
            ui.columns(4, |cols| {
                let tabs = [
                    (Tab::Live, "Live"),
                    (Tab::Controls, "Controls"),
                    (Tab::Connect, "Connect"),
                    (Tab::Gallery, "Gallery"),
                ];
                for (idx, (tab, label)) in tabs.into_iter().enumerate() {
                    let active = self.tab == tab;
                    let btn = egui::Button::new(
                        RichText::new(label).size(14.0).strong().color(if active {
                            BG_DARK
                        } else {
                            Color32::LIGHT_GRAY
                        }),
                    )
                    .fill(if active {
                        ACCENT
                    } else {
                        Color32::from_rgb(32, 37, 48)
                    })
                    .min_size(Vec2::new(cols[idx].available_width(), 38.0));
                    if cols[idx].add(btn).clicked() {
                        if self.tab == Tab::Controls && tab == Tab::Controls {
                            // Tapping active Controls button dismisses the floating sheet back to Live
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
    }

    #[allow(clippy::too_many_lines)]
    fn draw_live_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        safe: Rect,
        excluded_rects: &[Rect],
    ) {
        // 1. Live otoscope viewport fills the ENTIRE allocated rect (full window when streaming!)
        let vp_rect = ui.max_rect();
        let resp = ui.allocate_rect(vp_rect, Sense::click_and_drag());
        ui.painter()
            .rect_filled(vp_rect, 0.0, Color32::from_rgb(4, 5, 8));

        // Pinch / scroll zoom on viewport (only when pointer is not over a floating sheet/HUD)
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

        // Tap anywhere on the live video (outside floating HUD / Controls sheet):
        // - If Controls sheet is open: dismiss it back to Live.
        // - Otherwise when streaming: toggle floating HUD visibility.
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
        } else if self.session.is_some() {
            // Connected, waiting for first video frame — show live diagnostic log lines
            let center_rect = Rect::from_center_size(
                safe.center(),
                Vec2::new((safe.width() - 24.0).min(420.0), 220.0),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(center_rect), |ui| {
                egui::Frame::new()
                    .fill(PANEL_BG)
                    .corner_radius(14.0)
                    .stroke(Stroke::new(1.0, Color32::from_rgb(51, 65, 85)))
                    .inner_margin(12.0)
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Waiting for video from {}...",
                                    self.connected_addr
                                ))
                                .strong()
                                .size(15.0)
                                .color(ACCENT),
                            );
                            if !self.wifi_status_line.is_empty() {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(&self.wifi_status_line)
                                        .small()
                                        .color(Color32::GRAY),
                                );
                            }
                            ui.add_space(6.0);
                            for line in self.logs.iter().rev().take(6).rev() {
                                ui.label(
                                    RichText::new(line)
                                        .monospace()
                                        .size(11.0)
                                        .color(Color32::LIGHT_GRAY),
                                );
                            }
                        });
                    });
            });
        } else {
            // Disconnected welcome overlay with quick-start buttons
            let center_rect = Rect::from_center_size(
                safe.center(),
                Vec2::new((safe.width() - 32.0).min(360.0), 210.0),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(center_rect), |ui| {
                egui::Frame::new()
                    .fill(PANEL_BG)
                    .corner_radius(14.0)
                    .stroke(Stroke::new(1.0, Color32::from_rgb(51, 65, 85)))
                    .inner_margin(16.0)
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("No Camera Connected")
                                    .strong()
                                    .size(18.0)
                                    .color(Color32::WHITE),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(
                                    "Connect your phone to the Bebird Wi-Fi AP, then tap Auto Connect.",
                                )
                                .color(Color32::from_rgb(148, 163, 184)),
                            );
                            ui.add_space(12.0);
                            #[cfg(target_os = "android")]
                            {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Connect Camera Wi-Fi (App-Only)")
                                                .strong()
                                                .color(BG_DARK),
                                        )
                                        .fill(SUCCESS)
                                        .min_size(Vec2::new(260.0, 42.0)),
                                    )
                                    .clicked()
                                {
                                    self.request_app_only_camera_wifi();
                                }
                                ui.add_space(8.0);
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Auto Connect").strong().color(BG_DARK),
                                    )
                                    .fill(ACCENT)
                                    .min_size(Vec2::new(200.0, 38.0)),
                                )
                                .clicked()
                            {
                                self.start_active_scan(ctx, true);
                            }
                        });
                    });
            });
        }

        // Minimal recording pill even when the HUD is auto-hidden
        if streaming
            && !self.hud_visible
            && let Some((_, started)) = &self.avi_writer
        {
            let secs = started.elapsed().as_secs();
            let pill = Rect::from_min_size(
                Pos2::new(safe.min.x + 12.0, safe.min.y + 10.0),
                Vec2::new(92.0, 26.0),
            );
            ui.painter().rect_filled(pill, 13.0, FLOAT_BG);
            ui.painter().text(
                pill.center(),
                egui::Align2::CENTER_CENTER,
                format!("● REC {:02}:{:02}", secs / 60, secs % 60),
                egui::FontId::proportional(12.0),
                DANGER,
            );
        }

        // Toast overlay (floats cleanly below top bar if visible, or near top safe edge)
        if let Some((msg, _)) = &self.toast {
            let toast_y = if !streaming || self.hud_visible {
                safe.top() + 68.0
            } else {
                safe.top() + 24.0
            };
            let toast_rect = Rect::from_center_size(
                Pos2::new(safe.center().x, toast_y),
                Vec2::new((safe.width() - 32.0).min(360.0), 30.0),
            );
            ui.painter()
                .rect_filled(toast_rect, 15.0, Color32::from_black_alpha(205));
            ui.painter().text(
                toast_rect.center(),
                egui::Align2::CENTER_CENTER,
                msg,
                egui::FontId::proportional(13.0),
                Color32::WHITE,
            );
        }
    }

    #[allow(clippy::too_many_lines)]
    fn draw_floating_live_controls(&mut self, ui: &mut egui::Ui) {
        let mut interacted = false;
        egui::Frame::new()
            .fill(FLOAT_BG)
            .corner_radius(16.0)
            .stroke(Stroke::new(1.0, FLOAT_BORDER))
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                // Row 1: Primary capture & actuator buttons
                ui.columns(4, |cols| {
                    if cols[0]
                        .add(
                            egui::Button::new(RichText::new("Photo").strong())
                                .min_size(Vec2::new(cols[0].available_width(), 38.0)),
                        )
                        .clicked()
                    {
                        self.take_snapshot();
                        interacted = true;
                    }

                    let rec = self.avi_writer.is_some();
                    if cols[1]
                        .add(
                            egui::Button::new(
                                RichText::new(if rec { "Stop Rec" } else { "Record" })
                                    .strong()
                                    .color(if rec {
                                        Color32::WHITE
                                    } else {
                                        Color32::LIGHT_GRAY
                                    }),
                            )
                            .fill(if rec {
                                DANGER
                            } else {
                                Color32::from_rgb(38, 44, 58)
                            })
                            .min_size(Vec2::new(cols[1].available_width(), 38.0)),
                        )
                        .clicked()
                    {
                        self.toggle_recording();
                        interacted = true;
                    }

                    let tw_open = self.tweezers == TweezerState::Open;
                    if cols[2]
                        .add(
                            egui::Button::new(
                                RichText::new(if tw_open { "Twz: Open" } else { "Twz: Closed" })
                                    .strong(),
                            )
                            .fill(if tw_open {
                                SUCCESS
                            } else {
                                Color32::from_rgb(38, 44, 58)
                            })
                            .min_size(Vec2::new(cols[2].available_width(), 38.0)),
                        )
                        .clicked()
                    {
                        let next = self.tweezers.toggled();
                        self.tweezers = next;
                        self.send_cmd(SessionCommand::SetTweezers(next));
                        interacted = true;
                    }

                    let ear_lbl = if self.mirror_ear {
                        "Left Ear"
                    } else {
                        "Right Ear"
                    };
                    if cols[3]
                        .add(
                            egui::Button::new(RichText::new(ear_lbl).strong())
                                .fill(if self.mirror_ear {
                                    ACCENT
                                } else {
                                    Color32::from_rgb(38, 44, 58)
                                })
                                .min_size(Vec2::new(cols[3].available_width(), 38.0)),
                        )
                        .clicked()
                    {
                        self.mirror_ear = !self.mirror_ear;
                        interacted = true;
                    }
                });

                ui.add_space(6.0);

                // Row 2: Brightness & zoom sliders
                ui.horizontal(|ui| {
                    ui.label("LED");
                    let mut b = self.brightness;
                    let slider = ui.add(
                        egui::Slider::new(&mut b, 0..=100)
                            .suffix("%")
                            .clamping(egui::SliderClamping::Always),
                    );
                    if slider.changed() {
                        self.brightness = b;
                        self.send_cmd(SessionCommand::SetBrightness {
                            value: b,
                            commit: false,
                        });
                        interacted = true;
                    }
                    if slider.dragged() {
                        interacted = true;
                    }
                    if slider.drag_stopped() {
                        self.send_cmd(SessionCommand::SetBrightness {
                            value: self.brightness,
                            commit: true,
                        });
                        interacted = true;
                    }

                    ui.separator();
                    ui.label("Zoom");
                    let z_resp = ui.add(egui::Slider::new(&mut self.zoom, 1.0..=4.0).suffix("x"));
                    if z_resp.changed() || z_resp.dragged() {
                        interacted = true;
                    }
                });

                ui.add_space(4.0);

                // Row 3: Viewport toggles
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .toggle_value(&mut self.gyro_stabilize, "Gyro Lock")
                        .clicked()
                    {
                        interacted = true;
                    }
                    if ui
                        .toggle_value(&mut self.circular_mask, "Circle Mask")
                        .clicked()
                    {
                        interacted = true;
                    }
                    if ui.button("Rotate +90°").clicked() {
                        self.manual_angle_offset = (self.manual_angle_offset + 90.0) % 360.0;
                        interacted = true;
                    }
                    if self.zoom > 1.01 && ui.button("1x").clicked() {
                        self.zoom = 1.0;
                        interacted = true;
                    }
                    if self.session.is_some()
                        && ui
                            .add(egui::Button::new(RichText::new("Disconnect").color(DANGER)))
                            .clicked()
                    {
                        self.disconnect();
                        interacted = true;
                    }
                });
            });
        if interacted {
            self.hud_last_activity = Instant::now();
        }
    }

    #[allow(clippy::too_many_lines)]
    fn draw_controls_tab(&mut self, ui: &mut egui::Ui) {
        egui::Frame::new()
            .fill(FLOAT_BG)
            .corner_radius(16.0)
            .stroke(Stroke::new(1.0, FLOAT_BORDER))
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Live Controls")
                            .strong()
                            .size(16.0)
                            .color(Color32::WHITE),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(RichText::new("Close ×").strong()).clicked() {
                            self.tab = Tab::Live;
                            self.touch_hud();
                        }
                    });
                });
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // 1. Optics, Lighting & Real-Time View (always at top for immediate feedback)
                        egui::CollapsingHeader::new("Optics, Lighting & View")
                            .default_open(true)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label("LED:");
                                    let mut b = self.brightness;
                                    let r = ui.add(
                                        egui::Slider::new(&mut b, 0..=100)
                                            .suffix("%")
                                            .clamping(egui::SliderClamping::Always),
                                    );
                                    if r.changed() {
                                        self.brightness = b;
                                        self.send_cmd(SessionCommand::SetBrightness {
                                            value: b,
                                            commit: false,
                                        });
                                    }
                                    if r.drag_stopped() {
                                        self.send_cmd(SessionCommand::SetBrightness {
                                            value: self.brightness,
                                            commit: true,
                                        });
                                    }
                                    if ui.button("Read").clicked() {
                                        self.send_cmd(SessionCommand::QueryBrightness);
                                    }
                                });

                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .add(
                                            egui::Button::new("LED ON").fill(if self.led_on {
                                                SUCCESS
                                            } else {
                                                Color32::from_rgb(38, 44, 58)
                                            }),
                                        )
                                        .clicked()
                                    {
                                        self.led_on = true;
                                        self.send_cmd(SessionCommand::TriggerLed(0, 1));
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new("LED OFF").fill(if self.led_on {
                                                Color32::from_rgb(38, 44, 58)
                                            } else {
                                                DANGER
                                            }),
                                        )
                                        .clicked()
                                    {
                                        self.led_on = false;
                                        self.send_cmd(SessionCommand::TriggerLed(0, 0));
                                    }
                                    ui.separator();
                                    ui.label("Effect:");
                                    let mut eff = self.camera_effect;
                                    if ui.add(egui::Slider::new(&mut eff, 0..=5)).changed() {
                                        self.camera_effect = eff;
                                        self.send_cmd(SessionCommand::SetCameraEffect(eff));
                                    }
                                });

                                ui.horizontal(|ui| {
                                    ui.label("Zoom:");
                                    ui.add(
                                        egui::Slider::new(&mut self.zoom, 1.0..=4.0).suffix("x"),
                                    );
                                    if self.zoom > 1.01 && ui.button("1x").clicked() {
                                        self.zoom = 1.0;
                                    }
                                });

                                ui.horizontal(|ui| {
                                    ui.label("Rotate:");
                                    ui.add(
                                        egui::Slider::new(
                                            &mut self.manual_angle_offset,
                                            -180.0..=180.0,
                                        )
                                        .suffix("°"),
                                    );
                                    if ui.button("+90°").clicked() {
                                        self.manual_angle_offset =
                                            ((self.manual_angle_offset + 90.0 + 180.0)
                                                .rem_euclid(360.0))
                                                - 180.0;
                                    }
                                    if self.manual_angle_offset.abs() > 0.1
                                        && ui.button("0°").clicked()
                                    {
                                        self.manual_angle_offset = 0.0;
                                    }
                                });

                                ui.horizontal_wrapped(|ui| {
                                    ui.toggle_value(&mut self.gyro_stabilize, "Gyro Lock");
                                    ui.toggle_value(&mut self.mirror_ear, "Left Ear Mirror");
                                    ui.toggle_value(&mut self.circular_mask, "Circle Mask");
                                });
                            });

                        // 2. Tweezers
                        egui::CollapsingHeader::new("Tweezers Actuator (HF 66 40 / ML 0x1054)")
                            .default_open(true)
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(format!("State: {:?}", self.tweezers));
                                    if ui.button("Open").clicked() {
                                        self.tweezers = TweezerState::Open;
                                        self.send_cmd(SessionCommand::SetTweezers(
                                            TweezerState::Open,
                                        ));
                                    }
                                    if ui.button("Close").clicked() {
                                        self.tweezers = TweezerState::Closed;
                                        self.send_cmd(SessionCommand::SetTweezers(
                                            TweezerState::Closed,
                                        ));
                                    }
                                    if ui.button("Query").clicked() {
                                        self.send_cmd(SessionCommand::QueryTweezers);
                                    }
                                });
                            });

                        // 3. Tooth Cleaner & Oral Care
                        egui::CollapsingHeader::new("Oral Care, Motor & Disinfection")
                            .default_open(false)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("ML 4-Channel Tooth-Clean LEDs (0x101C/0x101D)")
                                        .strong(),
                                );
                                let mut leds = self.tooth_leds;
                                let mut changed = false;
                                changed |= ui
                                    .add(
                                        egui::Slider::new(&mut leds.camera, 0..=255).text("Camera"),
                                    )
                                    .changed();
                                changed |= ui
                                    .add(egui::Slider::new(&mut leds.blue, 0..=255).text("Blue"))
                                    .changed();
                                changed |= ui
                                    .add(egui::Slider::new(&mut leds.white, 0..=255).text("White"))
                                    .changed();
                                changed |= ui
                                    .add(
                                        egui::Slider::new(&mut leds.warm_blue, 0..=255)
                                            .text("Warm/WB"),
                                    )
                                    .changed();
                                ui.horizontal(|ui| {
                                    if changed || ui.button("Apply LEDs").clicked() {
                                        self.tooth_leds = leds;
                                        self.send_cmd(SessionCommand::SetToothCleanLed(leds));
                                    }
                                    if ui.button("Read LEDs").clicked() {
                                        self.send_cmd(SessionCommand::QueryToothCleanLed);
                                    }
                                });

                                ui.separator();
                                ui.horizontal(|ui| {
                                    ui.label("Ultrasonic:");
                                    let mut ut = self.ut_level;
                                    if ui.add(egui::Slider::new(&mut ut, 0..=5)).changed() {
                                        self.ut_level = ut;
                                        self.send_cmd(SessionCommand::SetUtLevel(ut));
                                    }
                                    if ui.button("Query").clicked() {
                                        self.send_cmd(SessionCommand::QueryUtLevel);
                                    }
                                });

                                ui.horizontal(|ui| {
                                    ui.label("Motor Speed:");
                                    let mut spd = self.motor_speed;
                                    if ui.add(egui::Slider::new(&mut spd, 0..=100)).changed() {
                                        self.motor_speed = spd;
                                        self.send_cmd(SessionCommand::SetMotorSpeed(spd));
                                    }
                                });

                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .checkbox(&mut self.disinf_on, "UV Disinfection (66 55)")
                                        .changed()
                                    {
                                        self.send_cmd(SessionCommand::SetDisinfection(
                                            self.disinf_on,
                                        ));
                                    }
                                    if ui
                                        .checkbox(
                                            &mut self.magneto_on,
                                            "Magnetometer Check (66 56)",
                                        )
                                        .changed()
                                    {
                                        self.send_cmd(SessionCommand::SetMagnetoCheck(
                                            self.magneto_on,
                                        ));
                                    }
                                });

                                ui.horizontal(|ui| {
                                    ui.label("E-Brush:");
                                    ui.text_edit_singleline(&mut self.ebrush_input);
                                    if ui.button("Send").clicked() {
                                        let data = self.ebrush_input.clone();
                                        self.send_cmd(SessionCommand::TriggerEBrush(data));
                                    }
                                });
                            });

                        // 4. W30 Controls
                        egui::CollapsingHeader::new("W30 Device Controls (66 72 / 66 73)")
                            .default_open(false)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label("Mode (66 72 AA):");
                                    let mut m = self.w30_mode;
                                    if ui.add(egui::Slider::new(&mut m, 0..=5)).changed() {
                                        self.w30_mode = m;
                                        self.send_cmd(SessionCommand::W30ChangeMode(m));
                                    }
                                });
                                ui.horizontal(|ui| {
                                    ui.label("Power (66 72 A3):");
                                    let mut p = self.w30_power;
                                    if ui.add(egui::Slider::new(&mut p, 0..=5)).changed() {
                                        self.w30_power = p;
                                        self.send_cmd(SessionCommand::W30ChangePower(p));
                                    }
                                });
                                ui.horizontal_wrapped(|ui| {
                                    if ui.button("Mach Stop/Alt").clicked() {
                                        self.send_cmd(SessionCommand::W30ChangeMach(0xAB, 0));
                                    }
                                    if ui.button("Query 16B Status").clicked() {
                                        self.send_cmd(SessionCommand::W30QueryInfo);
                                    }
                                });
                                if let Some(st) = &self.w30_status {
                                    ui.monospace(format!("W30 Status: {:02X?}", st.bytes));
                                }
                            });

                        // 5. Identified Hardware & Capabilities
                        if self.board_info.is_some() || self.remote_version.is_some() {
                            let spec =
                                identify_model(self.board_info.as_ref(), self.remote_version);
                            let name = spec.map_or_else(
                                || {
                                    self.board_info
                                        .as_ref()
                                        .map_or("Unknown Model", BoardInfo::display_model)
                                },
                                |m| m.canonical_name,
                            );
                            let mut header = format!("Hardware Info ({name})");
                            if let Some(m) = spec {
                                let _ = write!(header, " — {}", m.sensor_tier_label());
                            }
                            egui::CollapsingHeader::new(header)
                                .default_open(false)
                                .show(ui, |ui| {
                                    if let Some(m) = spec {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} (ID {}, {}, {})",
                                                m.canonical_name,
                                                m.product_id,
                                                m.sensor_tier_label(),
                                                m.category.label()
                                            ))
                                            .strong()
                                            .color(ACCENT),
                                        );
                                    }
                                    if let Some(b) = &self.board_info {
                                        let soc = b.soc.as_deref().unwrap_or("?");
                                        let fw = b.firmware.as_deref().unwrap_or("?");
                                        let hw = b.hardware.as_deref().unwrap_or("?");
                                        ui.label(
                                            RichText::new(format!(
                                                "SoC: {soc} | FW: {fw} | HW: {hw} | FloatAngle: {} | 5G: {}",
                                                b.float_angle.unwrap_or(false),
                                                b.supports_wifi_5g()
                                            ))
                                            .small()
                                            .color(Color32::LIGHT_GRAY),
                                        );
                                    }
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
                                        if !caps.is_empty() {
                                            ui.label(
                                                RichText::new(format!(
                                                    "Capabilities: {}",
                                                    caps.join(" • ")
                                                ))
                                                .small()
                                                .color(SUCCESS),
                                            );
                                        }
                                    }
                                });
                        }

                        // 6. Telemetry & System
                        egui::CollapsingHeader::new("Sensors, Factory Modes & Power")
                            .default_open(false)
                            .show(ui, |ui| {
                                if let Some(s) = &self.sensor_telemetry {
                                    ui.monospace(format!(
                                        "UDP 58098 Sensor: angle={} deg, aux={:?}, extra={}",
                                        s.angle_deg, s.aux, s.extra
                                    ));
                                } else {
                                    ui.label("No UDP 58098 sensor packets received yet.");
                                }
                                if let Some(k) = &self.last_remote_key {
                                    ui.monospace(format!(
                                        "ML Remote Key (SETCMD 0x0090): key={}, count={}",
                                        k.key_val, k.press_count
                                    ));
                                }
                                if let Some(v) = self.remote_version {
                                    ui.monospace(format!("ML Firmware Version (0x1002): {v}"));
                                }

                                ui.horizontal_wrapped(|ui| {
                                    if ui.button("HF Reliability ON").clicked() {
                                        self.send_cmd(SessionCommand::TriggerReliability(1));
                                    }
                                    if ui.button("HF Reliability OFF").clicked() {
                                        self.send_cmd(SessionCommand::TriggerReliability(0));
                                    }
                                    if ui
                                        .checkbox(&mut self.aging_on, "ML Aging (0x1058)")
                                        .changed()
                                    {
                                        self.send_cmd(SessionCommand::SetAging(self.aging_on));
                                    }
                                });

                                ui.separator();
                                ui.horizontal_wrapped(|ui| {
                                    if ui.button("HF Reboot (66 3E)").clicked() {
                                        self.send_cmd(SessionCommand::Reboot);
                                    }
                                    if ui.button("ML Power Off (0x1019)").clicked() {
                                        self.send_cmd(SessionCommand::PowerOff);
                                    }
                                    if ui
                                        .add(egui::Button::new(
                                            RichText::new("HF Factory Reset (66 42)").color(DANGER),
                                        ))
                                        .clicked()
                                    {
                                        self.send_cmd(SessionCommand::ResetDefault);
                                    }
                                });
                            });
                    });
            });
    }

    #[allow(clippy::too_many_lines)]
    fn draw_connect_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(8.0);
            ui.heading("Connection, Discovery & Provisioning");

            // Android App-Only Camera Wi-Fi (WifiNetworkSpecifier) + manual bind helpers
            #[cfg(target_os = "android")]
            if self.android.is_some() {
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(Color32::from_rgb(24, 30, 42))
                    .corner_radius(10.0)
                    .stroke(Stroke::new(1.0, Color32::from_rgb(51, 65, 85)))
                    .inner_margin(10.0)
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("App-Only Camera Wi-Fi (keeps main Wi-Fi / internet)")
                                .strong()
                                .color(SUCCESS),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("SSID prefix:");
                            for preset in ["bebird", "Bebird", "BEBIRD", "xlife"] {
                                if ui
                                    .selectable_label(self.p2p_ssid_prefix == preset, preset)
                                    .clicked()
                                {
                                    self.p2p_ssid_prefix = preset.into();
                                    self.p2p_exact_ssid = false;
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.text_edit_singleline(&mut self.p2p_ssid_prefix);
                            ui.checkbox(&mut self.p2p_exact_ssid, "Exact");
                        });
                        ui.horizontal(|ui| {
                            ui.label("Password (optional):");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.p2p_passphrase).password(true),
                            );
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Connect Camera Wi-Fi (App-Only)")
                                            .strong()
                                            .color(BG_DARK),
                                    )
                                    .fill(SUCCESS),
                                )
                                .clicked()
                            {
                                self.request_app_only_camera_wifi();
                            }
                            if ui.button("Release Camera Wi-Fi").clicked() {
                                self.release_app_only_camera_wifi();
                            }
                            if ui.button("Bind Existing Wi-Fi").clicked() {
                                self.refresh_wifi_binding();
                                self.show_toast(self.wifi_status_line.clone());
                            }
                            if ui.button("Permissions").clicked()
                                && let Some(a) = &self.android
                            {
                                let _ = a.request_discovery_permissions();
                            }
                        });
                    });
            }

            // Active scan
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let scan_lbl = if self.scan_in_progress {
                    "Scanning..."
                } else {
                    "Active Scan (HF + ML)"
                };
                if ui
                    .add_enabled(!self.scan_in_progress, egui::Button::new(scan_lbl).fill(ACCENT))
                    .clicked()
                {
                    self.start_active_scan(ctx, false);
                }
                if self.session.is_some() && ui.button("Disconnect").clicked() {
                    self.disconnect();
                }
            });

            // Discovered devices list
            ui.add_space(8.0);
            egui::CollapsingHeader::new(format!("Discovered Devices ({})", self.discovered.len()))
                .default_open(true)
                .show(ui, |ui| {
                    if self.discovered.is_empty() {
                        ui.label(
                            RichText::new(
                                "No cameras found yet. Join camera Wi-Fi (192.168.5.x or 192.168.10.x) and tap Active Scan.",
                            )
                            .color(Color32::GRAY),
                        );
                    } else {
                        let devs = self.discovered.clone();
                        for dev in devs {
                            egui::Frame::new()
                                .fill(Color32::from_rgb(28, 33, 44))
                                .corner_radius(8.0)
                                .inner_margin(8.0)
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            let spec = dev.board_info.as_ref().and_then(BoardInfo::model_spec);
                                            let model = spec.map_or_else(
                                                || {
                                                    dev.board_info.as_ref().map_or(
                                                        "Unknown Model",
                                                        BoardInfo::display_model,
                                                    )
                                                },
                                                |m| m.canonical_name,
                                            );
                                            let fw = dev
                                                .board_info
                                                .as_ref()
                                                .and_then(|b| b.firmware.as_deref())
                                                .unwrap_or("?");
                                            let soc = dev
                                                .board_info
                                                .as_ref()
                                                .and_then(|b| b.soc.as_deref())
                                                .unwrap_or("?");
                                            let tier = spec.map_or_default(|m| {
                                                format!(
                                                    " ({}, ID {})",
                                                    m.sensor_tier_label(),
                                                    m.product_id
                                                )
                                            });
                                            ui.label(
                                                RichText::new(format!(
                                                    "[{}] {model}{tier} — {}",
                                                    dev.family.short_label(),
                                                    dev.ip
                                                ))
                                                .strong(),
                                            );
                                            ui.label(
                                                RichText::new(format!(
                                                    "SoC: {soc} | FW: {fw} | via {}",
                                                    dev.source
                                                ))
                                                .small()
                                                .color(Color32::GRAY),
                                            );
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.button("Connect").clicked() {
                                                    let target = match dev.family {
                                                        ProtocolFamily::Hf => ConnectionTarget::Hf {
                                                            ip: dev.ip,
                                                            stream_url: None,
                                                        },
                                                        ProtocolFamily::Ml => {
                                                            ConnectionTarget::Ml { ip: dev.ip }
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
                            ui.add_space(4.0);
                        }
                    }
                });

            // Manual connection
            egui::CollapsingHeader::new("Manual Connect")
                .default_open(true)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .selectable_label(self.manual_mode == ManualMode::Hf, "HF (192.168.5.1)")
                            .clicked()
                        {
                            self.manual_mode = ManualMode::Hf;
                            self.manual_ip_or_url = HF_DEFAULT_IP.to_string();
                        }
                        if ui
                            .selectable_label(
                                self.manual_mode == ManualMode::Ml,
                                "ML (192.168.10.123)",
                            )
                            .clicked()
                        {
                            self.manual_mode = ManualMode::Ml;
                            self.manual_ip_or_url = ML_DEFAULT_IP.to_string();
                        }
                        if ui
                            .selectable_label(
                                self.manual_mode == ManualMode::RawUrl,
                                "TCP/HTTP MJPEG",
                            )
                            .clicked()
                        {
                            self.manual_mode = ManualMode::RawUrl;
                            self.manual_ip_or_url = "http://192.168.5.1:8080/stream".into();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.text_edit_singleline(&mut self.manual_ip_or_url);
                        if ui.button("Connect").clicked() {
                            match self.manual_mode {
                                ManualMode::Hf => {
                                    if let Ok(ip) = self.manual_ip_or_url.trim().parse::<Ipv4Addr>()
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
                                    if let Ok(ip) = self.manual_ip_or_url.trim().parse::<Ipv4Addr>()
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
                });

            // Wi-Fi AP / STA Provisioning
            egui::CollapsingHeader::new("Wi-Fi Provisioning (HF 66 39 / ML 0x1010)")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Scan AP List").clicked() {
                            self.send_cmd(SessionCommand::ScanWifiAps);
                        }
                        if ui.button("Query Wi-Fi Info").clicked() {
                            self.send_cmd(SessionCommand::QueryWifiInfo);
                        }
                        if ui.button("Start SoftAP (66 3D)").clicked() {
                            self.send_cmd(SessionCommand::StartSoftAp);
                        }
                    });
                    if !self.wifi_connected_ap.is_empty() || !self.wifi_self_ap.is_empty() {
                        ui.monospace(format!(
                            "Connected/State: {} | Self AP: {}",
                            self.wifi_connected_ap, self.wifi_self_ap
                        ));
                    }
                    if !self.wifi_ap_list.is_empty() {
                        ui.monospace(&self.wifi_ap_list);
                    }
                    ui.horizontal(|ui| {
                        ui.label("SSID:");
                        ui.text_edit_singleline(&mut self.wifi_ssid);
                    });
                    ui.horizontal(|ui| {
                        ui.label("Password:");
                        ui.add(egui::TextEdit::singleline(&mut self.wifi_password).password(true));
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.wifi_save, "Save");
                        ui.label("ML Mode:");
                        ui.add(egui::DragValue::new(&mut self.wifi_mode).range(0..=3));
                        if ui.button("Connect AP").clicked() {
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
                        if ui.button("Forget/Clear AP").clicked() {
                            let ssid = self.wifi_ssid.clone();
                            self.send_cmd(SessionCommand::ForgetWifiAp(ssid));
                        }
                    });
                });

            // BLE GATT Provisioning Reference & Payload Builder
            egui::CollapsingHeader::new("BLE GATT Provisioning (Service 0xFE01)")
                .default_open(false)
                .show(ui, |ui| {
                    ui.monospace(format!("Service: {BLE_SERVICE_UUID}"));
                    ui.monospace(format!("Write:   {BLE_WRITE_CHAR_UUID}"));
                    ui.monospace(format!("Notify:  {BLE_NOTIFY_CHAR_UUID}"));
                    ui.horizontal(|ui| {
                        ui.label("Config JSON:");
                        ui.text_edit_singleline(&mut self.ble_json_input);
                    });
                    let wire = encode_ble_config_write(&self.ble_json_input);
                    let mut hex = String::with_capacity(wire.len() * 3);
                    for b in &wire {
                        let _ = write!(hex, "{b:02X} ");
                    }
                    ui.monospace(format!("0xFE02 payload ({} B): {hex}", wire.len()));
                });

            // Board Info JSON Editor
            egui::CollapsingHeader::new("Board Info JSON (HF 66 39 / ML 0x1060)")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Refresh").clicked() {
                            self.send_cmd(SessionCommand::RefreshBoardInfo);
                        }
                        if ui.button("Write JSON to Device").clicked() {
                            let json = self.board_info_editor.clone();
                            self.send_cmd(SessionCommand::UpdateBoardInfoJson(json));
                        }
                    });
                    ui.add(
                        egui::TextEdit::multiline(&mut self.board_info_editor)
                            .code_editor()
                            .desired_rows(6)
                            .desired_width(f32::INFINITY),
                    );
                });

            // OTA Firmware Update
            egui::CollapsingHeader::new("Firmware OTA (HF 66 38 / ML 0x1051)")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("URL / Path:");
                        ui.text_edit_singleline(&mut self.ota_url);
                    });
                    ui.horizontal(|ui| {
                        ui.label("ML Server IP:");
                        ui.text_edit_singleline(&mut self.ota_ml_ip);
                        ui.label("Port:");
                        ui.text_edit_singleline(&mut self.ota_ml_port);
                    });
                    if ui.button("Start OTA Update").clicked() {
                        let ml_ip = self.ota_ml_ip.trim().parse::<Ipv4Addr>().ok();
                        let ml_port = self.ota_ml_port.trim().parse::<u16>().unwrap_or(8080);
                        let url = self.ota_url.clone();
                        self.send_cmd(SessionCommand::StartOta {
                            url,
                            ml_ip,
                            ml_port,
                        });
                    }
                });

            // Protocol Log (open by default for easy on-device troubleshooting)
            if !self.wifi_status_line.is_empty() {
                ui.add_space(4.0);
                ui.monospace(&self.wifi_status_line);
            }
            egui::CollapsingHeader::new("Protocol Log")
                .default_open(true)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Copy Logs").clicked() {
                            let all = self.logs.iter().cloned().collect::<Vec<_>>().join("\n");
                            ctx.copy_text(all);
                            self.show_toast("Copied protocol logs to clipboard");
                        }
                        if ui.button("Clear").clicked() {
                            self.logs.clear();
                        }
                    });
                    for line in self.logs.iter().rev().take(40) {
                        ui.monospace(line);
                    }
                });
        });
    }

    fn draw_gallery_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.heading(format!("Gallery ({})", self.gallery_items.len()));
            if ui.button("Refresh").clicked() {
                self.gallery_items = list_gallery(&self.gallery_dir);
            }
        });
        ui.label(
            RichText::new(self.gallery_dir.display().to_string())
                .small()
                .color(Color32::GRAY),
        );
        ui.separator();

        // Photo preview if selected
        if let Some(tex) = &self.selected_photo_tex {
            let max_h = 220.0;
            let size = tex.resolution_vec2();
            let scale = (max_h / size.y.max(1.0)).min(ui.available_width() / size.x.max(1.0));
            ui.vertical_centered(|ui| {
                ui.image((tex.id(), size * scale));
            });
            ui.separator();
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            let items = self.gallery_items.clone();
            if items.is_empty() {
                ui.label(
                    RichText::new("No captured photos or AVI recordings yet.").color(Color32::GRAY),
                );
                return;
            }
            for item in items {
                egui::Frame::new()
                    .fill(Color32::from_rgb(26, 30, 40))
                    .corner_radius(8.0)
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let badge = match item.kind {
                                GalleryKind::Photo => "[JPG]",
                                GalleryKind::Video => "[AVI]",
                            };
                            ui.label(RichText::new(badge).strong().color(ACCENT));
                            ui.label(&item.filename);
                            #[allow(clippy::cast_precision_loss)]
                            let kib = item.size_bytes as f64 / 1024.0;
                            ui.label(
                                RichText::new(format!("{kib:.1} KiB"))
                                    .small()
                                    .color(Color32::GRAY),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(egui::Button::new(
                                            RichText::new("Delete").color(DANGER),
                                        ))
                                        .clicked()
                                    {
                                        let _ = std::fs::remove_file(&item.path);
                                        if self.selected_photo_path.as_ref() == Some(&item.path) {
                                            self.selected_photo_path = None;
                                            self.selected_photo_tex = None;
                                        }
                                        self.gallery_items = list_gallery(&self.gallery_dir);
                                    }
                                    if item.kind == GalleryKind::Photo
                                        && ui.button("Preview").clicked()
                                        && let Ok(bytes) = std::fs::read(&item.path)
                                        && let Ok(img) = image::load_from_memory(&bytes)
                                    {
                                        let rgba = img.to_rgba8();
                                        let ci = ColorImage::from_rgba_unmultiplied(
                                            [rgba.width() as usize, rgba.height() as usize],
                                            rgba.as_raw(),
                                        );
                                        self.selected_photo_tex = Some(ctx.load_texture(
                                            "gallery_preview",
                                            ci,
                                            TextureOptions::LINEAR,
                                        ));
                                        self.selected_photo_path = Some(item.path.clone());
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(4.0);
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
        if let Some(android) = &self.android
            && let Ok(kept) = android.safe_area_pixels()
        {
            raw_input.safe_area_insets = Some(egui::SafeAreaInsets(kept / ctx.pixels_per_point()));
        }
        #[cfg(not(target_os = "android"))]
        let _ = (ctx, raw_input);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG_DARK.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_background(&ctx);

        let now = Instant::now();
        let angle_animating = self.gyro_stabilize && self.gyro_smoother.tick(now);

        // Auto-hide floating HUD on the live video screen after inactivity
        let live_streaming = self.is_live_streaming();
        if live_streaming
            && self.hud_visible
            && now.saturating_duration_since(self.hud_last_activity) >= HUD_AUTO_HIDE_DELAY
        {
            self.hud_visible = false;
        }

        // Keep periodic UI repaint active while animating, connected, scanning, or waiting for Wi-Fi
        #[cfg(target_os = "android")]
        let wifi_pending = self.last_wifi_req_state == WifiRequestState::Requesting
            || self.pending_wifi_scan_at.is_some();
        #[cfg(not(target_os = "android"))]
        let wifi_pending = false;
        if angle_animating {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.session.is_some() || self.scan_in_progress || wifi_pending {
            ctx.request_repaint_after(Duration::from_millis(50));
        }

        let full_rect = ui.max_rect();
        ui.painter().rect_filled(full_rect, 0.0, BG_DARK);

        let safe = ctx.content_rect();
        let top_h = 42.0;
        let bottom_h = 54.0;

        if matches!(self.tab, Tab::Live | Tab::Controls) {
            let controls_open = self.tab == Tab::Controls;
            let show_hud = controls_open || !live_streaming || self.hud_visible;
            let hud_margin = 10.0;
            let hud_w = (safe.width() - hud_margin * 2.0).min(640.0);
            let hud_x0 = safe.center().x - hud_w * 0.5;

            let top_bar_rect = Rect::from_min_size(
                Pos2::new(hud_x0, safe.min.y + 8.0),
                Vec2::new(hud_w, top_h + 6.0),
            );
            let nav_y0 = safe.max.y - 8.0 - bottom_h;
            let nav_rect =
                Rect::from_min_size(Pos2::new(hud_x0, nav_y0), Vec2::new(hud_w, bottom_h + 4.0));

            // Compute floating Controls sheet rect (side drawer on wide/unfolded screens,
            // bottom half-sheet on narrow/folded phone screens) so live video stays visible.
            let controls_sheet_rect = if controls_open {
                let avail_top = top_bar_rect.max.y + 8.0;
                let avail_bot = (nav_y0 - 8.0).max(avail_top + 120.0);
                if safe.width() >= 620.0 {
                    let sheet_w = (safe.width() * 0.42).clamp(300.0, 380.0);
                    Rect::from_min_max(
                        Pos2::new(safe.max.x - hud_margin - sheet_w, avail_top),
                        Pos2::new(safe.max.x - hud_margin, avail_bot),
                    )
                } else {
                    let sheet_h = ((avail_bot - avail_top) * 0.48)
                        .clamp(220.0, (avail_bot - avail_top).max(220.0));
                    Rect::from_min_max(
                        Pos2::new(hud_x0, (avail_bot - sheet_h).max(avail_top)),
                        Pos2::new(hud_x0 + hud_w, avail_bot),
                    )
                }
            } else {
                Rect::NOTHING
            };

            let live_bottom_rect = Rect::from_min_max(
                Pos2::new(
                    hud_x0,
                    (safe.max.y - 8.0 - bottom_h - 8.0 - 150.0).max(safe.min.y + top_h + 16.0),
                ),
                Pos2::new(hud_x0 + hud_w, safe.max.y),
            );

            let mut excluded = Vec::new();
            if show_hud {
                excluded.push(top_bar_rect);
                if controls_open {
                    excluded.push(controls_sheet_rect);
                    excluded.push(nav_rect);
                } else {
                    excluded.push(live_bottom_rect);
                }
            }

            // Live video ALWAYS fills the entire window edge-to-edge behind floating controls!
            ui.scope_builder(egui::UiBuilder::new().max_rect(full_rect), |ui| {
                self.draw_live_tab(ui, &ctx, safe, &excluded);
            });

            // Floating HUD overlays on Foreground layer so buttons/sliders never click through
            // to the full-window video tap-to-toggle handler.
            if show_hud {
                // Floating top status bar
                egui::Area::new(egui::Id::unique("floating_top_bar"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(top_bar_rect.min)
                    .show(&ctx, |ui| {
                        ui.set_min_width(hud_w);
                        ui.set_max_width(hud_w);
                        self.draw_top_bar(ui, true);
                    });

                if controls_open {
                    // Floating translucent Controls drawer/sheet over live video
                    egui::Area::new(egui::Id::unique("floating_controls_sheet"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(controls_sheet_rect.min)
                        .show(&ctx, |ui| {
                            ui.set_min_size(controls_sheet_rect.size());
                            ui.set_max_size(controls_sheet_rect.size());
                            self.draw_controls_tab(ui);
                        });

                    // Floating bottom nav bar
                    egui::Area::new(egui::Id::unique("floating_controls_nav"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(nav_rect.min)
                        .show(&ctx, |ui| {
                            ui.set_min_width(hud_w);
                            ui.set_max_width(hud_w);
                            self.draw_bottom_nav(ui, true);
                        });
                } else {
                    // Floating bottom quick controls + nav stacked cleanly from bottom safe edge
                    egui::Area::new(egui::Id::unique("floating_bottom_hud"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(live_bottom_rect.min)
                        .show(&ctx, |ui| {
                            ui.set_min_width(hud_w);
                            ui.set_max_width(hud_w);
                            ui.vertical(|ui| {
                                self.draw_floating_live_controls(ui);
                                ui.add_space(6.0);
                                self.draw_bottom_nav(ui, true);
                            });
                        });
                }
            }
        } else {
            let top_rect = Rect::from_min_max(safe.min, Pos2::new(safe.max.x, safe.min.y + top_h));
            let bottom_rect =
                Rect::from_min_max(Pos2::new(safe.min.x, safe.max.y - bottom_h), safe.max);
            let body_rect = Rect::from_min_max(
                Pos2::new(safe.min.x, top_rect.max.y),
                Pos2::new(safe.max.x, bottom_rect.min.y),
            );

            ui.scope_builder(egui::UiBuilder::new().max_rect(top_rect), |ui| {
                self.draw_top_bar(ui, false);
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
                self.draw_bottom_nav(ui, false);
            });
        }
    }
}

/// Renders the live camera texture using a GPU-accelerated `egui::Mesh` with rotation,
/// left/right ear horizontal mirroring, digital zoom, and optional circular lens mask.
///
/// - Full-frame mode (default, and ALWAYS active when zoomed in > 1.0x) shows 100% of the
///   camera's native sensor pixels with true aspect ratio and expands cleanly across the
///   entire window without circular cropping.
/// - Optional circular mask only applies when explicitly enabled at 1.0x zoom.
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

    // Never restrict zoomed video to a circle; only apply optional circle mask at 1x zoom.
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
            Pos2::new(
                (0.5 + rx * 0.5 * uv_scale_x).clamp(0.0, 1.0),
                (0.5 + ry * 0.5 * uv_scale_y).clamp(0.0, 1.0),
            )
        };

        let radius = (rect.width().min(rect.height()) * 0.48).max(20.0);
        let segments: u32 = 64;
        mesh.vertices.push(egui::epaint::Vertex {
            pos: center,
            uv: map_uv(0.0, 0.0),
            color: Color32::WHITE,
        });

        for i in 0..=segments {
            let theta = (i as f32 / segments as f32) * TAU;
            let (s, c) = theta.sin_cos();
            let pos = Pos2::new(center.x + c * radius, center.y + s * radius);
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
        clipped.circle_stroke(
            center,
            radius,
            Stroke::new(2.0, Color32::from_rgb(56, 189, 248)),
        );
    } else {
        // Rotate the true-aspect-ratio camera frame quad in screen space so 100% of the
        // camera sensor is visible at 1x and zooming expands edge-to-edge across the entire window.
        let base_scale = (rect.width() / tex_w).min(rect.height() / tex_h);
        let half_w = tex_w * base_scale * zoom * 0.5;
        let half_h = tex_h * base_scale * zoom * 0.5;

        // Rotating screen points by `-angle_rad` matches rotating sampled UVs by `+angle_rad`.
        // Apply horizontal ear mirror AFTER upright rotation so Left Ear always mirrors screen X.
        let (sin_r, cos_r) = (-angle_rad).sin_cos();
        let corners = [
            (-half_w, -half_h, Pos2::new(0.0, 0.0)),
            (half_w, -half_h, Pos2::new(1.0, 0.0)),
            (half_w, half_h, Pos2::new(1.0, 1.0)),
            (-half_w, half_h, Pos2::new(0.0, 1.0)),
        ];
        for (lx, ly, uv) in corners {
            let mut rx = lx * cos_r - ly * sin_r;
            let ry = lx * sin_r + ly * cos_r;
            if mirror_x {
                rx = -rx;
            }
            mesh.vertices.push(egui::epaint::Vertex {
                pos: Pos2::new(center.x + rx, center.y + ry),
                uv,
                color: Color32::WHITE,
            });
        }
        mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        clipped.add(egui::Shape::mesh(mesh));
    }
}

fn configure_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_DARK;
    visuals.window_fill = PANEL_BG;
    visuals.selection.bg_fill = ACCENT;
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(36, 42, 56);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(48, 56, 74);
    ctx.set_visuals(visuals);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gyro_smoother_takes_shortest_arc_across_zero_wrap() {
        let mut s = GyroSmoother::default();
        s.push_sample(359.0);
        assert!((s.display_deg() - 359.0).abs() < 0.01);

        // Jumping from 359° to 3° should move +4° across 0°, not -356° backwards
        s.push_sample(3.0);
        let t0 = s.last_tick;
        for step in 1..=30 {
            s.tick(t0 + Duration::from_millis(step * 16));
        }
        let d = shortest_angle_delta_deg(359.0, s.display_deg());
        assert!(d > 0.0 && d <= 4.1, "expected small positive arc, got {d}");
    }
}
