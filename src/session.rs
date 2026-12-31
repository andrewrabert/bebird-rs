//! Background camera session actor managing concurrent video streaming, sensor telemetry,
//! serialized control commands, periodic battery polling, and clean shutdown.

use crate::media::{DecodedFrame, decode_jpeg_frame_into};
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
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Single-slot drop-oldest mailbox between network reassembly and JPEG decoding.
/// Network threads overwrite the slot immediately and never block on CPU decoding.
struct RawFrameMailbox {
    slot: Mutex<Option<VideoFrame>>,
    ready: Condvar,
}

impl RawFrameMailbox {
    fn new() -> Self {
        Self {
            slot: Mutex::new(None),
            ready: Condvar::new(),
        }
    }

    fn push(&self, frame: VideoFrame) {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(frame);
        self.ready.notify_one();
    }

    fn take_wait(&self, stop: &AtomicBool) -> Option<VideoFrame> {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(frame) = guard.take() {
                return Some(frame);
            }
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            guard = self
                .ready
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn wake_all(&self) {
        let _guard = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.ready.notify_all();
    }
}

/// Single-slot drop-oldest mailbox between JPEG decoding and the UI render thread.
/// Always hands the freshest decoded frame to the UI with zero queueing backlog.
struct DecodedFrameMailbox {
    slot: Mutex<Option<DecodedFrame>>,
}

impl DecodedFrameMailbox {
    fn new() -> Self {
        Self {
            slot: Mutex::new(None),
        }
    }

    fn push(&self, frame: DecodedFrame) {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(frame);
    }

    fn take(&self) -> Option<DecodedFrame> {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.take()
    }
}

/// Drains immediately queued commands from `cmd_rx`, coalescing consecutive slider updates
/// (`SetBrightness`, `SetMotorSpeed`, `SetUtLevel`, `W30ChangeMode`, `W30ChangePower`) so
/// dragging a slider never builds a backlog of stale control packets.
fn coalesce_command(
    first: SessionCommand,
    cmd_rx: &Receiver<SessionCommand>,
    pending: &mut VecDeque<SessionCommand>,
) -> SessionCommand {
    while let Ok(next) = cmd_rx.try_recv() {
        pending.push_back(next);
    }
    let mut current = first;
    while let Some(front) = pending.front() {
        match (&current, front) {
            (
                SessionCommand::SetBrightness { commit: c1, .. },
                SessionCommand::SetBrightness {
                    value: v2,
                    commit: c2,
                },
            ) => {
                let merged_commit = *c1 || *c2;
                let merged_val = *v2;
                pending.pop_front();
                current = SessionCommand::SetBrightness {
                    value: merged_val,
                    commit: merged_commit,
                };
            }
            (SessionCommand::SetMotorSpeed(_), SessionCommand::SetMotorSpeed(v2)) => {
                let v = *v2;
                pending.pop_front();
                current = SessionCommand::SetMotorSpeed(v);
            }
            (SessionCommand::SetUtLevel(_), SessionCommand::SetUtLevel(v2)) => {
                let v = *v2;
                pending.pop_front();
                current = SessionCommand::SetUtLevel(v);
            }
            (SessionCommand::W30ChangeMode(_), SessionCommand::W30ChangeMode(v2)) => {
                let v = *v2;
                pending.pop_front();
                current = SessionCommand::W30ChangeMode(v);
            }
            (SessionCommand::W30ChangePower(_), SessionCommand::W30ChangePower(v2)) => {
                let v = *v2;
                pending.pop_front();
                current = SessionCommand::W30ChangePower(v);
            }
            _ => break,
        }
    }
    current
}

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
    decoded_mailbox: Arc<DecodedFrameMailbox>,
    raw_mailbox: Arc<RawFrameMailbox>,
    stop: Arc<AtomicBool>,
    extra_stops: Vec<Arc<AtomicBool>>,
    threads: Vec<JoinHandle<()>>,
}

impl CameraSession {
    /// Connects to `target`, spawning serialized control, video receiver(s), dedicated JPEG
    /// decoder, and sensor threads decoupled via drop-oldest latest-frame mailboxes.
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
        let raw_mailbox = Arc::new(RawFrameMailbox::new());
        let decoded_mailbox = Arc::new(DecodedFrameMailbox::new());
        let stop = Arc::new(AtomicBool::new(false));
        let mut extra_stops: Vec<Arc<AtomicBool>> = Vec::new();
        let mut threads = Vec::new();

        // Dedicated JPEG decoder thread decoupled from socket I/O so UDP/TCP packets
        // are always drained at wire speed and only the freshest frame is decoded.
        {
            let raw_rx = Arc::clone(&raw_mailbox);
            let dec_tx = Arc::clone(&decoded_mailbox);
            let stop_dec = Arc::clone(&stop);
            let ctx_dec = repaint_ctx.cloned();
            let handle = std::thread::Builder::new()
                .name("jpeg-decoder".into())
                .spawn(move || {
                    let mut scratch = Vec::new();
                    while let Some(vf) = raw_rx.take_wait(&stop_dec) {
                        if vf.codec == VideoCodec::Mjpeg
                            && let Ok(decoded) =
                                decode_jpeg_frame_into(vf.data, vf.angle_deg, vf.seq, &mut scratch)
                        {
                            dec_tx.push(decoded);
                            if let Some(c) = &ctx_dec {
                                c.request_repaint();
                            }
                        }
                    }
                })
                .expect("spawn jpeg-decoder");
            threads.push(handle);
        }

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
                let raw_tx = Arc::clone(&raw_mailbox);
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
                            &raw_tx,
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
                let stop_tcp = Arc::new(AtomicBool::new(false));
                let udp_active = Arc::new(AtomicBool::new(false));
                extra_stops.push(Arc::clone(&stop_tcp));

                // Concurrent ML TCP 7060 stream thread (skip in loopback UDP-only simulator mode).
                // Automatically yields once low-latency UDP 8030 delivers frames so both
                // transports never interleave or double-decode.
                if !ip.is_loopback() || ports.video_tcp_port.is_some() {
                    let tcp_port = ports.video_tcp_port.unwrap_or(ML_VIDEO_TCP_PORT);
                    let stop_tcp_loop = Arc::clone(&stop_tcp);
                    let udp_seen = Arc::clone(&udp_active);
                    let raw_tx = Arc::clone(&raw_mailbox);
                    let handle = std::thread::Builder::new()
                        .name("ml-tcp-video".into())
                        .spawn(move || {
                            ml::run_tcp_video_loop(ip, tcp_port, &stop_tcp_loop, |vf| {
                                if !udp_seen.load(Ordering::Relaxed) {
                                    raw_tx.push(vf);
                                }
                            });
                        })
                        .expect("spawn ml-tcp-video");
                    threads.push(handle);
                }

                // Concurrent ML UDP 8030 stream thread (preferred low-latency transport)
                {
                    let stop_udp = Arc::clone(&stop);
                    let stop_tcp_on_udp = Arc::clone(&stop_tcp);
                    let udp_seen = Arc::clone(&udp_active);
                    let raw_tx = Arc::clone(&raw_mailbox);
                    let handle = std::thread::Builder::new()
                        .name("ml-udp-video".into())
                        .spawn(move || {
                            ml::run_udp_video_loop(ip, udp_port, local_ip, &stop_udp, |vf| {
                                if !udp_seen.swap(true, Ordering::Relaxed) {
                                    stop_tcp_on_udp.store(true, Ordering::Relaxed);
                                }
                                raw_tx.push(vf);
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
                let raw_tx = Arc::clone(&raw_mailbox);
                let handle = std::thread::Builder::new()
                    .name("raw-mjpeg".into())
                    .spawn(move || {
                        hf::run_raw_mjpeg_stream_loop(&url, &stop, |vf| {
                            raw_tx.push(vf);
                        });
                    })
                    .expect("spawn raw-mjpeg");
                threads.push(handle);
            }
        }

        Self {
            cmd_tx,
            event_rx,
            decoded_mailbox,
            raw_mailbox,
            stop,
            extra_stops,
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

    /// Returns the most recent decoded video frame (drop-oldest, zero backlog).
    #[must_use]
    pub fn latest_frame(&self) -> Option<DecodedFrame> {
        self.decoded_mailbox.take()
    }
}

impl Drop for CameraSession {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(SessionCommand::Disconnect);
        self.stop.store(true, Ordering::Relaxed);
        for s in &self.extra_stops {
            s.store(true, Ordering::Relaxed);
        }
        self.raw_mailbox.wake_all();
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
    raw_mailbox: &Arc<RawFrameMailbox>,
    stop: &Arc<AtomicBool>,
    ctx: Option<&egui::Context>,
) {
    // 1. Initial control handshake (BoardInfo + Battery) BEFORE starting video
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

    // 2. Start HF video (UDP 58080) immediately once BoardInfo + Battery are ready,
    // before optional brightness/tweezers queries so unsupported queries never add
    // 500-1000ms timeouts to time-to-first-frame.
    let float_angle = board_info
        .as_ref()
        .and_then(|b| b.float_angle)
        .unwrap_or(false);
    let is_bk7252n = board_info.as_ref().is_some_and(BoardInfo::is_bk7252n);

    let _ = event_tx.send(SessionEvent::Log(format!(
        "HF starting video on {ip}:{video_port} (float_angle={float_angle}, bk7252n={is_bk7252n})"
    )));

    let video_streaming = Arc::new(AtomicBool::new(false));
    let video_thread = if stop.load(Ordering::Relaxed) {
        None
    } else {
        let stop_v = Arc::clone(stop);
        let raw_tx = Arc::clone(raw_mailbox);
        let streaming_flag = Arc::clone(&video_streaming);
        std::thread::Builder::new()
            .name("hf-video".into())
            .spawn(move || {
                let dispatch = |vf: VideoFrame| {
                    if vf.codec == VideoCodec::Mjpeg {
                        streaming_flag.store(true, Ordering::Relaxed);
                        raw_tx.push(vf);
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
        let streaming_flag = Arc::clone(&video_streaming);
        let ctx_s = ctx.cloned();
        std::thread::Builder::new()
            .name("hf-sensor".into())
            .spawn(move || {
                hf::run_sensor_loop(ip, sensor_port, local_ip, &stop_s, |telemetry| {
                    let _ = event_tx_s.send(SessionEvent::Sensor(telemetry));
                    // Avoid flooding the UI thread / GPU swapchain with 50-100Hz sensor-only
                    // repaints once live video frames are driving UI updates.
                    if !streaming_flag.load(Ordering::Relaxed)
                        && let Some(c) = &ctx_s
                    {
                        c.request_repaint();
                    }
                });
            })
            .ok()
    };

    // Optional post-start state sync (gated by model capabilities so non-tweezer / fixed-LED
    // models do not stall waiting on unsupported command timeouts).
    let model_spec = board_info.as_ref().and_then(BoardInfo::model_spec);
    if !stop.load(Ordering::Relaxed)
        && model_spec.is_none_or(|m| m.can_adjust_light(ProtocolFamily::Hf, board_info.as_ref()))
        && let Ok(Some(b)) = ctrl.set_camera_brightness(-2)
        && b >= 0
    {
        #[allow(clippy::cast_sign_loss)]
        let _ = event_tx.send(SessionEvent::Brightness(b as u8));
    }
    if !stop.load(Ordering::Relaxed)
        && model_spec.is_none_or(|m| m.has_tweezers)
        && let Ok(Some(tw)) = ctrl.trigger_tweezers(-2)
    {
        let _ = event_tx.send(SessionEvent::Tweezers(tw));
    }

    if let Some(c) = ctx {
        c.request_repaint();
    }

    let mut last_batt_poll = Instant::now();
    let mut pending_cmds: VecDeque<SessionCommand> = VecDeque::new();

    while !stop.load(Ordering::Relaxed) {
        let next_cmd = if let Some(c) = pending_cmds.pop_front() {
            Some(c)
        } else {
            match cmd_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(c) => Some(c),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => None,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
        };

        if let Some(raw_cmd) = next_cmd {
            let cmd = coalesce_command(raw_cmd, cmd_rx, &mut pending_cmds);
            if matches!(cmd, SessionCommand::Disconnect) {
                stop.store(true, Ordering::Relaxed);
                break;
            }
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
                SessionCommand::QueryBattery => ctrl.get_battery(board_info.as_ref()).map(|b| {
                    let _ = event_tx.send(SessionEvent::Battery(b));
                }),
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
                    let _ = event_tx.send(SessionEvent::Log(format!("Reliability reply: {r:?}")));
                }),
                SessionCommand::W30ChangeMach(sub, val) => ctrl.change_mach_w30(sub, val),
                SessionCommand::W30ChangeMode(m) => ctrl.change_mode_w30(m),
                SessionCommand::W30ChangePower(p) => ctrl.change_power_w30(p),
                SessionCommand::W30QueryInfo => ctrl.get_w30_device_info().map(|s| {
                    let _ = event_tx.send(SessionEvent::W30Status(s));
                }),
                SessionCommand::TriggerEBrush(data) => ctrl.trigger_ebrush_data(&data).map(|r| {
                    let _ = event_tx.send(SessionEvent::Log(format!("E-Brush: {}", r.join(" | "))));
                }),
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
                        let _ =
                            event_tx.send(SessionEvent::Log("Sent HF ConnectAP (66 39 03)".into()));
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

        if pending_cmds.is_empty()
            && cmd_rx.is_empty()
            && last_batt_poll.elapsed() >= Duration::from_secs(3)
        {
            last_batt_poll = Instant::now();
            // Short single-attempt heartbeat so a dropped packet never stalls user controls for 3.5s
            if let Ok(batt) = ctrl.get_battery_once(board_info.as_ref(), Duration::from_millis(450))
            {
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
    let mut pending_cmds: VecDeque<SessionCommand> = VecDeque::new();

    while !stop.load(Ordering::Relaxed) {
        let next_cmd = if let Some(c) = pending_cmds.pop_front() {
            Some(c)
        } else {
            match cmd_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(c) => Some(c),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => None,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
        };

        if let Some(raw_cmd) = next_cmd {
            let cmd = coalesce_command(raw_cmd, cmd_rx, &mut pending_cmds);
            if matches!(cmd, SessionCommand::Disconnect) {
                stop.store(true, Ordering::Relaxed);
                break;
            }
            let model = board_info.as_ref().and_then(|b| b.model.as_deref());
            let res: Result<(), crate::error::Error> = match cmd {
                SessionCommand::RefreshBoardInfo => ctrl.get_board_info().map(|info| {
                    board_info = Some(info.clone());
                    let _ = event_tx.send(SessionEvent::BoardInfo(Box::new(info)));
                }),
                SessionCommand::UpdateBoardInfoJson(json) => ctrl.set_board_info(&json).map(|ok| {
                    let _ = event_tx.send(SessionEvent::Log(format!(
                        "ML SetBoardInfo: {}",
                        if ok { "OK" } else { "rejected" }
                    )));
                }),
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
                    let _ = event_tx.send(SessionEvent::Log(format!("ML ClearApParams -> {r}")));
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
                        let _ = event_tx.send(SessionEvent::Log(format!("ML OTA response: {r}")));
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

        if pending_cmds.is_empty()
            && cmd_rx.is_empty()
            && last_batt_poll.elapsed() >= Duration::from_secs(3)
        {
            last_batt_poll = Instant::now();
            let model = board_info.as_ref().and_then(|b| b.model.as_deref());
            if let Ok(batt) = ctrl.get_battery(model) {
                let _ = event_tx.send(SessionEvent::Battery(batt));
                if let Some(c) = ctx {
                    c.request_repaint();
                }
            }
        }
        if pending_cmds.is_empty()
            && cmd_rx.is_empty()
            && last_key_poll.elapsed() >= Duration::from_millis(750)
        {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_mailbox_drops_oldest_and_keeps_newest() {
        let mb = RawFrameMailbox::new();
        let stop = AtomicBool::new(false);
        for seq in 1..=5 {
            mb.push(VideoFrame {
                seq,
                codec: VideoCodec::Mjpeg,
                width: None,
                height: None,
                angle_deg: None,
                data: vec![0xFF, 0xD8, 0xFF, 0xD9],
            });
        }
        let latest = mb.take_wait(&stop).expect("latest frame");
        assert_eq!(latest.seq, 5);
    }

    #[test]
    fn coalesce_command_keeps_latest_slider_value_and_preserves_commit() {
        let (tx, rx) = unbounded();
        tx.send(SessionCommand::SetBrightness {
            value: 30,
            commit: false,
        })
        .unwrap();
        tx.send(SessionCommand::SetBrightness {
            value: 60,
            commit: true,
        })
        .unwrap();
        tx.send(SessionCommand::SetBrightness {
            value: 85,
            commit: false,
        })
        .unwrap();
        tx.send(SessionCommand::QueryBattery).unwrap();

        let mut pending = VecDeque::new();
        let merged = coalesce_command(
            SessionCommand::SetBrightness {
                value: 10,
                commit: false,
            },
            &rx,
            &mut pending,
        );
        assert!(matches!(
            merged,
            SessionCommand::SetBrightness {
                value: 85,
                commit: true
            }
        ));
        assert!(matches!(
            pending.pop_front(),
            Some(SessionCommand::QueryBattery)
        ));
    }
}
