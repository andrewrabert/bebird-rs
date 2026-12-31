//! Protocol Family 1 — BlackBee / "ML" Native SDK (`libBBCameraLibs.so` v2.0.2).
//!
//! - Byte order: **Little-endian**
//! - Control: UDP port `50000` (`0x9999` 24-byte header + legacy `"SETCMD"`/`"RETCMD"` key poll)
//! - Video: Concurrent TCP port `7060` (`"BoundaryS"`..`"BoundaryE"`) & UDP port `8030` (`0x9999` 51B header)
//! - Gyroscope: 32-bit `gyro_raw` field in TCP/UDP video headers (`BlackBeeCamera::getDegree`)

use crate::error::{Error, Result};
use crate::protocol::{
    BatteryState, BatteryStatus, BoardInfo, JPEG_EOI, JPEG_SOI, RemoteKeyEvent, ToothCleanLeds,
    TweezerState, VideoCodec, VideoFrame, battery_percent_from_mv,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::f64::consts::PI;
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const ML_MAGIC: u16 = 0x9999;
pub const ML_CTRL_PORT: u16 = 50_000;
pub const ML_VIDEO_TCP_PORT: u16 = 7_060;
pub const ML_VIDEO_UDP_PORT: u16 = 8_030;
pub const ML_ANNOUNCE_PORT: u16 = 52_110;

pub const ML_BOUNDARY_START: &[u8; 9] = b"BoundaryS";
pub const ML_BOUNDARY_END: &[u8; 9] = b"BoundaryE";
pub const ML_TCP_HEADER_LEN: usize = 32;
pub const ML_TCP_MAX_FRAME_LEN: usize = 0x18_0000; // 1.5 MiB

pub const ML_UDP_VIDEO_HEADER_LEN: usize = 51;
pub const ML_UDP_DEFAULT_STRIDE: usize = 2900;
pub const ML_UDP_MAX_FRAME_LEN: usize = 1024 * 1024; // 1 MiB
pub const ML_UDP_MAX_CHUNKS: usize = 1024;
pub const ML_UDP_KEEPALIVE_MS: u64 = 601;

/// ML control command IDs on UDP port `50000`.
pub mod cmd {
    pub const VIDEO_UDP_START: u16 = 0x0001;
    pub const VIDEO_UDP_STOP: u16 = 0x0002;
    pub const VIDEO_UDP_DATA: u16 = 0x0003;

    pub const GET_REMOTE_VERSION: u16 = 0x1002;
    pub const SET_AP_PARAMS: u16 = 0x1010;
    pub const CLEAR_AP_PARAMS: u16 = 0x1011;
    pub const GET_CAMERA_PWM: u16 = 0x1015;
    pub const SET_CAMERA_PWM: u16 = 0x1016;
    pub const GET_REMOTE_BATTERY: u16 = 0x1017;
    pub const SET_DEVICE_POWER_OFF: u16 = 0x1019;
    pub const GET_SSID_LIST: u16 = 0x101A;
    pub const GET_TOOTH_CLEAN_LED: u16 = 0x101C;
    pub const SET_TOOTH_CLEAN_LED: u16 = 0x101D;
    pub const GET_WIFI_STATE: u16 = 0x1030;
    pub const UPDATE_FIRMWARE: u16 = 0x1051;
    pub const SET_UT_LEVEL: u16 = 0x1052;
    pub const GET_UT_LEVEL: u16 = 0x1053;
    pub const SET_TWEEZER_STATUS: u16 = 0x1054;
    pub const SET_AGING: u16 = 0x1058;
    pub const GET_AGING: u16 = 0x1059;
    pub const GET_BOARD_INFO: u16 = 0x1060;
    pub const SET_BOARD_INFO: u16 = 0x1061;
    pub const LEGACY_REMOTE_KEY: u16 = 0x0090;
}

/// 24-byte (`0x18`) little-endian ML UDP control header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MlCtrlHeader {
    pub cmd: u16,
    pub seq: u32,
    pub param: u32,
    pub payload_len: u32,
    pub extra0: u32,
    pub extra1: u32,
}

impl MlCtrlHeader {
    pub const SIZE: usize = 24;

    #[must_use]
    pub fn new(cmd: u16, seq: u32, param: u32, payload_len: u32) -> Self {
        Self {
            cmd,
            seq,
            param,
            payload_len,
            extra0: 0,
            extra1: 0,
        }
    }

    #[must_use]
    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut buf = [0u8; Self::SIZE];
        buf[0..2].copy_from_slice(&ML_MAGIC.to_le_bytes());
        buf[2..4].copy_from_slice(&self.cmd.to_le_bytes());
        buf[4..8].copy_from_slice(&self.seq.to_le_bytes());
        buf[8..12].copy_from_slice(&self.param.to_le_bytes());
        buf[12..16].copy_from_slice(&self.payload_len.to_le_bytes());
        buf[16..20].copy_from_slice(&self.extra0.to_le_bytes());
        buf[20..24].copy_from_slice(&self.extra1.to_le_bytes());
        buf
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        if buf.len() < Self::SIZE {
            return Err(Error::BadHeader);
        }
        let magic = u16::from_le_bytes([buf[0], buf[1]]);
        if magic != ML_MAGIC {
            return Err(Error::BadHeader);
        }
        Ok(Self {
            cmd: u16::from_le_bytes([buf[2], buf[3]]),
            seq: u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]),
            param: u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]),
            payload_len: u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]),
            extra0: u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]),
            extra1: u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]),
        })
    }
}

/// Computes the 8-bit XOR fold checksum used by ML `0x1060`/`0x1061` Board Info commands.
#[must_use]
pub fn board_info_checksum(payload: &[u8]) -> u8 {
    payload.iter().fold(0u8, |acc, &b| acc ^ b)
}

/// Deobfuscates an ML TCP (`7060`) video frame in place by inverting the single middle byte.
pub fn deobfuscate_tcp_frame(frame: &mut [u8]) {
    if !frame.is_empty() {
        let mid = frame.len() >> 1;
        frame[mid] ^= 0xFF;
    }
}

/// Exact port of `encode_index(uint32_t seed, uint32_t len)` from `libBBCameraLibs.so`.
#[must_use]
pub fn udp_encode_index(seed: u32, len: u32) -> usize {
    if len == 0 {
        return 0;
    }
    let odd_bonus = (!len) & 1;
    let idx = (((len ^ seed).wrapping_add(len).wrapping_add(odd_bonus)) ^ len) % len;
    idx as usize
}

/// Deobfuscates an ML UDP (`8030`) video frame in place when `is_plain == 0`.
pub fn deobfuscate_udp_frame(frame: &mut [u8], seed: u32) {
    if !frame.is_empty() {
        #[allow(clippy::cast_possible_truncation)]
        let idx = udp_encode_index(seed, frame.len() as u32);
        frame[idx] ^= 0xFF;
    }
}

/// Validates JPEG SOI (`FF D8`) and trims trailing padding after EOI (`FF D9`) within the
/// final 16 bytes, matching `decode_one_frame` in `libBBCameraLibs.so`.
pub fn validate_and_trim_mjpeg(frame: &mut Vec<u8>) -> Result<()> {
    if frame.len() < 4 || frame[0..2] != JPEG_SOI {
        return Err(Error::InvalidFrame("missing JPEG SOI (FF D8)"));
    }
    let scan_start = frame.len().saturating_sub(16);
    if let Some(rel) = frame[scan_start..].windows(2).rposition(|w| w == JPEG_EOI) {
        let new_len = scan_start + rel + 2;
        frame.truncate(new_len);
        Ok(())
    } else if frame[frame.len() - 2..] == JPEG_EOI {
        Ok(())
    } else {
        Err(Error::InvalidFrame("missing JPEG EOI (FF D9) in tail"))
    }
}

/// Stateful ML gyroscope decoder faithfully replicating `BlackBeeCamera::getDegree()`.
#[derive(Debug, Default, Clone)]
pub struct MlGyroDecoder {
    last_angle_rad: f64,
}

impl MlGyroDecoder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes a 32-bit `gyro_raw` field into radians, or `None` for sentinel/invalid words.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_lossless
    )]
    pub fn decode_radians(&mut self, raw: u32) -> Option<f32> {
        match raw >> 30 {
            3 => {
                let deg = (raw & 0x3FFF_FFFF) as f32 / 1000.0;
                Some(((deg as f64 / 180.0) * PI + 100.0) as f32)
            }
            2 => {
                let deg = (raw & 0x3FFF_FFFF) as f32 / 1000.0;
                Some(((deg as f64 / 180.0) * PI) as f32)
            }
            _ => {
                if raw == 0 || raw == 0x0001_0001 {
                    return None;
                }
                let x = (raw & 0x3FF).cast_signed();
                let y = ((raw >> 10) & 0x3FF).cast_signed();
                let z = ((raw >> 20) & 0x3FF).cast_signed();

                let x_mag = if x > 511 { 1024 - x } else { x } as f64;
                let y_mag = if y > 511 { 1024 - y } else { y } as f64;
                let z_mag = if (z & 0x200) != 0 { 1024 - z } else { z } as f64;

                if x_mag < 64.0 && y_mag < 64.0 {
                    return Some(self.last_angle_rad as f32);
                }

                let mut angle = y_mag.atan2(x_mag);
                if x >= 513 {
                    angle = PI - angle;
                }
                if y >= 513 {
                    angle = 2.0 * PI - angle;
                }

                let threshold = if z_mag < 25.0 { 0.04 } else { 0.009 };
                if (angle - self.last_angle_rad).abs() > threshold {
                    self.last_angle_rad = angle;
                }
                Some(self.last_angle_rad as f32)
            }
        }
    }

    /// Convenience helper returning degrees normalized to `0.0..360.0` (stripping the `+100.0` rad flag).
    #[must_use]
    pub fn decode_degrees(&mut self, raw: u32) -> Option<f32> {
        let mut rad = self.decode_radians(raw)?;
        if (raw >> 30) == 3 && rad >= 100.0 {
            rad -= 100.0;
        }
        let deg = (f64::from(rad) * 57.295_779_513_082_32).rem_euclid(360.0);
        #[allow(clippy::cast_possible_truncation)]
        Some(deg as f32)
    }
}

/// Battery spike smoothing filter mirroring `ConnectAndScanEntity.connectML()`.
#[derive(Debug, Default, Clone)]
pub struct MlBatterySmoother {
    last_mv: Option<i32>,
    samples: u32,
}

impl MlBatterySmoother {
    pub fn reset(&mut self) {
        self.last_mv = None;
        self.samples = 0;
    }

    #[must_use]
    pub fn filter_mv(&mut self, raw_mv: i32) -> i32 {
        self.samples = self.samples.saturating_add(1);
        match self.last_mv {
            Some(prev) if self.samples > 2 => {
                if raw_mv > prev {
                    prev
                } else {
                    let drop_mv = prev - raw_mv;
                    if (13..=23).contains(&drop_mv) {
                        prev
                    } else {
                        self.last_mv = Some(raw_mv);
                        raw_mv
                    }
                }
            }
            _ => {
                self.last_mv = Some(raw_mv);
                raw_mv
            }
        }
    }
}

/// Blocking UDP control client for Family 1 (ML) devices on port `50000`.
pub struct MlControlClient {
    target: SocketAddrV4,
    local_ip: Ipv4Addr,
    seq: AtomicU32,
    battery_smoother: MlBatterySmoother,
    last_key_press_cnt: i32,
}

impl MlControlClient {
    #[must_use]
    pub fn new(device_ip: Ipv4Addr, local_ip: Option<Ipv4Addr>) -> Self {
        Self::with_port(device_ip, ML_CTRL_PORT, local_ip)
    }

    #[must_use]
    pub fn with_port(device_ip: Ipv4Addr, port: u16, local_ip: Option<Ipv4Addr>) -> Self {
        Self {
            target: SocketAddrV4::new(device_ip, port),
            local_ip: local_ip.unwrap_or(Ipv4Addr::UNSPECIFIED),
            seq: AtomicU32::new(1),
            battery_smoother: MlBatterySmoother::default(),
            last_key_press_cnt: 1000,
        }
    }

    #[must_use]
    pub const fn device_ip(&self) -> Ipv4Addr {
        *self.target.ip()
    }

    fn next_seq(&self) -> u32 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    fn open_socket(&self, recv_timeout: Duration) -> Result<UdpSocket> {
        let sock = UdpSocket::bind(SocketAddrV4::new(self.local_ip, 0))?;
        sock.set_read_timeout(Some(recv_timeout))?;
        sock.set_write_timeout(Some(Duration::from_millis(100)))?;
        // Unconnected UDP socket (matching libBBCameraLibs.so sendto/recvfrom) so replies
        // from ephemeral camera ports are accepted.
        Ok(sock)
    }

    /// Sends a single ML control request and waits for a matching response.
    pub fn exchange(
        &self,
        cmd_id: u16,
        param: u32,
        payload: &[u8],
        timeout: Duration,
        retries: usize,
    ) -> Result<(MlCtrlHeader, Vec<u8>)> {
        let seq = self.next_seq();
        #[allow(clippy::cast_possible_truncation)]
        let hdr = MlCtrlHeader::new(cmd_id, seq, param, payload.len() as u32);
        let mut req = Vec::with_capacity(MlCtrlHeader::SIZE + payload.len());
        req.extend_from_slice(&hdr.encode());
        req.extend_from_slice(payload);

        let sock = self.open_socket(timeout)?;
        let mut rx = vec![0u8; 4096];

        for _ in 0..retries.max(1) {
            sock.send_to(&req, self.target)?;
            match sock.recv_from(&mut rx) {
                Ok((n, _)) if n >= MlCtrlHeader::SIZE => {
                    if let Ok(resp_hdr) = MlCtrlHeader::decode(&rx[..n])
                        && resp_hdr.cmd == cmd_id
                    {
                        let plen = (resp_hdr.payload_len as usize).min(n - MlCtrlHeader::SIZE);
                        let resp_payload =
                            rx[MlCtrlHeader::SIZE..MlCtrlHeader::SIZE + plen].to_vec();
                        return Ok((resp_hdr, resp_payload));
                    }
                }
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(Error::Timeout)
    }

    /// `0x1002`: Queries firmware version integer (`> 0 ? val : 0`).
    pub fn get_remote_version(&self) -> Result<i32> {
        let (hdr, _) = self.exchange(
            cmd::GET_REMOTE_VERSION,
            0,
            &[],
            Duration::from_millis(200),
            3,
        )?;
        #[allow(clippy::cast_possible_wrap)]
        let v = hdr.param as i32;
        Ok(v.max(0))
    }

    /// `0x1010`: Configures Wi-Fi AP/STA parameters (65-byte payload).
    pub fn set_ap_params(&self, mode: u8, ssid: &str, password: &str) -> Result<i32> {
        let mut payload = [0u8; 65];
        payload[0] = mode;
        let ssid_bytes = ssid.as_bytes();
        let ssid_len = ssid_bytes.len().min(31);
        payload[1..=ssid_len].copy_from_slice(&ssid_bytes[..ssid_len]);
        let pass_bytes = password.as_bytes();
        let pass_len = pass_bytes.len().min(31);
        payload[33..33 + pass_len].copy_from_slice(&pass_bytes[..pass_len]);
        let (hdr, _) = self.exchange(
            cmd::SET_AP_PARAMS,
            0,
            &payload,
            Duration::from_millis(200),
            3,
        )?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x1011`: Clears saved AP credentials.
    pub fn clear_ap_params(&self) -> Result<i32> {
        let (hdr, _) =
            self.exchange(cmd::CLEAR_AP_PARAMS, 0, &[], Duration::from_millis(200), 3)?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x1015`: Queries camera LED PWM brightness (`0..=100`).
    pub fn get_camera_pwm(&self) -> Result<i32> {
        let (hdr, _) = self.exchange(cmd::GET_CAMERA_PWM, 0, &[], Duration::from_millis(200), 3)?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x1016`: Sets camera LED PWM brightness (`0..=100`).
    pub fn set_camera_pwm(&self, pwm: u8) -> Result<i32> {
        let (hdr, _) = self.exchange(
            cmd::SET_CAMERA_PWM,
            u32::from(pwm.min(100)),
            &[],
            Duration::from_millis(200),
            3,
        )?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x1017`: Queries battery voltage, charging bit, and secondary telemetry (`GetRemoteBattery2`).
    pub fn get_battery(&mut self, model: Option<&str>) -> Result<BatteryStatus> {
        let (hdr, _) = self.exchange(
            cmd::GET_REMOTE_BATTERY,
            0,
            &[],
            Duration::from_millis(200),
            3,
        )?;
        let charging = ((hdr.param >> 16) & 1) != 0;
        let raw_mv = (hdr.param & 0xFFFF) as u16;
        let secondary_pct = if (hdr.extra0 & 0x1_0000) != 0 {
            Some((hdr.extra0 & 0xFFFF).min(100) as u8)
        } else {
            None
        };

        let (state, percent) = if charging {
            self.battery_smoother.reset();
            let pct =
                secondary_pct.unwrap_or_else(|| battery_percent_from_mv(i32::from(raw_mv), model));
            (BatteryState::Charging, pct)
        } else if let Some(pct) = secondary_pct {
            (BatteryState::Discharging, pct)
        } else {
            let smoothed_mv = self.battery_smoother.filter_mv(i32::from(raw_mv));
            (
                BatteryState::Discharging,
                battery_percent_from_mv(smoothed_mv, model),
            )
        };

        #[allow(clippy::cast_possible_wrap)]
        Ok(BatteryStatus {
            state,
            percent,
            voltage_mv: Some(raw_mv),
            raw: hdr.param as i32,
        })
    }

    /// `0x1019`: Powers off the device.
    pub fn power_off(&self) -> Result<i32> {
        let (hdr, _) = self.exchange(
            cmd::SET_DEVICE_POWER_OFF,
            0,
            &[],
            Duration::from_millis(200),
            3,
        )?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x101A`: Scans or retrieves nearby Wi-Fi SSIDs (`arg = 0` performs scan, 6 s timeout).
    pub fn get_ssid_list(&self, arg: u32) -> Result<String> {
        let retries = if arg == 0 { 3 } else { 1 };
        let (_, payload) = self.exchange(
            cmd::GET_SSID_LIST,
            arg,
            &[],
            Duration::from_millis(6000),
            retries,
        )?;
        Ok(String::from_utf8_lossy(&payload)
            .trim_end_matches('\0')
            .to_string())
    }

    /// `0x101C`: Reads 4-channel tooth-cleaner LED status.
    pub fn get_tooth_clean_led(&self) -> Result<ToothCleanLeds> {
        let (hdr, _) = self.exchange(
            cmd::GET_TOOTH_CLEAN_LED,
            0,
            &[],
            Duration::from_millis(200),
            3,
        )?;
        Ok(ToothCleanLeds::unpack(hdr.param))
    }

    /// `0x101D`: Sets 4-channel tooth-cleaner LEDs.
    pub fn set_tooth_clean_led(&self, leds: ToothCleanLeds) -> Result<i32> {
        let (hdr, _) = self.exchange(
            cmd::SET_TOOTH_CLEAN_LED,
            leds.pack(),
            &[],
            Duration::from_millis(200),
            3,
        )?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x1030`: Queries Wi-Fi connection state string (1200 ms timeout).
    pub fn get_wifi_state(&self) -> Result<String> {
        let (_, payload) =
            self.exchange(cmd::GET_WIFI_STATE, 0, &[], Duration::from_millis(1200), 3)?;
        Ok(String::from_utf8_lossy(&payload)
            .trim_end_matches('\0')
            .to_string())
    }

    /// `0x1051`: Triggers firmware OTA update (`url://<ip>/<path>`). Retries up to 10× if busy (`2`).
    pub fn send_update_firmware(&self, server_ip: Ipv4Addr, port: u16, path: &str) -> Result<i32> {
        let mut payload = [0u8; 134];
        let ip_bytes = server_ip.octets();
        payload[0..4].copy_from_slice(&ip_bytes);
        payload[4..6].copy_from_slice(&port.to_le_bytes());
        let clean_path = path.trim_start_matches('/');
        let url = format!("url://{server_ip}/{clean_path}");
        let url_bytes = url.as_bytes();
        let copy_len = url_bytes.len().min(127);
        payload[6..6 + copy_len].copy_from_slice(&url_bytes[..copy_len]);

        for _ in 0..10 {
            let (hdr, _) = self.exchange(
                cmd::UPDATE_FIRMWARE,
                0,
                &payload,
                Duration::from_millis(800),
                1,
            )?;
            match hdr.param {
                1 => return Ok(1),
                2 => std::thread::sleep(Duration::from_millis(500)),
                #[allow(clippy::cast_possible_wrap)]
                other => return Ok(other as i32),
            }
        }
        Err(Error::Timeout)
    }

    /// `0x1052`: Sets ultrasonic tooth-cleaner power level.
    pub fn set_ut_level(&self, level: u32) -> Result<i32> {
        let (hdr, _) =
            self.exchange(cmd::SET_UT_LEVEL, level, &[], Duration::from_millis(200), 3)?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x1053`: Reads ultrasonic tooth-cleaner power level.
    pub fn get_ut_level(&self) -> Result<i32> {
        let (hdr, _) = self.exchange(cmd::GET_UT_LEVEL, 0, &[], Duration::from_millis(200), 3)?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x1054`: Opens (`1`) or closes (`2`) tweezers.
    pub fn set_tweezer_status(&self, state: TweezerState) -> Result<i32> {
        let (hdr, _) = self.exchange(
            cmd::SET_TWEEZER_STATUS,
            state as u32,
            &[],
            Duration::from_millis(200),
            3,
        )?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x1058`: Enables (`0xFF`) or disables (`0x00`) factory aging mode.
    pub fn set_aging(&self, enable: bool) -> Result<i32> {
        let param = if enable { 0xFF } else { 0x00 };
        let (hdr, _) = self.exchange(cmd::SET_AGING, param, &[], Duration::from_millis(200), 3)?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x1059`: Reads factory aging mode state.
    pub fn get_aging(&self) -> Result<i32> {
        let (hdr, _) = self.exchange(cmd::GET_AGING, 0, &[], Duration::from_millis(200), 3)?;
        #[allow(clippy::cast_possible_wrap)]
        Ok(hdr.param as i32)
    }

    /// `0x1060`: Fetches and checksum-verifies Board Info JSON.
    pub fn get_board_info(&self) -> Result<BoardInfo> {
        let (hdr, payload) =
            self.exchange(cmd::GET_BOARD_INFO, 0, &[], Duration::from_millis(200), 3)?;
        if payload.is_empty() || payload.len() > 1024 {
            return Err(Error::InvalidResponse(format!(
                "invalid board info length: {}",
                payload.len()
            )));
        }
        let expected = (hdr.param & 0xFF) as u8;
        let actual = board_info_checksum(&payload);
        if expected != actual {
            return Err(Error::ChecksumMismatch { expected, actual });
        }
        let raw = String::from_utf8_lossy(&payload);
        BoardInfo::parse_lenient(&raw)
    }

    /// `0x1061`: Writes Board Info JSON (1..=1024 bytes) with XOR checksum.
    pub fn set_board_info(&self, json: &str) -> Result<bool> {
        let bytes = json.as_bytes();
        if bytes.is_empty() || bytes.len() > 1024 {
            return Err(Error::PayloadTooLarge {
                len: bytes.len(),
                max: 1024,
            });
        }
        let csum = u32::from(board_info_checksum(bytes));
        let (hdr, _) = self.exchange(
            cmd::SET_BOARD_INFO,
            csum,
            bytes,
            Duration::from_millis(200),
            3,
        )?;
        Ok(hdr.param > 0)
    }

    /// Legacy `"SETCMD"`/`"RETCMD"` (`0x0090`) physical button poll on UDP `50000`.
    /// Returns `Ok(Some(event))` only when `press_cnt` changes from the previous poll.
    pub fn poll_remote_key(&mut self) -> Result<Option<RemoteKeyEvent>> {
        let seq = self.next_seq();
        let mut req = [0u8; 18];
        req[0..6].copy_from_slice(b"SETCMD");
        req[6..10].copy_from_slice(&seq.to_le_bytes());
        req[10..12].copy_from_slice(&cmd::LEGACY_REMOTE_KEY.to_le_bytes());
        req[12..14].copy_from_slice(&4u16.to_le_bytes());

        let sock = self.open_socket(Duration::from_millis(200))?;
        let mut rx = [0u8; 64];
        sock.send_to(&req, self.target)?;
        let n = match sock.recv_from(&mut rx) {
            Ok((n, _)) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        if n < 19 || &rx[0..6] != b"RETCMD" {
            return Ok(None);
        }
        let resp_cmd = u16::from_le_bytes([rx[10], rx[11]]);
        if resp_cmd != cmd::LEGACY_REMOTE_KEY {
            return Ok(None);
        }
        let key_val = rx[15];
        let press_cnt = rx[18];
        if i32::from(press_cnt) == self.last_key_press_cnt {
            Ok(None)
        } else {
            self.last_key_press_cnt = i32::from(press_cnt);
            Ok(Some(RemoteKeyEvent {
                key_val,
                press_count: press_cnt,
            }))
        }
    }
}

/// Parses a single `"BoundaryS"` .. `"BoundaryE"` ML TCP (`7060`) frame block (excluding delimiters).
pub fn parse_tcp_frame_block(block: &[u8], gyro: &mut MlGyroDecoder) -> Result<Option<VideoFrame>> {
    if block.len() < ML_TCP_HEADER_LEN {
        return Err(Error::InvalidFrame(
            "ML TCP block shorter than 32-byte header",
        ));
    }
    let frame_type = block[1];
    if frame_type != 0 {
        return Ok(None); // audio/other or invalid
    }
    let raw_fmt = block[2];
    let video_format = if raw_fmt == 0 { 1 } else { raw_fmt };
    let payload_len = u32::from_le_bytes([block[4], block[5], block[6], block[7]]) as usize;
    if payload_len == 0 || payload_len != block.len() - ML_TCP_HEADER_LEN {
        return Err(Error::InvalidFrame("ML TCP payload_len mismatch"));
    }
    let frame_seq = u32::from_le_bytes([block[12], block[13], block[14], block[15]]);
    let gyro_raw = u32::from_le_bytes([block[20], block[21], block[22], block[23]]);
    let width = u32::from_le_bytes([block[24], block[25], block[26], block[27]]);
    let height = u32::from_le_bytes([block[28], block[29], block[30], block[31]]);

    let mut payload = block[ML_TCP_HEADER_LEN..].to_vec();
    deobfuscate_tcp_frame(&mut payload);

    let codec = if video_format == 3 {
        VideoCodec::H264
    } else {
        validate_and_trim_mjpeg(&mut payload)?;
        VideoCodec::Mjpeg
    };

    Ok(Some(VideoFrame {
        seq: frame_seq,
        codec,
        width: (width > 0).then_some(width),
        height: (height > 0).then_some(height),
        angle_deg: gyro.decode_degrees(gyro_raw),
        data: payload,
    }))
}

/// Runs the ML TCP (`7060`) video stream loop until `stop` is set.
pub fn run_tcp_video_loop(
    device_ip: Ipv4Addr,
    port: u16,
    stop: &Arc<AtomicBool>,
    on_frame: impl FnMut(VideoFrame),
) {
    let mut on_frame = on_frame;
    let mut gyro = MlGyroDecoder::new();
    let addr = SocketAddr::V4(SocketAddrV4::new(device_ip, port));

    while !stop.load(Ordering::Relaxed) {
        let Ok(stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(3)) else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let sock = Socket::from(stream);
        let _ = sock.set_recv_buffer_size(0x19000);
        let _ = sock.set_send_buffer_size(0x19000);
        let mut stream = TcpStream::from(sock);

        let mut acc = Vec::with_capacity(65536);
        let mut tmp = [0u8; 16384];

        while !stop.load(Ordering::Relaxed) {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    acc.extend_from_slice(&tmp[..n]);
                    if acc.len() > ML_TCP_MAX_FRAME_LEN {
                        acc.clear();
                        continue;
                    }
                    loop {
                        let Some(s_pos) = find_subslice(&acc, ML_BOUNDARY_START) else {
                            // Keep last 8 bytes in case BoundaryS spans chunks
                            if acc.len() > 8 {
                                let drain = acc.len() - 8;
                                acc.drain(..drain);
                            }
                            break;
                        };
                        let after_start = s_pos + ML_BOUNDARY_START.len();
                        let Some(rel_end) = find_subslice(&acc[after_start..], ML_BOUNDARY_END)
                        else {
                            if s_pos > 0 {
                                acc.drain(..s_pos);
                            }
                            break;
                        };
                        let e_pos = after_start + rel_end;
                        if let Ok(Some(frame)) =
                            parse_tcp_frame_block(&acc[after_start..e_pos], &mut gyro)
                        {
                            on_frame(frame);
                        }
                        acc.drain(..e_pos + ML_BOUNDARY_END.len());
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

/// Double-buffered ML UDP (`8030`) frame reassembler with dynamic MTU stride adaptation.
pub struct MlUdpAssembler {
    stride: usize,
    pending_stride: Option<usize>,
    pending_stride_count: u8,
    slots: [MlUdpSlot; 2],
    next_slot: usize,
    gyro: MlGyroDecoder,
}

struct MlUdpSlot {
    active: bool,
    frame_seq: u32,
    total_size: usize,
    pkt_total: usize,
    video_format: u8,
    is_plain: u32,
    encode_seed: u32,
    gyro_raw: u32,
    received_count: usize,
    bitmap: [bool; ML_UDP_MAX_CHUNKS],
    buf: Vec<u8>,
}

impl Default for MlUdpSlot {
    fn default() -> Self {
        Self {
            active: false,
            frame_seq: 0,
            total_size: 0,
            pkt_total: 0,
            video_format: 1,
            is_plain: 0,
            encode_seed: 0,
            gyro_raw: 0,
            received_count: 0,
            bitmap: [false; ML_UDP_MAX_CHUNKS],
            buf: Vec::new(),
        }
    }
}

impl MlUdpSlot {
    #[allow(clippy::too_many_arguments)]
    fn reset(
        &mut self,
        frame_seq: u32,
        total_size: usize,
        pkt_total: usize,
        video_format: u8,
        is_plain: u32,
        encode_seed: u32,
        gyro_raw: u32,
    ) {
        self.active = true;
        self.frame_seq = frame_seq;
        self.total_size = total_size;
        self.pkt_total = pkt_total;
        self.video_format = video_format;
        self.is_plain = is_plain;
        self.encode_seed = encode_seed;
        self.gyro_raw = gyro_raw;
        self.received_count = 0;
        self.bitmap[..pkt_total].fill(false);
        if self.buf.len() < total_size {
            self.buf.resize(total_size, 0);
        }
    }
}

impl Default for MlUdpAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl MlUdpAssembler {
    #[must_use]
    pub fn new() -> Self {
        Self {
            stride: ML_UDP_DEFAULT_STRIDE,
            pending_stride: None,
            pending_stride_count: 0,
            slots: [MlUdpSlot::default(), MlUdpSlot::default()],
            next_slot: 0,
            gyro: MlGyroDecoder::new(),
        }
    }

    #[must_use]
    pub const fn current_stride(&self) -> usize {
        self.stride
    }

    /// Feeds one ML UDP (`8030`) datagram. Returns `Some(VideoFrame)` when a frame completes.
    pub fn push_packet(&mut self, pkt: &[u8]) -> Option<VideoFrame> {
        if pkt.len() < ML_UDP_VIDEO_HEADER_LEN {
            return None;
        }
        let magic = u16::from_le_bytes([pkt[0], pkt[1]]);
        let pkt_type = u16::from_le_bytes([pkt[2], pkt[3]]);
        if magic != ML_MAGIC || pkt_type != cmd::VIDEO_UDP_DATA {
            return None;
        }

        // Dynamic MTU stride adaptation (1439 -> 1388, 1441 -> 1390, 2951 -> 2900)
        if matches!(pkt.len(), 0x59F | 0x5A1 | 0xB87) {
            let candidate = pkt.len() - ML_UDP_VIDEO_HEADER_LEN;
            if candidate == self.stride {
                self.pending_stride = None;
                self.pending_stride_count = 0;
            } else if self.pending_stride == Some(candidate) {
                self.pending_stride_count = self.pending_stride_count.saturating_add(1);
                if self.pending_stride_count > 2 {
                    self.stride = candidate;
                    self.pending_stride = None;
                    self.pending_stride_count = 0;
                }
            } else {
                self.pending_stride = Some(candidate);
                self.pending_stride_count = 1;
            }
        }

        let gyro_raw = u32::from_le_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
        let is_plain = u32::from_le_bytes([pkt[16], pkt[17], pkt[18], pkt[19]]);
        let video_format = pkt[24];
        let frame_seq = u32::from_le_bytes([pkt[25], pkt[26], pkt[27], pkt[28]]);
        let frame_total_size = u32::from_le_bytes([pkt[29], pkt[30], pkt[31], pkt[32]]) as usize;
        let pkt_idx = u16::from_le_bytes([pkt[33], pkt[34]]) as usize; // 1-based
        let pkt_total = u16::from_le_bytes([pkt[35], pkt[36]]) as usize;
        let chunk_len = u16::from_le_bytes([pkt[37], pkt[38]]) as usize;
        let encode_seed = u32::from_le_bytes([pkt[47], pkt[48], pkt[49], pkt[50]]);

        if pkt_idx == 0
            || pkt_total == 0
            || pkt_idx > pkt_total
            || pkt_total > ML_UDP_MAX_CHUNKS
            || frame_total_size == 0
            || frame_total_size > ML_UDP_MAX_FRAME_LEN
            || ML_UDP_VIDEO_HEADER_LEN + chunk_len > pkt.len()
        {
            return None;
        }

        let slot_idx = if let Some(idx) = self
            .slots
            .iter()
            .position(|s| s.active && s.frame_seq == frame_seq)
        {
            idx
        } else {
            let idx = self.next_slot;
            self.next_slot ^= 1;
            self.slots[idx].reset(
                frame_seq,
                frame_total_size,
                pkt_total,
                video_format,
                is_plain,
                encode_seed,
                gyro_raw,
            );
            idx
        };

        let slot = &mut self.slots[slot_idx];
        let offset = (pkt_idx - 1) * self.stride;
        if offset + chunk_len > slot.buf.len() {
            slot.buf.resize(offset + chunk_len, 0);
        }
        slot.buf[offset..offset + chunk_len]
            .copy_from_slice(&pkt[ML_UDP_VIDEO_HEADER_LEN..ML_UDP_VIDEO_HEADER_LEN + chunk_len]);

        if !slot.bitmap[pkt_idx - 1] {
            slot.bitmap[pkt_idx - 1] = true;
            slot.received_count += 1;
        }

        if slot.received_count < slot.pkt_total {
            return None;
        }

        slot.active = false;
        let mut data = slot.buf[..slot.total_size].to_vec();
        if slot.is_plain == 0 {
            deobfuscate_udp_frame(&mut data, slot.encode_seed);
        }
        let codec = if slot.video_format == 3 {
            VideoCodec::H264
        } else {
            if validate_and_trim_mjpeg(&mut data).is_err() {
                return None;
            }
            VideoCodec::Mjpeg
        };
        let angle_deg = self.gyro.decode_degrees(slot.gyro_raw);

        Some(VideoFrame {
            seq: slot.frame_seq,
            codec,
            width: None,
            height: None,
            angle_deg,
            data,
        })
    }
}

/// Builds the 24-byte ML UDP (`8030`) start/keepalive (`0x0001`) or stop (`0x0002`) packet.
#[must_use]
pub fn build_udp_stream_ctrl_packet(cmd_id: u16) -> [u8; 24] {
    MlCtrlHeader::new(cmd_id, 0, 0, 0).encode()
}

/// Runs the ML UDP (`8030`) video stream loop with 601 ms keepalive until `stop` is set.
pub fn run_udp_video_loop(
    device_ip: Ipv4Addr,
    port: u16,
    local_ip: Option<Ipv4Addr>,
    stop: &Arc<AtomicBool>,
    on_frame: impl FnMut(VideoFrame),
) {
    let mut on_frame = on_frame;
    let bind_ip = local_ip.unwrap_or(Ipv4Addr::UNSPECIFIED);
    let target = SocketAddrV4::new(device_ip, port);
    let Ok(sock2) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else {
        return;
    };
    let _ = sock2.set_recv_buffer_size(512 * 1024);
    #[cfg(not(target_os = "windows"))]
    let _ = sock2.set_tos_v4(0x10); // IPTOS_LOWDELAY
    let _ = sock2.set_read_timeout(Some(Duration::from_millis(200)));
    if sock2.bind(&SocketAddrV4::new(bind_ip, 0).into()).is_err() {
        return;
    }
    let sock = UdpSocket::from(sock2);

    let start_pkt = build_udp_stream_ctrl_packet(cmd::VIDEO_UDP_START);
    let stop_pkt = build_udp_stream_ctrl_packet(cmd::VIDEO_UDP_STOP);

    let _ = sock.send_to(&start_pkt, target);
    let mut last_keepalive = Instant::now();
    let mut assembler = MlUdpAssembler::new();
    let mut rx = [0u8; 0xC00];

    while !stop.load(Ordering::Relaxed) {
        if last_keepalive.elapsed() >= Duration::from_millis(ML_UDP_KEEPALIVE_MS) {
            let _ = sock.send_to(&start_pkt, target);
            last_keepalive = Instant::now();
        }
        match sock.recv_from(&mut rx) {
            Ok((n, _)) => {
                if let Some(frame) = assembler.push_packet(&rx[..n]) {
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
    let _ = sock.send_to(&stop_pkt, target);
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_header_roundtrip() {
        let h = MlCtrlHeader {
            cmd: cmd::GET_REMOTE_BATTERY,
            seq: 42,
            param: 0x0001_0F3C,
            payload_len: 12,
            extra0: 0x0001_0055,
            extra1: 0,
        };
        let enc = h.encode();
        assert_eq!(&enc[0..2], &[0x99, 0x99]);
        assert_eq!(MlCtrlHeader::decode(&enc).unwrap(), h);
    }

    #[test]
    fn udp_encode_index_bounds_and_idempotency() {
        for len in [1usize, 2, 17, 1024, 24_575, 24_576] {
            for seed in [0u32, 1, 0x1234_5678, 0xDEAD_BEEF, u32::MAX] {
                let idx = udp_encode_index(seed, u32::try_from(len).unwrap());
                assert!(idx < len);
                let orig = vec![0xAAu8; len];
                let mut buf = orig.clone();
                deobfuscate_udp_frame(&mut buf, seed);
                assert_ne!(buf, orig);
                deobfuscate_udp_frame(&mut buf, seed);
                assert_eq!(buf, orig);
            }
        }
    }

    #[test]
    fn gyro_decoder_modes_and_sentinels() {
        let mut g = MlGyroDecoder::new();
        assert_eq!(g.decode_radians(0), None);
        assert_eq!(g.decode_radians(0x0001_0001), None);

        // Mode 0b10: 90.000 degrees (0x15F90) -> PI/2 rad
        let raw_90 = (2u32 << 30) | 0x0001_5F90;
        let deg = g.decode_degrees(raw_90).unwrap();
        assert!((deg - 90.0).abs() < 0.01);

        // Mode 0b11: 180.000 degrees (0x2BF20) (+100 rad flag stripped in decode_degrees)
        let raw_180 = (3u32 << 30) | 0x0002_BF20;
        let rad = g.decode_radians(raw_180).unwrap();
        assert!((f64::from(rad) - (PI + 100.0)).abs() < 0.01);
        let deg = g.decode_degrees(raw_180).unwrap();
        assert!((deg - 180.0).abs() < 0.01);

        // Mode 0b00: XYZ accelerometer (x=200=0xC8, y=200=0xC8, z=100=0x64 -> 45 deg)
        let raw_xyz = (0x64u32 << 20) | (0xC8u32 << 10) | 0xC8u32;
        let deg = g.decode_degrees(raw_xyz).unwrap();
        assert!((deg - 45.0).abs() < 0.5);
    }

    #[test]
    fn board_info_xor_checksum() {
        let json = br#"{"model":"M9","firmware":"1.0"}"#;
        assert_eq!(
            board_info_checksum(json),
            json.iter().fold(0u8, |a, &b| a ^ b)
        );
    }

    #[test]
    fn tcp_frame_parse_and_trim() {
        let mut jpeg = vec![0xFF, 0xD8, 0x11, 0x22, 0x33, 0x44, 0xFF, 0xD9, 0x00, 0x00];
        let mut obf = jpeg.clone();
        deobfuscate_tcp_frame(&mut obf);

        let mut block = vec![0u8; ML_TCP_HEADER_LEN + obf.len()];
        block[1] = 0; // video
        block[2] = 0; // coerced to 1 (MJPEG)
        block[4..8].copy_from_slice(&u32::try_from(obf.len()).unwrap().to_le_bytes());
        block[12..16].copy_from_slice(&7u32.to_le_bytes());
        block[20..24].copy_from_slice(&((2u32 << 30) | 0xAFC8).to_le_bytes());
        block[24..28].copy_from_slice(&640u32.to_le_bytes());
        block[28..32].copy_from_slice(&480u32.to_le_bytes());
        block[ML_TCP_HEADER_LEN..].copy_from_slice(&obf);

        let mut gyro = MlGyroDecoder::new();
        let frame = parse_tcp_frame_block(&block, &mut gyro).unwrap().unwrap();
        jpeg.truncate(8); // trimmed trailing 00 00
        assert_eq!(frame.data, jpeg);
        assert_eq!(frame.width, Some(640));
        assert_eq!(frame.height, Some(480));
        assert!((frame.angle_deg.unwrap() - 45.0).abs() < 0.05);
    }
}
