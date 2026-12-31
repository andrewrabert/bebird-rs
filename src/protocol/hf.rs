//! Protocol Family 2 — BebirdTube / "HF" / Beken (`com.blackbee.libbb.BebirdTube`).
//!
//! - Byte order: **Big-endian** for multi-byte binary responses (`i32`, `[i16]`)
//! - Control: UDP port `58090` (`0x66 <cmd>` packets)
//! - Video: UDP port `58080` (`20 36` start, `20 37` stop, 4-byte chunk header + raw JPEG),
//!   plus optional `tcp://` and `http://` raw MJPEG streams
//! - Sensor: UDP port `58098` (`86 06 01`/`00`, 32–34B `[i16 BE]` packets)
//! - Passive Broadcast: UDP port `58099` (unsolicited UTF-8 Board Info JSON)

use crate::error::{Error, Result};
use crate::protocol::{
    BatteryState, BatteryStatus, BoardInfo, JPEG_EOI, JPEG_SOI, SensorTelemetry, TweezerState,
    VideoCodec, VideoFrame, W30Status, battery_percent_from_mv, find_marker, rfind_marker,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const HF_VIDEO_UDP_PORT: u16 = 58_080;
pub const HF_CTRL_PORT: u16 = 58_090;
pub const HF_SENSOR_PORT: u16 = 58_098;
pub const HF_ANNOUNCE_PORT: u16 = 58_099;

pub const HF_CHUNK_MAX_LEN: usize = 4096;
pub const HF_FRAME_MAX_LEN: usize = 512 * 1024; // 512 KiB
pub const HF_HEADER_LEN: usize = 4;

/// Exact command byte constants from `BebirdTube.<clinit>`.
pub mod cmd {
    pub const START_VIDEO: [u8; 2] = [0x20, 0x36];
    pub const STOP_VIDEO: [u8; 2] = [0x20, 0x37];

    pub const START_OTA: [u8; 2] = [0x66, 0x38];
    pub const START_CONF: [u8; 4] = [0x66, 0x39, 0x01, 0x01];
    pub const STOP_CONF: [u8; 4] = [0x66, 0x39, 0x01, 0x00];
    pub const UPDATE_BOARD_INFO: [u8; 4] = [0x66, 0x39, 0x01, 0x02];
    pub const GET_AP_LIST: [u8; 3] = [0x66, 0x39, 0x02];
    pub const CONNECT_AP: [u8; 4] = [0x66, 0x39, 0x03, 0x01];
    pub const FORGET_AP: [u8; 3] = [0x66, 0x39, 0x04];
    pub const GET_CONNECTED_AP: [u8; 3] = [0x66, 0x39, 0x05];
    pub const GET_SELF_AP: [u8; 3] = [0x66, 0x39, 0x06];
    pub const GET_BATTERY_VOLTAGE: [u8; 2] = [0x66, 0x3A];
    pub const SET_CAM_EFFECT: [u8; 3] = [0x66, 0x3B, 0x00];
    pub const SET_CAM_BRIGHTNESS: [u8; 3] = [0x66, 0x3C, 0x00];
    pub const START_AP: [u8; 2] = [0x66, 0x3D];
    pub const REBOOT: [u8; 2] = [0x66, 0x3E];
    pub const TRIGGER_LED: [u8; 4] = [0x66, 0x3F, 0x00, 0x00];
    pub const TRIGGER_TWEEZERS: [u8; 3] = [0x66, 0x40, 0x00];
    pub const TRIGGER_RELIABILITY: [u8; 3] = [0x66, 0x41, 0x00];
    pub const TRIGGER_RESET_DEFAULT: [u8; 2] = [0x66, 0x42];
    pub const SET_MOTOR_SPEED: [u8; 3] = [0x66, 0x45, 0x00];
    pub const TRIGGER_EBRUSH_DATA: [u8; 2] = [0x66, 0x46];
    pub const DISINF: [u8; 3] = [0x66, 0x55, 0x01];
    pub const MAGNETO_CHECK: [u8; 3] = [0x66, 0x56, 0x01];

    pub const W30_MACH: [u8; 4] = [0x66, 0x72, 0xAB, 0x00];
    pub const W30_MODE: [u8; 4] = [0x66, 0x72, 0xAA, 0x00];
    pub const W30_POWER: [u8; 4] = [0x66, 0x72, 0xA3, 0x00];
    pub const W30_INFO: [u8; 3] = [0x66, 0x73, 0x00];

    pub const TOGGLE_ANGLE: [u8; 3] = [0x86, 0x06, 0x00];
}

/// Decodes the big-endian `i32` returned by `66 3A` (`GetBatteryVoltage`).
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn decode_hf_battery(raw: i32, info: Option<&BoardInfo>) -> BatteryStatus {
    let status = (raw >> 16) & 0xFFFF;
    let low16 = (raw & 0xFFFF) as u16;

    let state = match status {
        0 | 1 => BatteryState::Discharging,
        2 | 3 => BatteryState::Charging,
        _ => BatteryState::Disconnected,
    };

    let (percent, voltage_mv) = if low16 <= 100 {
        let mut pct = f32::from(low16);
        if info.is_some_and(BoardInfo::is_firmware_1_0_46) {
            pct = (pct / 0.85).min(100.0);
        }
        (pct.round().clamp(0.0, 100.0) as u8, None)
    } else {
        let model = info.and_then(|b| b.model.as_deref());
        (
            battery_percent_from_mv(i32::from(low16), model),
            Some(low16),
        )
    };

    BatteryStatus {
        state,
        percent,
        voltage_mv,
        raw,
    }
}

/// Decodes the inline rotation angle from the final packet (`byte[1] > 0`) of an HF UDP `58080` frame.
#[must_use]
pub fn decode_hf_inline_angle(end_or_angle_hi: u8, angle_lo: u8, float_angle: bool) -> f32 {
    if float_angle {
        let hi = if end_or_angle_hi == 0x0F {
            0
        } else {
            u16::from(end_or_angle_hi) << 8
        };
        let raw = hi + u16::from(angle_lo);
        f32::from(raw) / 10.0
    } else {
        let base = f32::from(angle_lo);
        if end_or_angle_hi == 2 {
            base + 256.0
        } else {
            base
        }
    }
}

/// Parses a 32–34 byte standalone sensor packet from HF UDP `58098` (`[i16 BE; 16..=17]`).
#[must_use]
pub fn parse_sensor_packet(pkt: &[u8]) -> Option<SensorTelemetry> {
    if pkt.len() < 32 {
        return None;
    }
    let read_i16 = |idx: usize| -> i16 {
        let off = idx * 2;
        i16::from_be_bytes([pkt[off], pkt[off + 1]])
    };
    let extra = if pkt.len() >= 34 { read_i16(16) } else { -1 };
    Some(SensorTelemetry {
        angle_deg: read_i16(9),
        aux: [read_i16(13), read_i16(14), read_i16(15)],
        extra,
    })
}

/// Detects the BK7252N YUV byte-shift DMA bug on an RGB24 frame (`StreamSelfLiu40.detectYuvByteShift`).
///
/// Samples the central 50% crop (`x in [W/4, 3W/4)`, `y in [H/4, 3H/4)`), computes BT.601 Y/U/V
/// variances and U/V Pearson correlation, and returns `true` when:
/// `var_u > 600 && var_v > 600 && (var_u + var_v) > 1.2 * var_y && corr_uv > 0.75`.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    clippy::similar_names,
    clippy::many_single_char_names
)]
pub fn detect_yuv_byte_shift(rgb: &[u8], width: usize, height: usize) -> bool {
    if width < 8 || height < 8 || rgb.len() < width * height * 3 {
        return false;
    }
    let x0 = width / 4;
    let x1 = (width * 3) / 4;
    let y0 = height / 4;
    let y1 = (height * 3) / 4;
    let stride = ((x1 - x0) / 64).max(1);

    let mut n = 0u64;
    let mut sum_y = 0.0f64;
    let mut sum_u = 0.0f64;
    let mut sum_v = 0.0f64;
    let mut sum_yy = 0.0f64;
    let mut sum_uu = 0.0f64;
    let mut sum_vv = 0.0f64;
    let mut sum_uv = 0.0f64;

    let mut y_pos = y0;
    while y_pos < y1 {
        let mut x_pos = x0;
        while x_pos < x1 {
            let idx = (y_pos * width + x_pos) * 3;
            let r = f64::from(rgb[idx]);
            let g = f64::from(rgb[idx + 1]);
            let b = f64::from(rgb[idx + 2]);

            let lum = 0.299 * r + 0.587 * g + 0.114 * b;
            let u = -0.169 * r - 0.331 * g + 0.500 * b + 128.0;
            let v = 0.500 * r - 0.419 * g - 0.081 * b + 128.0;

            sum_y += lum;
            sum_u += u;
            sum_v += v;
            sum_yy += lum * lum;
            sum_uu += u * u;
            sum_vv += v * v;
            sum_uv += u * v;
            n += 1;
            x_pos += stride;
        }
        y_pos += stride;
    }

    if n < 16 {
        return false;
    }
    let nf = n as f64;
    let mean_y = sum_y / nf;
    let mean_u = sum_u / nf;
    let mean_v = sum_v / nf;

    let var_y = (sum_yy / nf - mean_y * mean_y).max(0.0);
    let var_u = (sum_uu / nf - mean_u * mean_u).max(0.0);
    let var_v = (sum_vv / nf - mean_v * mean_v).max(0.0);
    let cov_uv = sum_uv / nf - mean_u * mean_v;

    if var_u <= 600.0 || var_v <= 600.0 {
        return false;
    }
    if (var_u + var_v) <= 1.2 * var_y {
        return false;
    }
    let corr_uv = cov_uv / (var_u * var_v).sqrt();
    corr_uv > 0.75
}

/// Downward-only HF battery hysteresis smoother matching `ConnectAndScanEntity$2.run()`
/// (`giveUpTimesBB`). Prevents transient voltage-sag jitter while discharging.
#[derive(Debug, Default)]
pub struct HfBatterySmoother {
    last_percent: Option<u8>,
    hold_polls: u8,
}

impl HfBatterySmoother {
    /// Applies reference smoothing rules and returns the stabilized `BatteryStatus`.
    pub fn update(&mut self, reading: BatteryStatus) -> BatteryStatus {
        if reading.state != BatteryState::Discharging {
            self.last_percent = Some(reading.percent);
            self.hold_polls = 0;
            return reading;
        }
        let Some(prev) = self.last_percent else {
            self.last_percent = Some(reading.percent);
            return reading;
        };
        if self.hold_polls > 0 {
            self.hold_polls -= 1;
            return BatteryStatus {
                percent: prev,
                ..reading
            };
        }
        let delta = i16::from(prev) - i16::from(reading.percent);
        let next = match delta {
            1..=3 => reading.percent,
            4..=5 => {
                self.hold_polls = 5;
                reading.percent
            }
            6..=40 => {
                self.hold_polls = 4;
                prev.saturating_sub(3)
            }
            // Ignore upward fluctuations while discharging (<= 0) and >40% spikes.
            _ => prev,
        };
        self.last_percent = Some(next);
        BatteryStatus {
            percent: next,
            ..reading
        }
    }
}

/// Blocking UDP control client for Family 2 (HF) devices on port `58090`.
///
/// Reuses a single persistent unconnected UDP socket (mirroring `BebirdTube.mSocketCmdUDP`)
/// so the camera sees a stable client ephemeral port across sequential commands.
pub struct HfControlClient {
    target: SocketAddrV4,
    local_ip: Ipv4Addr,
    sock: Mutex<Option<UdpSocket>>,
}

impl HfControlClient {
    #[must_use]
    pub fn new(device_ip: Ipv4Addr, local_ip: Option<Ipv4Addr>) -> Self {
        Self::with_port(device_ip, HF_CTRL_PORT, local_ip)
    }

    #[must_use]
    pub fn with_port(device_ip: Ipv4Addr, port: u16, local_ip: Option<Ipv4Addr>) -> Self {
        Self {
            target: SocketAddrV4::new(device_ip, port),
            local_ip: local_ip.unwrap_or(Ipv4Addr::UNSPECIFIED),
            sock: Mutex::new(None),
        }
    }

    #[must_use]
    pub const fn device_ip(&self) -> Ipv4Addr {
        *self.target.ip()
    }

    fn bind_socket_ip(ip: Ipv4Addr, timeout: Duration) -> Result<UdpSocket> {
        let sock = UdpSocket::bind(SocketAddrV4::new(ip, 0))?;
        sock.set_read_timeout(Some(timeout))?;
        sock.set_write_timeout(Some(timeout))?;
        // Unconnected UDP socket so replies from ephemeral camera source ports are accepted.
        Ok(sock)
    }

    fn bind_socket(&self, timeout: Duration) -> Result<UdpSocket> {
        Self::bind_socket_ip(self.local_ip, timeout)
            .or_else(|_| Self::bind_socket_ip(Ipv4Addr::UNSPECIFIED, timeout))
    }

    /// Forces the persistent socket to re-bind on wildcard `0.0.0.0:0` (matching
    /// `BebirdTube.Init(58090)`'s `new DatagramSocket()`, letting Android's
    /// `ConnectivityManager.bindProcessToNetwork()` select the interface).
    fn rebind_wildcard(&self, timeout: Duration) {
        if let Ok(sock) = Self::bind_socket_ip(Ipv4Addr::UNSPECIFIED, timeout) {
            let mut guard = self
                .sock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = Some(sock);
        }
    }

    fn with_socket<T>(
        &self,
        timeout: Duration,
        drain_stale: bool,
        f: impl FnOnce(&UdpSocket) -> Result<T>,
    ) -> Result<T> {
        let mut guard = self
            .sock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(self.bind_socket(timeout)?);
        }
        let sock = guard.as_ref().expect("socket just initialized");
        if drain_stale {
            let _ = sock.set_nonblocking(true);
            let mut trash = [0u8; 2048];
            while sock.recv_from(&mut trash).is_ok() {}
            let _ = sock.set_nonblocking(false);
        }
        sock.set_read_timeout(Some(timeout))?;
        sock.set_write_timeout(Some(timeout))?;
        let res = f(sock);
        if matches!(res, Err(Error::Io(_))) {
            // Re-open socket cleanly on hard I/O error (e.g. network change).
            *guard = None;
        }
        res
    }

    fn send_only(&self, bytes: &[u8]) -> Result<()> {
        self.with_socket(Duration::from_millis(500), false, |sock| {
            sock.send_to(bytes, self.target)?;
            Ok(())
        })
    }

    fn send_recv_one(&self, bytes: &[u8], timeout: Duration) -> Result<Vec<u8>> {
        self.with_socket(timeout, true, |sock| {
            sock.send_to(bytes, self.target)?;
            let mut buf = [0u8; 4096];
            match sock.recv_from(&mut buf) {
                Ok((n, _)) => Ok(buf[..n].to_vec()),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    Err(Error::Timeout)
                }
                Err(e) => Err(e.into()),
            }
        })
    }

    /// `66 39 01 01`: Fetches Board Info JSON (reassembling up to 5 UDP chunks until `'}'`,
    /// filtering spurious short non-`}` packets per `BebirdTube.GetBoardInfo()`).
    ///
    /// Automatically falls back to wildcard `0.0.0.0:0` (matching `BebirdTube.Init`) and
    /// 5-byte `GetBoardInfo2` (`66 39 01 01 00`) if the first attempt times out.
    pub fn get_board_info(&self) -> Result<BoardInfo> {
        let attempts: &[(&[u8], bool)] = &[
            (&cmd::START_CONF, false),
            (&cmd::START_CONF, true),
            (&[0x66, 0x39, 0x01, 0x01, 0x00], true),
        ];
        let mut last_err = Error::Timeout;
        for (idx, &(req_bytes, use_wildcard)) in attempts.iter().enumerate() {
            if idx > 0 {
                std::thread::sleep(Duration::from_millis(200));
            }
            if use_wildcard && !self.local_ip.is_unspecified() {
                self.rebind_wildcard(Duration::from_millis(1000));
            }
            let res = self.with_socket(Duration::from_millis(1000), true, |sock| {
                sock.send_to(req_bytes, self.target)?;
                let mut combined = Vec::with_capacity(2048);
                let mut buf = [0u8; 4096];

                for _ in 0..5 {
                    match sock.recv_from(&mut buf) {
                        Ok((n, _)) if n > 0 => {
                            let chunk = &buf[..n];
                            let last_non_ws = chunk
                                .iter()
                                .rposition(|&b| b != 0 && !b.is_ascii_whitespace())
                                .map(|i| chunk[i]);
                            // BebirdTube.GetBoardInfo ignores spurious short packets (<5B) not ending in '}'
                            if n < 5 && last_non_ws != Some(b'}') {
                                continue;
                            }
                            combined.extend_from_slice(chunk);
                            let end_byte = combined
                                .iter()
                                .rposition(|&b| b != 0 && !b.is_ascii_whitespace())
                                .map(|i| combined[i]);
                            if end_byte == Some(b'}') {
                                break;
                            }
                        }
                        Ok(_) => break,
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            break;
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                if combined.is_empty() {
                    return Err(Error::Timeout);
                }
                let raw = String::from_utf8_lossy(&combined);
                BoardInfo::parse_lenient(&raw).map_err(|err| {
                    let preview: String = raw.chars().take(120).collect();
                    let hex_prefix: Vec<String> = combined
                        .iter()
                        .take(12)
                        .map(|b| format!("{b:02X}"))
                        .collect();
                    Error::InvalidResponse(format!(
                        "BoardInfo parse err ({err}); {}B hex=[{}] txt={preview:?}",
                        combined.len(),
                        hex_prefix.join(" ")
                    ))
                })
            });

            match res {
                Ok(info) => return Ok(info),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    /// `66 39 01 02 <json>\0`: Updates Board Info JSON fields on the device.
    pub fn update_board_info(&self, json: &str) -> Result<bool> {
        let mut req = Vec::with_capacity(5 + json.len());
        req.extend_from_slice(&cmd::UPDATE_BOARD_INFO);
        req.extend_from_slice(json.as_bytes());
        req.push(0x00);
        match self.send_recv_one(&req, Duration::from_millis(800)) {
            Ok(resp) => Ok(!resp.is_empty()),
            Err(Error::Timeout) => Ok(true), // some firmware does not ack
            Err(e) => Err(e),
        }
    }

    /// `66 39 02`: Scans nearby Wi-Fi APs (concatenating multi-packet replies until timeout).
    pub fn get_ap_list(&self) -> Result<String> {
        self.with_socket(Duration::from_millis(800), true, |sock| {
            sock.send_to(&cmd::GET_AP_LIST, self.target)?;
            let mut out = String::new();
            let mut buf = [0u8; 2048];
            for _ in 0..16 {
                match sock.recv_from(&mut buf) {
                    Ok((n, _)) if n > 0 => {
                        let s = String::from_utf8_lossy(&buf[..n]);
                        out.push_str(s.trim_end_matches('\0'));
                    }
                    _ => break,
                }
            }
            Ok(out)
        })
    }

    /// `66 39 03 <save:0|1> <creds>\0`: Connects device to an external Wi-Fi AP.
    pub fn connect_ap(&self, creds: &str, save: bool) -> Result<()> {
        let mut req = Vec::with_capacity(5 + creds.len());
        req.extend_from_slice(&cmd::CONNECT_AP);
        req[3] = u8::from(save);
        req.extend_from_slice(creds.as_bytes());
        req.push(0x00);
        self.send_only(&req)
    }

    /// `66 39 04 <ssid>\0`: Forgets a saved Wi-Fi AP.
    pub fn forget_ap(&self, ssid: &str) -> Result<()> {
        let mut req = Vec::with_capacity(4 + ssid.len());
        req.extend_from_slice(&cmd::FORGET_AP);
        req.extend_from_slice(ssid.as_bytes());
        req.push(0x00);
        self.send_only(&req)
    }

    /// `66 39 05`: Returns currently connected STA AP SSID.
    pub fn get_connected_ap(&self) -> Result<String> {
        let resp = self.send_recv_one(&cmd::GET_CONNECTED_AP, Duration::from_millis(800))?;
        Ok(String::from_utf8_lossy(&resp)
            .trim_end_matches('\0')
            .to_string())
    }

    /// `66 39 06`: Returns the camera's own SoftAP SSID.
    pub fn get_self_ap(&self) -> Result<String> {
        let resp = self.send_recv_one(&cmd::GET_SELF_AP, Duration::from_millis(800))?;
        Ok(String::from_utf8_lossy(&resp)
            .trim_end_matches('\0')
            .to_string())
    }

    /// `66 3A`: Queries battery status/voltage (`i32 BE`) with a single short timeout
    /// (suitable for periodic heartbeat polling without stalling queued control commands).
    pub fn get_battery_once(
        &self,
        info: Option<&BoardInfo>,
        timeout: Duration,
    ) -> Result<BatteryStatus> {
        let resp = self.send_recv_one(&cmd::GET_BATTERY_VOLTAGE, timeout)?;
        if resp.len() >= 4 {
            let raw = i32::from_be_bytes([resp[0], resp[1], resp[2], resp[3]]);
            Ok(decode_hf_battery(raw, info))
        } else {
            Err(Error::InvalidResponse(format!(
                "short battery response: {} bytes ({resp:02X?})",
                resp.len()
            )))
        }
    }

    /// `66 3A`: Queries battery status/voltage (`i32 BE`) with a `1500 ms` timeout and one
    /// retry after `500 ms` sleep (mirroring `BebirdTube.probeBatteryAtDeviceAp` and
    /// `ConnectAndScanEntity`'s retry loop). On retry, falls back to wildcard `0.0.0.0:0`.
    pub fn get_battery(&self, info: Option<&BoardInfo>) -> Result<BatteryStatus> {
        let mut last_err = Error::Timeout;
        for attempt in 0..2 {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(500));
                if !self.local_ip.is_unspecified() {
                    self.rebind_wildcard(Duration::from_millis(1500));
                }
            }
            match self.get_battery_once(info, Duration::from_millis(1500)) {
                Ok(batt) => return Ok(batt),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }

    /// `66 3B <effect>`: Sets camera color/image effect index.
    pub fn set_camera_effect(&self, effect: u8) -> Result<()> {
        let mut pkt = cmd::SET_CAM_EFFECT;
        pkt[2] = effect;
        self.send_only(&pkt)
    }

    /// `66 3C <val:i8>`: `0..=100` sets brightness; `-1` (`0xFF`) persists; `-2` (`0xFE`) queries.
    pub fn set_camera_brightness(&self, val: i8) -> Result<Option<i8>> {
        let mut pkt = cmd::SET_CAM_BRIGHTNESS;
        pkt[2] = val.to_ne_bytes()[0];
        if val == -2 {
            let resp = self.send_recv_one(&pkt, Duration::from_millis(500))?;
            Ok(resp.first().map(|&b| i8::from_ne_bytes([b])))
        } else {
            self.send_only(&pkt)?;
            Ok(None)
        }
    }

    /// `66 3D`: Switches device back to SoftAP mode.
    pub fn start_ap(&self) -> Result<()> {
        self.send_only(&cmd::START_AP)
    }

    /// `66 3E`: Reboots the device.
    pub fn reboot(&self) -> Result<()> {
        self.send_only(&cmd::REBOOT)
    }

    /// `66 3F <b1> <b2>`: Controls camera LED (`(0, 1)` on, `(0, 0)` off).
    pub fn trigger_led(&self, b1: u8, b2: u8) -> Result<()> {
        let mut pkt = cmd::TRIGGER_LED;
        pkt[2] = b1;
        pkt[3] = b2;
        self.send_only(&pkt)
    }

    /// `66 40 <action:i8>`: `1` open, `2` close, `-2` (`0xFE`) query status.
    pub fn trigger_tweezers(&self, action: i8) -> Result<Option<TweezerState>> {
        let mut pkt = cmd::TRIGGER_TWEEZERS;
        pkt[2] = action.to_ne_bytes()[0];
        match self.send_recv_one(&pkt, Duration::from_millis(500)) {
            Ok(resp) => Ok(resp
                .first()
                .and_then(|&b| TweezerState::from_wire(i8::from_ne_bytes([b])))),
            Err(Error::Timeout) if action != -2 => Ok(TweezerState::from_wire(action)),
            Err(e) => Err(e),
        }
    }

    /// `66 41 <val>`: Toggles factory reliability test mode.
    pub fn trigger_reliability(&self, val: u8) -> Result<Option<u8>> {
        let mut pkt = cmd::TRIGGER_RELIABILITY;
        pkt[2] = val;
        match self.send_recv_one(&pkt, Duration::from_millis(500)) {
            Ok(resp) => Ok(resp.first().copied()),
            Err(Error::Timeout) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `66 42`: Resets device board configuration to factory defaults.
    pub fn reset_default(&self) -> Result<()> {
        self.send_only(&cmd::TRIGGER_RESET_DEFAULT)
    }

    /// `66 45 <speed>`: Sets MCU motor speed (`0..=100`).
    pub fn set_motor_speed(&self, speed: u8) -> Result<()> {
        let mut pkt = cmd::SET_MOTOR_SPEED;
        pkt[2] = speed.min(100);
        self.send_only(&pkt)
    }

    /// `66 46 <data>\0`: Exchanges e-brush data packets until timeout.
    pub fn trigger_ebrush_data(&self, data: &str) -> Result<Vec<String>> {
        self.with_socket(Duration::from_millis(500), true, |sock| {
            let mut req = Vec::with_capacity(3 + data.len());
            req.extend_from_slice(&cmd::TRIGGER_EBRUSH_DATA);
            req.extend_from_slice(data.as_bytes());
            req.push(0x00);
            sock.send_to(&req, self.target)?;
            let mut replies = Vec::new();
            let mut buf = [0u8; 1024];
            for _ in 0..16 {
                match sock.recv_from(&mut buf) {
                    Ok((n, _)) if n > 0 => {
                        replies.push(
                            String::from_utf8_lossy(&buf[..n])
                                .trim_end_matches('\0')
                                .to_string(),
                        );
                    }
                    _ => break,
                }
            }
            Ok(replies)
        })
    }

    /// `66 55 <0|1>`: Enables or disables UV disinfection LED.
    pub fn set_disinfection(&self, enable: bool) -> Result<()> {
        let mut pkt = cmd::DISINF;
        pkt[2] = u8::from(enable);
        self.send_only(&pkt)
    }

    /// `66 56 <0|1>`: Enables or disables magnetometer/Hall check.
    pub fn set_magneto_check(&self, enable: bool) -> Result<()> {
        let mut pkt = cmd::MAGNETO_CHECK;
        pkt[2] = u8::from(enable);
        self.send_only(&pkt)
    }

    /// `66 38 <url>\0`: Starts HTTP firmware OTA update from `url`.
    pub fn start_ota(&self, url: &str) -> Result<()> {
        let mut req = Vec::with_capacity(3 + url.len());
        req.extend_from_slice(&cmd::START_OTA);
        req.extend_from_slice(url.as_bytes());
        req.push(0x00);
        self.send_only(&req)
    }

    /// `66 72 AB 00` / `66 72 AA <val>`: W30 machine control (`changeMachW30`).
    pub fn change_mach_w30(&self, subcmd: u8, val: u8) -> Result<()> {
        let mut pkt = cmd::W30_MACH;
        pkt[2] = subcmd;
        if subcmd == 0xAA {
            pkt[3] = val;
        }
        self.send_only(&pkt)
    }

    /// `66 72 AA <mode>`: W30 mode selector (`changeModeW30`).
    pub fn change_mode_w30(&self, mode: u8) -> Result<()> {
        let mut pkt = cmd::W30_MODE;
        pkt[3] = mode;
        self.send_only(&pkt)
    }

    /// `66 72 A3 <power>`: W30 power level (`changePowerW30`).
    pub fn change_power_w30(&self, power: u8) -> Result<()> {
        let mut pkt = cmd::W30_POWER;
        pkt[3] = power;
        self.send_only(&pkt)
    }

    /// `66 73 00`: Reads 16-byte W30 status array.
    pub fn get_w30_device_info(&self) -> Result<W30Status> {
        let resp = self.send_recv_one(&cmd::W30_INFO, Duration::from_millis(500))?;
        if resp.len() < 16 {
            return Err(Error::InvalidResponse(format!(
                "short W30 status: {} bytes",
                resp.len()
            )));
        }
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&resp[..16]);
        Ok(W30Status { bytes })
    }
}

struct HfFrameSlot {
    frame_buf: Vec<u8>,
    frame_id: Option<u8>,
    chunk_stride: usize,
    total_packets: Option<usize>,
    frame_len: usize,
    angle_deg: Option<f32>,
    received: [bool; 256],
    received_count: usize,
}

impl HfFrameSlot {
    fn new() -> Self {
        Self {
            frame_buf: vec![0u8; HF_FRAME_MAX_LEN],
            frame_id: None,
            chunk_stride: 0,
            total_packets: None,
            frame_len: 0,
            angle_deg: None,
            received: [false; 256],
            received_count: 0,
        }
    }

    fn reset(&mut self, frame_id: u8, chunk_stride: usize) {
        self.frame_id = Some(frame_id);
        self.chunk_stride = chunk_stride;
        self.total_packets = None;
        self.frame_len = 0;
        self.angle_deg = None;
        self.received.fill(false);
        self.received_count = 0;
    }
}

/// Double-buffered stateful reassembler for HF UDP `58080` 4-byte-header JPEG chunk streams.
/// Maintains 2 frame slots by `frame_id` so packets reordered across adjacent frame boundaries
/// (or when chunk 2 arrives slightly before chunk 1) do not drop whole frames.
pub struct HfFrameAssembler {
    float_angle: bool,
    slots: [HfFrameSlot; 2],
    next_slot: usize,
    last_chunk_stride: usize,
    seq_counter: u32,
}

impl HfFrameAssembler {
    #[must_use]
    pub fn new(float_angle: bool) -> Self {
        Self {
            float_angle,
            slots: [HfFrameSlot::new(), HfFrameSlot::new()],
            next_slot: 0,
            last_chunk_stride: 0,
            seq_counter: 0,
        }
    }

    pub fn set_float_angle(&mut self, float_angle: bool) {
        self.float_angle = float_angle;
    }

    /// Feeds one UDP datagram from port `58080`. Returns `Some(VideoFrame)` once all chunks arrive.
    pub fn push_packet(&mut self, pkt: &[u8]) -> Option<VideoFrame> {
        if pkt.len() <= HF_HEADER_LEN || pkt.len() > HF_CHUNK_MAX_LEN {
            return None;
        }
        let fid = pkt[0];
        let end_or_hi = pkt[1];
        let pkt_idx = pkt[2] as usize; // 1-based
        let angle_lo = pkt[3];
        let chunk = &pkt[HF_HEADER_LEN..];
        let chunk_len = chunk.len();

        if pkt_idx == 0 {
            return None;
        }

        let slot_idx = if let Some(idx) = self.slots.iter().position(|s| s.frame_id == Some(fid)) {
            if pkt_idx == 1 && self.slots[idx].chunk_stride != chunk_len {
                self.slots[idx].reset(fid, chunk_len);
                self.last_chunk_stride = chunk_len;
            }
            idx
        } else {
            let stride = if pkt_idx == 1 || end_or_hi == 0 {
                chunk_len
            } else if self.last_chunk_stride > 0 {
                self.last_chunk_stride
            } else {
                return None;
            };
            if pkt_idx == 1 {
                self.last_chunk_stride = chunk_len;
            }
            let idx = self.next_slot;
            self.next_slot ^= 1;
            self.slots[idx].reset(fid, stride);
            idx
        };

        let slot = &mut self.slots[slot_idx];
        if slot.chunk_stride == 0 {
            return None;
        }

        let offset = (pkt_idx - 1).checked_mul(slot.chunk_stride)?;
        if offset + chunk_len + 1 > slot.frame_buf.len() {
            slot.frame_id = None;
            return None;
        }

        slot.frame_buf[offset..offset + chunk_len].copy_from_slice(chunk);
        let bit_idx = pkt_idx - 1;
        if !slot.received[bit_idx] {
            slot.received[bit_idx] = true;
            slot.received_count += 1;
        }

        if end_or_hi > 0 {
            slot.total_packets = Some(pkt_idx);
            let mut flen = offset + chunk_len;
            // Truncated EOI quirk: if final chunk matches first chunk length, append 0xD9
            if chunk_len == slot.chunk_stride && flen < slot.frame_buf.len() {
                slot.frame_buf[flen] = 0xD9;
                flen += 1;
            }
            slot.frame_len = flen;
            slot.angle_deg = Some(decode_hf_inline_angle(
                end_or_hi,
                angle_lo,
                self.float_angle,
            ));
        }

        let total = slot.total_packets?;
        if slot.received_count < total || !slot.received[..total].iter().all(|&b| b) {
            return None;
        }

        let raw_slice = &slot.frame_buf[..slot.frame_len];
        let soi = find_marker(raw_slice, JPEG_SOI)?;
        let eoi_rel = rfind_marker(&raw_slice[soi..], JPEG_EOI)?;
        let jpeg = raw_slice[soi..=(soi + eoi_rel + 1)].to_vec();

        self.seq_counter = self.seq_counter.wrapping_add(1);
        let angle = slot.angle_deg;
        slot.frame_id = None;

        Some(VideoFrame {
            seq: self.seq_counter,
            codec: VideoCodec::Mjpeg,
            width: None,
            height: None,
            angle_deg: angle,
            data: jpeg,
        })
    }
}

/// Runs the HF UDP (`58080`) video stream loop with `2s`/`5s` stall watchdog and optional
/// BK7252N YUV byte-shift one-time auto-recovery.
pub fn run_udp_video_loop(
    device_ip: Ipv4Addr,
    port: u16,
    local_ip: Option<Ipv4Addr>,
    float_angle: bool,
    check_bk7252n_shift: bool,
    stop: &Arc<AtomicBool>,
    mut on_frame: impl FnMut(VideoFrame),
) {
    let bind_ip = local_ip.unwrap_or(Ipv4Addr::UNSPECIFIED);
    let target = SocketAddrV4::new(device_ip, port);
    let Ok(sock2) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else {
        return;
    };
    let _ = sock2.set_recv_buffer_size(HF_FRAME_MAX_LEN);
    #[cfg(not(target_os = "windows"))]
    let _ = sock2.set_tos_v4(0x10); // IPTOS_LOWDELAY
    let _ = sock2.set_read_timeout(Some(Duration::from_millis(500)));
    if sock2.bind(&SocketAddrV4::new(bind_ip, 0).into()).is_err() {
        return;
    }
    let sock = UdpSocket::from(sock2);

    let _ = sock.send_to(&cmd::START_VIDEO, target);
    let mut assembler = HfFrameAssembler::new(float_angle);
    let mut rx = [0u8; HF_CHUNK_MAX_LEN];

    let mut first_frame_seen = false;
    let mut last_frame_at = Instant::now();
    let mut yuv_checked_frames = 0u8;
    let mut yuv_recovered = false;

    while !stop.load(Ordering::Relaxed) {
        let stall_limit = if first_frame_seen {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(2)
        };
        if last_frame_at.elapsed() >= stall_limit {
            let _ = sock.send_to(&cmd::STOP_VIDEO, target);
            std::thread::sleep(Duration::from_millis(100));
            let _ = sock.send_to(&cmd::START_VIDEO, target);
            last_frame_at = Instant::now();
        }

        match sock.recv_from(&mut rx) {
            Ok((n, _)) => {
                if let Some(frame) = assembler.push_packet(&rx[..n]) {
                    first_frame_seen = true;
                    last_frame_at = Instant::now();

                    if check_bk7252n_shift && !yuv_recovered && yuv_checked_frames < 2 {
                        yuv_checked_frames += 1;
                        let mut dec = zune_jpeg::JpegDecoder::new(
                            zune_jpeg::zune_core::bytestream::ZCursor::new(&frame.data),
                        );
                        if let Ok(rgb) = dec.decode()
                            && let Some((w, h)) = dec.output_dimensions()
                            && detect_yuv_byte_shift(&rgb, w, h)
                        {
                            yuv_recovered = true;
                            log::warn!(
                                "BK7252N YUV byte-shift detected; restarting HF video stream"
                            );
                            let _ = sock.send_to(&cmd::STOP_VIDEO, target);
                            std::thread::sleep(Duration::from_millis(50));
                            let _ = sock.send_to(&cmd::START_VIDEO, target);
                            continue;
                        }
                    }

                    on_frame(frame);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    let _ = sock.send_to(&cmd::STOP_VIDEO, target);
}

/// Runs the HF standalone sensor / angle UDP (`58098`) loop with a 50-failure watchdog.
pub fn run_sensor_loop(
    device_ip: Ipv4Addr,
    port: u16,
    local_ip: Option<Ipv4Addr>,
    stop: &Arc<AtomicBool>,
    mut on_telemetry: impl FnMut(SensorTelemetry),
) {
    let bind_ip = local_ip.unwrap_or(Ipv4Addr::UNSPECIFIED);
    let target = SocketAddrV4::new(device_ip, port);
    let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(bind_ip, 0)) else {
        return;
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));

    let enable_pkt = [cmd::TOGGLE_ANGLE[0], cmd::TOGGLE_ANGLE[1], 0x01];
    let disable_pkt = [cmd::TOGGLE_ANGLE[0], cmd::TOGGLE_ANGLE[1], 0x00];
    let _ = sock.send_to(&enable_pkt, target);

    let mut rx = [0u8; 128];
    let mut consecutive_failures = 0u32;

    while !stop.load(Ordering::Relaxed) {
        match sock.recv_from(&mut rx) {
            Ok((n, _)) => {
                if let Some(t) = parse_sensor_packet(&rx[..n]) {
                    consecutive_failures = 0;
                    on_telemetry(t);
                } else {
                    consecutive_failures += 1;
                }
            }
            Err(_) => {
                consecutive_failures += 1;
            }
        }
        if consecutive_failures >= 50 {
            consecutive_failures = 0;
            let _ = sock.send_to(&disable_pkt, target);
            std::thread::sleep(Duration::from_millis(20));
            let _ = sock.send_to(&enable_pkt, target);
        }
    }
    let _ = sock.send_to(&disable_pkt, target);
}

/// Runs a raw `tcp://host:port` or `http://host:port/path` MJPEG reader loop (`FF D8`..`FF D9`).
pub fn run_raw_mjpeg_stream_loop(
    url: &str,
    stop: &Arc<AtomicBool>,
    mut on_frame: impl FnMut(VideoFrame),
) {
    let is_http = url.starts_with("http://") || url.starts_with("HTTP://");
    let stripped = url
        .trim_start_matches("http://")
        .trim_start_matches("HTTP://")
        .trim_start_matches("tcp://")
        .trim_start_matches("TCP://");

    let (host_port, path) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], &stripped[idx..]),
        None => (stripped, "/"),
    };
    let connect_target = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };

    let mut seq = 0u32;
    while !stop.load(Ordering::Relaxed) {
        let Ok(mut stream) = TcpStream::connect(&connect_target) else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));

        if is_http {
            let req = format!(
                "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: keep-alive\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).is_err() {
                continue;
            }
        }

        let mut acc = Vec::with_capacity(65536);
        let mut tmp = [0u8; 8192];
        while !stop.load(Ordering::Relaxed) {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    acc.extend_from_slice(&tmp[..n]);
                    if acc.len() > HF_FRAME_MAX_LEN {
                        acc.clear();
                        continue;
                    }
                    loop {
                        let Some(soi) = find_marker(&acc, JPEG_SOI) else {
                            if acc.len() > 1 {
                                let last = *acc.last().unwrap();
                                acc.clear();
                                acc.push(last);
                            }
                            break;
                        };
                        let Some(eoi_rel) = find_marker(&acc[soi + 2..], JPEG_EOI) else {
                            if soi > 0 {
                                acc.drain(..soi);
                            }
                            break;
                        };
                        let end = soi + 2 + eoi_rel + 2;
                        let jpeg = acc[soi..end].to_vec();
                        acc.drain(..end);
                        seq = seq.wrapping_add(1);
                        on_frame(VideoFrame {
                            seq,
                            codec: VideoCodec::Mjpeg,
                            width: None,
                            height: None,
                            angle_deg: None,
                            data: jpeg,
                        });
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_angle_decoding() {
        // Non-float mode
        assert!((decode_hf_inline_angle(1, 180, false) - 180.0).abs() < 0.01);
        assert!((decode_hf_inline_angle(2, 44, false) - 300.0).abs() < 0.01);

        // Float mode with 0x0F sentinel -> high byte 0
        assert!((decode_hf_inline_angle(0x0F, 125, true) - 12.5).abs() < 0.01);
        // Float mode normal: (0x0A << 8) + 0x28 = 2600 -> 260.0 deg
        assert!((decode_hf_inline_angle(0x0A, 0x28, true) - 260.0).abs() < 0.01);
    }

    #[test]
    fn hf_assembler_out_of_order_and_eoi_quirk() {
        let mut asm = HfFrameAssembler::new(true);
        // Chunk 1 (len 4): FF D8 01 02
        let p1 = [7u8, 0, 1, 0, 0xFF, 0xD8, 0x01, 0x02];
        // Chunk 2 (len 4, same as chunk 1 -> missing trailing 0xD9!)
        // End marker 0x0F, angle_lo = 90 -> 9.0 deg
        let p2 = [7u8, 0x0F, 2, 90, 0x03, 0x04, 0x05, 0xFF];

        assert!(asm.push_packet(&p1).is_none());
        let frame = asm.push_packet(&p2).expect("complete frame");
        assert_eq!(
            frame.data,
            vec![0xFF, 0xD8, 0x01, 0x02, 0x03, 0x04, 0x05, 0xFF, 0xD9]
        );
        assert!((frame.angle_deg.unwrap() - 9.0).abs() < 0.01);
    }

    #[test]
    fn hf_assembler_survives_interleaved_adjacent_frames() {
        let mut asm = HfFrameAssembler::new(false);
        // Frame 1 chunk 1
        let f1_p1 = [1u8, 0, 1, 0, 0xFF, 0xD8, 0x11, 0x22];
        // Frame 2 chunk 1 arrives before frame 1 chunk 2 finishes!
        let f2_p1 = [2u8, 0, 1, 0, 0xFF, 0xD8, 0xAA, 0xBB];
        // Frame 1 chunk 2 (final, shorter than chunk 1 so no EOI patch)
        let f1_p2 = [1u8, 1, 2, 45, 0xFF, 0xD9];
        // Frame 2 chunk 2 (final)
        let f2_p2 = [2u8, 1, 2, 90, 0xFF, 0xD9];

        assert!(asm.push_packet(&f1_p1).is_none());
        assert!(asm.push_packet(&f2_p1).is_none());
        let f1 = asm
            .push_packet(&f1_p2)
            .expect("frame 1 completes despite interleaved frame 2");
        assert_eq!(f1.data, vec![0xFF, 0xD8, 0x11, 0x22, 0xFF, 0xD9]);
        assert!((f1.angle_deg.unwrap() - 45.0).abs() < 0.01);

        let f2 = asm.push_packet(&f2_p2).expect("frame 2 also completes");
        assert_eq!(f2.data, vec![0xFF, 0xD8, 0xAA, 0xBB, 0xFF, 0xD9]);
        assert!((f2.angle_deg.unwrap() - 90.0).abs() < 0.01);
    }

    #[test]
    fn hf_battery_decoding_and_1_0_46_quirk() {
        let info_fw46 = BoardInfo {
            firmware: Some("1.0.46".into()),
            ..Default::default()
        };
        // status=0 (discharging), value=85% -> /0.85 = 100%
        let b = decode_hf_battery(85, Some(&info_fw46));
        assert_eq!(b.state, BatteryState::Discharging);
        assert_eq!(b.percent, 100);

        // status=2 (charging), value=3850 mV (0x0F0A), Note3 -> 50%
        let info_note3 = BoardInfo {
            model: Some("Note3".into()),
            ..Default::default()
        };
        let b2 = decode_hf_battery((2 << 16) | 0x0F0A, Some(&info_note3));
        assert_eq!(b2.state, BatteryState::Charging);
        assert_eq!(b2.percent, 50);
        assert_eq!(b2.voltage_mv, Some(3850));
    }

    #[test]
    fn sensor_packet_parsing() {
        let mut raw = [0u8; 34];
        raw[18..20].copy_from_slice(&275i16.to_be_bytes()); // s[9]
        raw[26..28].copy_from_slice(&10i16.to_be_bytes()); // s[13]
        raw[28..30].copy_from_slice(&20i16.to_be_bytes()); // s[14]
        raw[30..32].copy_from_slice(&30i16.to_be_bytes()); // s[15]
        raw[32..34].copy_from_slice(&40i16.to_be_bytes()); // s[16]

        let t = parse_sensor_packet(&raw).unwrap();
        assert_eq!(t.angle_deg, 275);
        assert_eq!(t.aux, [10, 20, 30]);
        assert_eq!(t.extra, 40);
    }

    #[test]
    fn yuv_byte_shift_detector_distinguishes_clean_vs_corrupted() {
        // Uniform neutral gray image -> not shifted
        let clean = vec![128u8; 64 * 64 * 3];
        assert!(!detect_yuv_byte_shift(&clean, 64, 64));

        // Alternating saturated magenta (255, 0, 255) and green (0, 255, 0) -> huge U/V variance,
        // strong positive U/V correlation, low Y variance relative to U+V
        let mut shifted = vec![0u8; 64 * 64 * 3];
        for y in 0..64 {
            for x in 0..64 {
                let i = (y * 64 + x) * 3;
                if (x + y) % 2 == 0 {
                    shifted[i] = 255;
                    shifted[i + 1] = 0;
                    shifted[i + 2] = 255;
                } else {
                    shifted[i] = 0;
                    shifted[i + 1] = 255;
                    shifted[i + 2] = 0;
                }
            }
        }
        assert!(detect_yuv_byte_shift(&shifted, 64, 64));
    }
}
