//! Background camera session actor managing concurrent video streaming, sensor telemetry,
//! serialized control commands, periodic battery polling, and clean shutdown.

use crate::media::{DecodedFrame, decode_jpeg_frame};
use crate::protocol::hf::{
    self, HF_CTRL_PORT, HF_SENSOR_PORT, HF_VIDEO_UDP_PORT, HfBatterySmoother, HfControlClient,
};
use crate::protocol::ml::{
    self, ML_CTRL_PORT, ML_VIDEO_TCP_PORT, ML_VIDEO_UDP_PORT, MlControlClient,
};
use crate::protocol::{
    BatteryStatus, BoardInfo, ConnectionTarget, ProtocolFamily, RemoteKeyEvent, SensorTelemetry,
    ToothCleanLeds, TweezerState, VideoCodec, VideoFrame, W30Status, identify_model,
};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Optional port overrides (used by the in-process loopback mock simulator).
#[derive(Debug, Clone, Copy, Default)]
pub struct PortOverrides {
    pub ctrl_port: Option<u16>,
    pub video_udp_port: Option<u16>,
    pub video_tcp_port: Option<u16>,
    pub sensor_port: Option<u16>,
}

/// Commands sent from the `egui` UI thread to the active camera session.
#[derive(Debug, Clone)]
pub enum SessionCommand {
    RefreshBoardInfo,
    UpdateBoardInfoJson(String),
    QueryBattery,
    /// Live brightness (`0..=100`). If `commit` is true on HF, also sends `-1` (`0xFF`).
    SetBrightness {
        value: u8,
        commit: bool,
    },
    QueryBrightness,
    SetTweezers(TweezerState),
    QueryTweezers,
    SetCameraEffect(u8),
    TriggerLed(u8, u8),
    SetMotorSpeed(u8),
    SetDisinfection(bool),
    SetMagnetoCheck(bool),
    TriggerReliability(u8),
    SetToothCleanLed(ToothCleanLeds),
    QueryToothCleanLed,
    SetUtLevel(u32),
    QueryUtLevel,
    SetAging(bool),
    QueryAging,
    W30ChangeMach(u8, u8),
    W30ChangeMode(u8),
    W30ChangePower(u8),
    W30QueryInfo,
    TriggerEBrush(String),
    ScanWifiAps,
    ConnectWifiAp {
        mode: u8,
        ssid: String,
        password: String,
        save: bool,
    },
    ForgetWifiAp(String),
    QueryWifiInfo,
    StartSoftAp,
    StartOta {
        url: String,
        ml_ip: Option<Ipv4Addr>,
        ml_port: u16,
    },
    Reboot,
    PowerOff,
    ResetDefault,
    Disconnect,
}

/// Events emitted by the camera session back to the `egui` UI thread.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    Connected {
        family: Option<ProtocolFamily>,
        address: String,
    },
    BoardInfo(Box<BoardInfo>),
    Battery(BatteryStatus),
    Brightness(u8),
    Tweezers(TweezerState),
    ToothCleanLeds(ToothCleanLeds),
    UtLevel(i32),
    Aging(bool),
    RemoteVersion(i32),
    Sensor(SensorTelemetry),
    W30Status(W30Status),
    RemoteKey(RemoteKeyEvent),
    WifiApList(String),
    WifiInfo {
        connected: String,
        self_ap: String,
    },
    Log(String),
    Error(String),
    Disconnected,
}

/// Live handle to an active camera session. Dropping it cleanly stops all background threads.
pub struct CameraSession {
    cmd_tx: Sender<SessionCommand>,
    event_rx: Receiver<SessionEvent>,
    frame_rx: Receiver<DecodedFrame>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl CameraSession {
    /// Connects to `target`, spawning serialized control, video receiver(s), and sensor threads.
    #[must_use]
    pub fn start(
        target: ConnectionTarget,
        local_ip: Option<Ipv4Addr>,
        ports: PortOverrides,
        initial_board_info: Option<BoardInfo>,
        repaint_ctx: Option<&egui::Context>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = unbounded::<SessionCommand>();
        let (event_tx, event_rx) = unbounded::<SessionEvent>();
        // Bounded to 2 latest frames so UI never builds latency backlog
        let (frame_tx, frame_rx) = bounded::<DecodedFrame>(2);
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();

        let _ = event_tx.send(SessionEvent::Connected {
            family: target.family(),
            address: target.display_address(),
        });

        match target {
            ConnectionTarget::Hf { ip, stream_url } => {
                let ctrl_port = ports.ctrl_port.unwrap_or(HF_CTRL_PORT);
                let video_port = ports.video_udp_port.unwrap_or(HF_VIDEO_UDP_PORT);
                let sensor_port = ports.sensor_port.unwrap_or(HF_SENSOR_PORT);

                // Match the official app's exact ordering (ConnectAndScanEntity -> WorkActivity40):
                // run initial control handshake (BoardInfo + Battery) FIRST before sending
                // 20 36 (StartVideo) and 86 06 01 (ToggleAngle) so video/sensor traffic never
                // races with or starves the control handshake, and hf-video gets the real
                // float_angle / BK7252N flags.
                let stop_ctrl = Arc::clone(&stop);
                let event_tx_ctrl = event_tx.clone();
                let ctx_ctrl = repaint_ctx.cloned();
                let handle = std::thread::Builder::new()
                    .name("hf-control".into())
                    .spawn(move || {
                        let ctrl = HfControlClient::with_port(ip, ctrl_port, local_ip);
                        run_hf_control_actor(
                            &ctrl,
                            ip,
                            video_port,
                            sensor_port,
                            local_ip,
                            stream_url,
                            initial_board_info,
                            &cmd_rx,
                            &event_tx_ctrl,
                            frame_tx,
                            &stop_ctrl,
                            ctx_ctrl.as_ref(),
                        );
                    })
                    .expect("spawn hf-control");
                threads.push(handle);
            }

            ConnectionTarget::Ml { ip } => {
                let ctrl_port = ports.ctrl_port.unwrap_or(ML_CTRL_PORT);
                let udp_port = ports.video_udp_port.unwrap_or(ML_VIDEO_UDP_PORT);

                // Concurrent ML TCP 7060 stream thread (skip in loopback UDP-only simulator mode)
                if !ip.is_loopback() || ports.video_tcp_port.is_some() {
                    let tcp_port = ports.video_tcp_port.unwrap_or(ML_VIDEO_TCP_PORT);
                    let stop = Arc::clone(&stop);
                    let frame_tx = frame_tx.clone();
                    let ctx = repaint_ctx.cloned();
                    let handle = std::thread::Builder::new()
                        .name("ml-tcp-video".into())
                        .spawn(move || {
                            ml::run_tcp_video_loop(ip, tcp_port, &stop, |vf| {
                                if vf.codec == VideoCodec::Mjpeg
                                    && let Ok(decoded) =
                                        decode_jpeg_frame(vf.data, vf.angle_deg, vf.seq)
                                {
                                    let _ = frame_tx.try_send(decoded);
                                    if let Some(c) = &ctx {
                                        c.request_repaint();
                                    }
                                }
                            });
                        })
                        .expect("spawn ml-tcp-video");
                    threads.push(handle);
                }

                // Concurrent ML UDP 8030 stream thread
                {
                    let stop = Arc::clone(&stop);
                    let frame_tx = frame_tx.clone();
                    let ctx = repaint_ctx.cloned();
                    let handle = std::thread::Builder::new()
                        .name("ml-udp-video".into())
                        .spawn(move || {
                            ml::run_udp_video_loop(ip, udp_port, local_ip, &stop, |vf| {
                                if vf.codec == VideoCodec::Mjpeg
                                    && let Ok(decoded) =
                                        decode_jpeg_frame(vf.data, vf.angle_deg, vf.seq)
                                {
                                    let _ = frame_tx.try_send(decoded);
                                    if let Some(c) = &ctx {
                                        c.request_repaint();
                                    }
                                }
                            });
                        })
                        .expect("spawn ml-udp-video");
                    threads.push(handle);
                }

                // ML control actor thread
                {
                    let stop = Arc::clone(&stop);
                    let event_tx = event_tx.clone();
                    let ctx = repaint_ctx.cloned();
                    let handle = std::thread::Builder::new()
                        .name("ml-control".into())
                        .spawn(move || {
                            let ctrl = MlControlClient::with_port(ip, ctrl_port, local_ip);
                            run_ml_control_actor(
                                ctrl,
                                initial_board_info,
                                &cmd_rx,
                                &event_tx,
                                &stop,
                                ctx.as_ref(),
                            );
                        })
                        .expect("spawn ml-control");
                    threads.push(handle);
                }
            }

            ConnectionTarget::RawStream { url } => {
                let stop = Arc::clone(&stop);
                let frame_tx = frame_tx.clone();
                let ctx = repaint_ctx.cloned();
                let handle = std::thread::Builder::new()
                    .name("raw-mjpeg".into())
                    .spawn(move || {
                        hf::run_raw_mjpeg_stream_loop(&url, &stop, |vf| {
                            if let Ok(decoded) = decode_jpeg_frame(vf.data, vf.angle_deg, vf.seq) {
                                let _ = frame_tx.try_send(decoded);
                                if let Some(c) = &ctx {
                                    c.request_repaint();
                                }
                            }
                        });
                    })
                    .expect("spawn raw-mjpeg");
                threads.push(handle);
            }
        }

        Self {
            cmd_tx,
            event_rx,
            frame_rx,
            stop,
            threads,
        }
    }

    pub fn send(&self, cmd: SessionCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    #[must_use]
    pub fn drain_events(&self) -> Vec<SessionEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }

    /// Returns the most recent decoded video frame, dropping any stale queued frame.
    #[must_use]
    pub fn latest_frame(&self) -> Option<DecodedFrame> {
        let mut latest = None;
        while let Ok(f) = self.frame_rx.try_recv() {
            latest = Some(f);
        }
        latest
    }
}

impl Drop for CameraSession {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(SessionCommand::Disconnect);
        self.stop.store(true, Ordering::Relaxed);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
    }
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn run_hf_control_actor(
    ctrl: &HfControlClient,
    ip: Ipv4Addr,
    video_port: u16,
    sensor_port: u16,
    local_ip: Option<Ipv4Addr>,
    stream_url: Option<String>,
    mut board_info: Option<BoardInfo>,
    cmd_rx: &Receiver<SessionCommand>,
    event_tx: &Sender<SessionEvent>,
    frame_tx: Sender<DecodedFrame>,
    stop: &Arc<AtomicBool>,
    ctx: Option<&egui::Context>,
) {
    // 1. Initial control handshake (BoardInfo + Battery + Brightness + Tweezers) BEFORE video
    if board_info.is_none() {
        match ctrl.get_board_info() {
            Ok(info) => {
                let model_label = info.model_spec().map_or_else(
                    || info.display_model().to_string(),
                    |m| {
                        format!(
                            "{} (ID {}, {})",
                            m.canonical_name,
                            m.product_id,
                            m.sensor_tier_label()
                        )
                    },
                );
                let _ = event_tx.send(SessionEvent::Log(format!(
                    "HF BoardInfo: model={model_label}, soc={:?}, fw={:?}",
                    info.soc, info.firmware
                )));
                let _ = event_tx.send(SessionEvent::BoardInfo(Box::new(info.clone())));
                board_info = Some(info);
            }
            Err(err) => {
                let _ = event_tx.send(SessionEvent::Log(format!(
                    "HF BoardInfo query failed on {}: {err}",
                    ctrl.device_ip()
                )));
            }
        }
    } else if let Some(info) = &board_info {
        let model_label = info.model_spec().map_or_else(
            || info.display_model().to_string(),
            |m| {
                format!(
                    "{} (ID {}, {})",
                    m.canonical_name,
                    m.product_id,
                    m.sensor_tier_label()
                )
            },
        );
        let _ = event_tx.send(SessionEvent::Log(format!(
            "HF connected: model={model_label}, soc={:?}, fw={:?}",
            info.soc, info.firmware
        )));
    }
    let is_fw4 = board_info
        .as_ref()
        .is_some_and(BoardInfo::is_firmware_4_or_newer);
    if let Some(info) = &board_info
        && info.needs_4_0_24_wifi_power_fix()
    {
        let _ = ctrl.update_board_info(r#"{"wifi_power":[17,15,14,6]}"#);
    }

    let mut batt_smoother = HfBatterySmoother::default();
    match ctrl.get_battery(board_info.as_ref()) {
        Ok(batt) => {
            let smoothed = batt_smoother.update(batt);
            let _ = event_tx.send(SessionEvent::Log(format!(
                "HF Battery OK on {}: {}% (raw=0x{:08X})",
                ctrl.device_ip(),
                smoothed.percent,
                smoothed.raw
            )));
            let _ = event_tx.send(SessionEvent::Battery(smoothed));
        }
        Err(err) => {
            let _ = event_tx.send(SessionEvent::Log(format!(
                "HF Battery query failed on {}: {err}",
                ctrl.device_ip()
            )));
        }
    }
    if let Ok(Some(b)) = ctrl.set_camera_brightness(-2)
        && b >= 0
    {
        #[allow(clippy::cast_sign_loss)]
        let _ = event_tx.send(SessionEvent::Brightness(b as u8));
    }
    if let Ok(Some(tw)) = ctrl.trigger_tweezers(-2) {
        let _ = event_tx.send(SessionEvent::Tweezers(tw));
    }

    // 2. Now start HF video (UDP 58080) & sensor (UDP 58098) threads with real BoardInfo flags
    let float_angle = board_info
        .as_ref()
        .and_then(|b| b.float_angle)
        .unwrap_or(false);
    let is_bk7252n = board_info.as_ref().is_some_and(BoardInfo::is_bk7252n);

    let _ = event_tx.send(SessionEvent::Log(format!(
        "HF starting video on {ip}:{video_port} (float_angle={float_angle}, bk7252n={is_bk7252n})"
    )));

    let video_thread = if stop.load(Ordering::Relaxed) {
        None
    } else {
        let stop_v = Arc::clone(stop);
        let ctx_v = ctx.cloned();
        std::thread::Builder::new()
            .name("hf-video".into())
            .spawn(move || {
                let dispatch = |vf: VideoFrame| {
                    if vf.codec == VideoCodec::Mjpeg
                        && let Ok(decoded) = decode_jpeg_frame(vf.data, vf.angle_deg, vf.seq)
                    {
                        let _ = frame_tx.try_send(decoded);
                        if let Some(c) = &ctx_v {
                            c.request_repaint();
                        }
                    }
                };
                if let Some(url) = stream_url {
                    hf::run_raw_mjpeg_stream_loop(&url, &stop_v, dispatch);
                } else {
                    hf::run_udp_video_loop(
                        ip,
                        video_port,
                        local_ip,
                        float_angle,
                        is_bk7252n,
                        &stop_v,
                        dispatch,
                    );
                }
            })
            .ok()
    };

    if is_fw4 && !stop.load(Ordering::Relaxed) {
        let _ = ctrl.trigger_led(0, 1);
    }

    let sensor_thread = if stop.load(Ordering::Relaxed) {
        None
    } else {
        let stop_s = Arc::clone(stop);
        let event_tx_s = event_tx.clone();
        let ctx_s = ctx.cloned();
        std::thread::Builder::new()
            .name("hf-sensor".into())
            .spawn(move || {
                hf::run_sensor_loop(ip, sensor_port, local_ip, &stop_s, |telemetry| {
                    let _ = event_tx_s.send(SessionEvent::Sensor(telemetry));
                    if let Some(c) = &ctx_s {
                        c.request_repaint();
                    }
                });
            })
            .ok()
    };

    if let Some(c) = ctx {
        c.request_repaint();
    }

    let mut last_batt_poll = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        match cmd_rx.recv_timeout(Duration::from_millis(250)) {
            Ok(SessionCommand::Disconnect) => {
                stop.store(true, Ordering::Relaxed);
                break;
            }
            Ok(cmd) => {
                let res: Result<(), crate::error::Error> = match cmd {
                    SessionCommand::RefreshBoardInfo => ctrl.get_board_info().map(|info| {
                        board_info = Some(info.clone());
                        let _ = event_tx.send(SessionEvent::BoardInfo(Box::new(info)));
                    }),
                    SessionCommand::UpdateBoardInfoJson(json) => {
                        ctrl.update_board_info(&json).map(|ok| {
                            let _ = event_tx.send(SessionEvent::Log(format!(
                                "HF UpdateBoardInfo: {}",
                                if ok { "OK" } else { "no ack" }
                            )));
                        })
                    }
                    SessionCommand::QueryBattery => {
                        ctrl.get_battery(board_info.as_ref()).map(|b| {
                            let _ = event_tx.send(SessionEvent::Battery(b));
                        })
                    }
                    SessionCommand::SetBrightness { value, commit } => {
                        #[allow(clippy::cast_possible_wrap)]
                        let v = value.min(100) as i8;
                        let r = ctrl.set_camera_brightness(v);
                        if r.is_ok() && commit {
                            let _ = ctrl.set_camera_brightness(-1);
                        }
                        r.map(|_| {
                            let _ = event_tx.send(SessionEvent::Brightness(value.min(100)));
                        })
                    }
                    SessionCommand::QueryBrightness => ctrl.set_camera_brightness(-2).map(|opt| {
                        if let Some(v) = opt
                            && v >= 0
                        {
                            #[allow(clippy::cast_sign_loss)]
                            let _ = event_tx.send(SessionEvent::Brightness(v as u8));
                        }
                    }),
                    SessionCommand::SetTweezers(st) => ctrl.trigger_tweezers(st as i8).map(|res| {
                        let _ = event_tx.send(SessionEvent::Tweezers(res.unwrap_or(st)));
                    }),
                    SessionCommand::QueryTweezers => ctrl.trigger_tweezers(-2).map(|res| {
                        if let Some(st) = res {
                            let _ = event_tx.send(SessionEvent::Tweezers(st));
                        }
                    }),
                    SessionCommand::SetCameraEffect(eff) => ctrl.set_camera_effect(eff),
                    SessionCommand::TriggerLed(b1, b2) => ctrl.trigger_led(b1, b2),
                    SessionCommand::SetMotorSpeed(spd) => ctrl.set_motor_speed(spd),
                    SessionCommand::SetDisinfection(en) => ctrl.set_disinfection(en),
                    SessionCommand::SetMagnetoCheck(en) => ctrl.set_magneto_check(en),
                    SessionCommand::TriggerReliability(v) => ctrl.trigger_reliability(v).map(|r| {
                        let _ =
                            event_tx.send(SessionEvent::Log(format!("Reliability reply: {r:?}")));
                    }),
                    SessionCommand::W30ChangeMach(sub, val) => ctrl.change_mach_w30(sub, val),
                    SessionCommand::W30ChangeMode(m) => ctrl.change_mode_w30(m),
                    SessionCommand::W30ChangePower(p) => ctrl.change_power_w30(p),
                    SessionCommand::W30QueryInfo => ctrl.get_w30_device_info().map(|s| {
                        let _ = event_tx.send(SessionEvent::W30Status(s));
                    }),
                    SessionCommand::TriggerEBrush(data) => {
                        ctrl.trigger_ebrush_data(&data).map(|r| {
                            let _ = event_tx
                                .send(SessionEvent::Log(format!("E-Brush: {}", r.join(" | "))));
                        })
                    }
                    SessionCommand::ScanWifiAps => ctrl.get_ap_list().map(|list| {
                        let _ = event_tx.send(SessionEvent::WifiApList(list));
                    }),
                    SessionCommand::ConnectWifiAp {
                        ssid,
                        password,
                        save,
                        ..
                    } => {
                        let creds = if password.is_empty() {
                            ssid
                        } else {
                            format!("{ssid},{password}")
                        };
                        ctrl.connect_ap(&creds, save).map(|()| {
                            let _ = event_tx
                                .send(SessionEvent::Log("Sent HF ConnectAP (66 39 03)".into()));
                        })
                    }
                    SessionCommand::ForgetWifiAp(ssid) => ctrl.forget_ap(&ssid),
                    SessionCommand::QueryWifiInfo => {
                        let connected = ctrl.get_connected_ap().unwrap_or_default();
                        let self_ap = ctrl.get_self_ap().unwrap_or_default();
                        let _ = event_tx.send(SessionEvent::WifiInfo { connected, self_ap });
                        Ok(())
                    }
                    SessionCommand::StartSoftAp => ctrl.start_ap(),
                    SessionCommand::StartOta { url, .. } => ctrl.start_ota(&url).map(|()| {
                        let _ = event_tx.send(SessionEvent::Log(format!("HF OTA started: {url}")));
                    }),
                    SessionCommand::Reboot => ctrl.reboot(),
                    SessionCommand::ResetDefault => ctrl.reset_default(),
                    SessionCommand::PowerOff
                    | SessionCommand::SetToothCleanLed(_)
                    | SessionCommand::QueryToothCleanLed
                    | SessionCommand::SetUtLevel(_)
                    | SessionCommand::QueryUtLevel
                    | SessionCommand::SetAging(_)
                    | SessionCommand::QueryAging => Err(crate::error::Error::Unsupported("HF")),
                    SessionCommand::Disconnect => Ok(()),
                };
                if let Err(err) = res {
                    let _ = event_tx.send(SessionEvent::Error(err.to_string()));
                }
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }

        if last_batt_poll.elapsed() >= Duration::from_secs(3) {
            last_batt_poll = Instant::now();
            if let Ok(batt) = ctrl.get_battery(board_info.as_ref()) {
                let smoothed = batt_smoother.update(batt);
                let _ = event_tx.send(SessionEvent::Battery(smoothed));
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    if is_fw4 {
        let _ = ctrl.trigger_led(0, 0);
    }
    if let Some(h) = video_thread {
        let _ = h.join();
    }
    if let Some(h) = sensor_thread {
        let _ = h.join();
    }
    let _ = event_tx.send(SessionEvent::Disconnected);
}

#[allow(clippy::too_many_lines)]
fn run_ml_control_actor(
    mut ctrl: MlControlClient,
    mut board_info: Option<BoardInfo>,
    cmd_rx: &Receiver<SessionCommand>,
    event_tx: &Sender<SessionEvent>,
    stop: &Arc<AtomicBool>,
    ctx: Option<&egui::Context>,
) {
    // Initial queries
    let remote_ver = ctrl.get_remote_version().ok();
    if let Some(ver) = remote_ver {
        let _ = event_tx.send(SessionEvent::RemoteVersion(ver));
    }
    if board_info.is_none()
        && let Ok(info) = ctrl.get_board_info()
    {
        let _ = event_tx.send(SessionEvent::BoardInfo(Box::new(info.clone())));
        board_info = Some(info);
    }
    if let Some(spec) = identify_model(board_info.as_ref(), remote_ver) {
        let _ = event_tx.send(SessionEvent::Log(format!(
            "ML identified: {} (ID {}, {})",
            spec.canonical_name,
            spec.product_id,
            spec.sensor_tier_label()
        )));
    }
    let model = identify_model(board_info.as_ref(), remote_ver)
        .map(|s| s.canonical_name.to_string())
        .or_else(|| board_info.as_ref().and_then(|b| b.model.clone()));
    if let Ok(batt) = ctrl.get_battery(model.as_deref()) {
        let _ = event_tx.send(SessionEvent::Battery(batt));
    }
    if let Ok(pwm) = ctrl.get_camera_pwm()
        && pwm >= 0
    {
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let _ = event_tx.send(SessionEvent::Brightness((pwm.min(100)) as u8));
    }
    if let Ok(leds) = ctrl.get_tooth_clean_led() {
        let _ = event_tx.send(SessionEvent::ToothCleanLeds(leds));
    }
    if let Some(c) = ctx {
        c.request_repaint();
    }

    let mut last_batt_poll = Instant::now();
    let mut last_key_poll = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        match cmd_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(SessionCommand::Disconnect) => {
                stop.store(true, Ordering::Relaxed);
                break;
            }
            Ok(cmd) => {
                let model = board_info.as_ref().and_then(|b| b.model.as_deref());
                let res: Result<(), crate::error::Error> = match cmd {
                    SessionCommand::RefreshBoardInfo => ctrl.get_board_info().map(|info| {
                        board_info = Some(info.clone());
                        let _ = event_tx.send(SessionEvent::BoardInfo(Box::new(info)));
                    }),
                    SessionCommand::UpdateBoardInfoJson(json) => {
                        ctrl.set_board_info(&json).map(|ok| {
                            let _ = event_tx.send(SessionEvent::Log(format!(
                                "ML SetBoardInfo: {}",
                                if ok { "OK" } else { "rejected" }
                            )));
                        })
                    }
                    SessionCommand::QueryBattery => ctrl.get_battery(model).map(|b| {
                        let _ = event_tx.send(SessionEvent::Battery(b));
                    }),
                    SessionCommand::SetBrightness { value, .. } => {
                        ctrl.set_camera_pwm(value).map(|_| {
                            let _ = event_tx.send(SessionEvent::Brightness(value.min(100)));
                        })
                    }
                    SessionCommand::QueryBrightness => ctrl.get_camera_pwm().map(|p| {
                        if p >= 0 {
                            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
                            let _ = event_tx.send(SessionEvent::Brightness((p.min(100)) as u8));
                        }
                    }),
                    SessionCommand::SetTweezers(st) => ctrl.set_tweezer_status(st).map(|_| {
                        let _ = event_tx.send(SessionEvent::Tweezers(st));
                    }),
                    SessionCommand::SetToothCleanLed(leds) => {
                        ctrl.set_tooth_clean_led(leds).map(|_| {
                            let _ = event_tx.send(SessionEvent::ToothCleanLeds(leds));
                        })
                    }
                    SessionCommand::QueryToothCleanLed => ctrl.get_tooth_clean_led().map(|leds| {
                        let _ = event_tx.send(SessionEvent::ToothCleanLeds(leds));
                    }),
                    SessionCommand::SetUtLevel(lvl) => ctrl.set_ut_level(lvl).map(|_| {
                        #[allow(clippy::cast_possible_wrap)]
                        let _ = event_tx.send(SessionEvent::UtLevel(lvl as i32));
                    }),
                    SessionCommand::QueryUtLevel => ctrl.get_ut_level().map(|lvl| {
                        let _ = event_tx.send(SessionEvent::UtLevel(lvl));
                    }),
                    SessionCommand::SetAging(en) => ctrl.set_aging(en).map(|_| {
                        let _ = event_tx.send(SessionEvent::Aging(en));
                    }),
                    SessionCommand::QueryAging => ctrl.get_aging().map(|v| {
                        let _ = event_tx.send(SessionEvent::Aging(v != 0));
                    }),
                    SessionCommand::ScanWifiAps => ctrl.get_ssid_list(0).map(|list| {
                        let _ = event_tx.send(SessionEvent::WifiApList(list));
                    }),
                    SessionCommand::ConnectWifiAp {
                        mode,
                        ssid,
                        password,
                        ..
                    } => ctrl.set_ap_params(mode, &ssid, &password).map(|r| {
                        let _ = event_tx.send(SessionEvent::Log(format!("ML SetApParams -> {r}")));
                    }),
                    SessionCommand::ForgetWifiAp(_) => ctrl.clear_ap_params().map(|r| {
                        let _ =
                            event_tx.send(SessionEvent::Log(format!("ML ClearApParams -> {r}")));
                    }),
                    SessionCommand::QueryWifiInfo => ctrl.get_wifi_state().map(|state| {
                        let _ = event_tx.send(SessionEvent::WifiInfo {
                            connected: state,
                            self_ap: String::new(),
                        });
                    }),
                    SessionCommand::StartOta {
                        url,
                        ml_ip,
                        ml_port,
                    } => {
                        let ip = ml_ip.unwrap_or(Ipv4Addr::LOCALHOST);
                        ctrl.send_update_firmware(ip, ml_port, &url).map(|r| {
                            let _ =
                                event_tx.send(SessionEvent::Log(format!("ML OTA response: {r}")));
                        })
                    }
                    SessionCommand::PowerOff => ctrl.power_off().map(|_| ()),
                    SessionCommand::QueryTweezers
                    | SessionCommand::SetCameraEffect(_)
                    | SessionCommand::TriggerLed(_, _)
                    | SessionCommand::SetMotorSpeed(_)
                    | SessionCommand::SetDisinfection(_)
                    | SessionCommand::SetMagnetoCheck(_)
                    | SessionCommand::TriggerReliability(_)
                    | SessionCommand::W30ChangeMach(_, _)
                    | SessionCommand::W30ChangeMode(_)
                    | SessionCommand::W30ChangePower(_)
                    | SessionCommand::W30QueryInfo
                    | SessionCommand::TriggerEBrush(_)
                    | SessionCommand::StartSoftAp
                    | SessionCommand::Reboot
                    | SessionCommand::ResetDefault => Err(crate::error::Error::Unsupported("ML")),
                    SessionCommand::Disconnect => Ok(()),
                };
                if let Err(err) = res {
                    let _ = event_tx.send(SessionEvent::Error(err.to_string()));
                }
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }

        if last_batt_poll.elapsed() >= Duration::from_secs(3) {
            last_batt_poll = Instant::now();
            let model = board_info.as_ref().and_then(|b| b.model.as_deref());
            if let Ok(batt) = ctrl.get_battery(model) {
                let _ = event_tx.send(SessionEvent::Battery(batt));
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            }
        }
        if last_key_poll.elapsed() >= Duration::from_millis(750) {
            last_key_poll = Instant::now();
            if let Ok(Some(ev)) = ctrl.poll_remote_key() {
                let _ = event_tx.send(SessionEvent::RemoteKey(ev));
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            }
        }
    }

    let _ = event_tx.send(SessionEvent::Disconnected);
}
