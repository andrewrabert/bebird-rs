//! In-process loopback mock Bebird camera simulator supporting both HF and ML protocols.
//!
//! Used by both integration tests and the app's built-in "Demo / Mock Camera" mode so every
//! protocol feature (live MJPEG streaming, gyro rotation, brightness, tweezers, LEDs, battery,
//! board info JSON, W30 telemetry) can be exercised without physical hardware.

use crate::protocol::hf::{self, HF_HEADER_LEN};
use crate::protocol::ml::{
    self, ML_TCP_HEADER_LEN, ML_UDP_VIDEO_HEADER_LEN, MlCtrlHeader, board_info_checksum,
    deobfuscate_udp_frame,
};
use crate::protocol::{BoardInfo, ProtocolFamily, ToothCleanLeds, TweezerState};
use image::{ImageBuffer, Rgb};
use std::io::Cursor;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Running mock camera handle; stops cleanly on `Drop`.
pub struct MockCamera {
    pub family: ProtocolFamily,
    pub ip: Ipv4Addr,
    pub ctrl_port: u16,
    pub video_port: u16,
    pub sensor_port: Option<u16>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

struct MockState {
    brightness: u8,
    tweezer: TweezerState,
    led_on: bool,
    effect: u8,
    motor_speed: u8,
    disinf: bool,
    magneto: bool,
    ut_level: u32,
    aging: bool,
    tooth_leds: ToothCleanLeds,
    w30_mode: u8,
    w30_power: u8,
    board_info: BoardInfo,
}

impl Default for MockState {
    fn default() -> Self {
        Self {
            brightness: 75,
            tweezer: TweezerState::Closed,
            led_on: true,
            effect: 0,
            motor_speed: 0,
            disinf: false,
            magneto: false,
            ut_level: 1,
            aging: false,
            tooth_leds: ToothCleanLeds {
                camera: 80,
                blue: 0,
                white: 50,
                warm_blue: 0,
            },
            w30_mode: 1,
            w30_power: 2,
            board_info: BoardInfo {
                soc: Some("BK7252N".into()),
                firmware: Some("4.0.24".into()),
                model: Some("Note5".into()),
                nickname: Some("Note5 Simulator".into()),
                uuid: Some("SIM-0001-BEBIRD".into()),
                cam_chipid: Some("GC0308".into()),
                cam_brightness: Some(75),
                float_angle: Some(true),
                rotate_angle: Some(0),
                video_hdq: Some(true),
                wifi_5g: Some(false),
                wifi_channel: Some(crate::protocol::WifiChannel::Single(6)),
                wifi_power: Some(vec![17, 15, 14, 6]),
                ..Default::default()
            },
        }
    }
}

impl MockCamera {
    /// Starts an HF mock camera on ephemeral loopback ports (for tests) or standard ports if `use_default_ports`.
    pub fn start_hf(use_default_ports: bool) -> std::io::Result<Self> {
        let ip = Ipv4Addr::LOCALHOST;
        let ctrl_sock = UdpSocket::bind(SocketAddrV4::new(
            ip,
            if use_default_ports {
                hf::HF_CTRL_PORT
            } else {
                0
            },
        ))?;
        let video_sock = UdpSocket::bind(SocketAddrV4::new(
            ip,
            if use_default_ports {
                hf::HF_VIDEO_UDP_PORT
            } else {
                0
            },
        ))?;
        let sensor_sock = UdpSocket::bind(SocketAddrV4::new(
            ip,
            if use_default_ports {
                hf::HF_SENSOR_PORT
            } else {
                0
            },
        ))?;

        let ctrl_port = ctrl_sock.local_addr()?.port();
        let video_port = video_sock.local_addr()?.port();
        let sensor_port = sensor_sock.local_addr()?.port();

        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(MockState::default()));
        let mut threads = Vec::new();

        // Control thread (UDP 58090)
        {
            let stop = Arc::clone(&stop);
            let state = Arc::clone(&state);
            let _ = ctrl_sock.set_read_timeout(Some(Duration::from_millis(100)));
            threads.push(std::thread::spawn(move || {
                let mut buf = [0u8; 2048];
                while !stop.load(Ordering::Relaxed) {
                    let Ok((n, src)) = ctrl_sock.recv_from(&mut buf) else {
                        continue;
                    };
                    if n < 2 || buf[0] != 0x66 {
                        continue;
                    }
                    let mut st = state.lock().unwrap();
                    match buf[1] {
                        0x39 if n >= 4 && buf[2] == 0x01 && buf[3] == 0x01 => {
                            if let Ok(json) = serde_json::to_vec(&st.board_info) {
                                let _ = ctrl_sock.send_to(&json, src);
                            }
                        }
                        0x39 if n >= 5 && buf[2] == 0x01 && buf[3] == 0x02 => {
                            let s = String::from_utf8_lossy(&buf[4..n]);
                            if let Ok(patch) = serde_json::from_str::<serde_json::Value>(
                                s.trim_matches(|c: char| c == '\0' || c.is_whitespace()),
                            ) && let Ok(mut cur) = serde_json::to_value(&st.board_info)
                                && let (Some(co), Some(po)) =
                                    (cur.as_object_mut(), patch.as_object())
                            {
                                for (k, v) in po {
                                    co.insert(k.clone(), v.clone());
                                }
                                if let Ok(updated) = serde_json::from_value(cur) {
                                    st.board_info = updated;
                                }
                            }
                            let _ = ctrl_sock.send_to(&[0x01], src);
                        }
                        0x39 if n >= 3 && buf[2] == 0x02 => {
                            let _ = ctrl_sock.send_to(b"HomeWiFi,-42\nBebirdLab,-58\0", src);
                        }
                        0x39 if n >= 3 && buf[2] == 0x05 => {
                            let _ = ctrl_sock.send_to(b"Bebird-Sim-STA\0", src);
                        }
                        0x39 if n >= 3 && buf[2] == 0x06 => {
                            let _ = ctrl_sock.send_to(b"bebird-Note5-SIM\0", src);
                        }
                        0x3A => {
                            // status=0 (discharging), 87%
                            let word: i32 = 87;
                            let _ = ctrl_sock.send_to(&word.to_be_bytes(), src);
                        }
                        0x3B if n >= 3 => st.effect = buf[2],
                        0x3C if n >= 3 => {
                            let val = i8::from_ne_bytes([buf[2]]);
                            if val == -2 {
                                let _ = ctrl_sock.send_to(&[st.brightness], src);
                            } else if val >= 0 {
                                #[allow(clippy::cast_sign_loss)]
                                {
                                    st.brightness = (val as u8).min(100);
                                    st.board_info.cam_brightness = Some(i32::from(st.brightness));
                                }
                            }
                        }
                        0x3F if n >= 4 => st.led_on = buf[3] != 0,
                        0x40 if n >= 3 => {
                            let action = i8::from_ne_bytes([buf[2]]);
                            if let Some(ts) = TweezerState::from_wire(action) {
                                st.tweezer = ts;
                            }
                            let _ = ctrl_sock.send_to(&[st.tweezer as u8], src);
                        }
                        0x41 if n >= 3 => {
                            let _ = ctrl_sock.send_to(&[buf[2]], src);
                        }
                        0x45 if n >= 3 => st.motor_speed = buf[2],
                        0x46 => {
                            let _ = ctrl_sock.send_to(b"EBRUSH_OK\0", src);
                        }
                        0x55 if n >= 3 => st.disinf = buf[2] != 0,
                        0x56 if n >= 3 => st.magneto = buf[2] != 0,
                        0x72 if n >= 4 => match buf[2] {
                            0xAA => st.w30_mode = buf[3],
                            0xA3 => st.w30_power = buf[3],
                            _ => {}
                        },
                        0x73 => {
                            let mut info = [0u8; 16];
                            info[0] = st.w30_mode;
                            info[1] = st.w30_power;
                            info[2] = st.brightness;
                            info[3] = st.tweezer as u8;
                            let _ = ctrl_sock.send_to(&info, src);
                        }
                        _ => {}
                    }
                }
            }));
        }

        // Video thread (UDP 58080)
        {
            let stop = Arc::clone(&stop);
            let state = Arc::clone(&state);
            let _ = video_sock.set_read_timeout(Some(Duration::from_millis(33)));
            threads.push(std::thread::spawn(move || {
                let mut client: Option<SocketAddr> = None;
                let mut buf = [0u8; 64];
                let mut frame_id = 0u8;
                let started = Instant::now();
                let mut next_frame = Instant::now();

                while !stop.load(Ordering::Relaxed) {
                    if let Ok((n, src)) = video_sock.recv_from(&mut buf)
                        && n >= 2
                    {
                        if buf[..2] == hf::cmd::START_VIDEO {
                            client = Some(src);
                        } else if buf[..2] == hf::cmd::STOP_VIDEO {
                            client = None;
                        }
                    }

                    if let Some(dest) = client
                        && Instant::now() >= next_frame
                    {
                        next_frame = Instant::now() + Duration::from_millis(45);
                        let t = started.elapsed().as_secs_f32();
                        let angle_deg = (t * 25.0).rem_euclid(360.0);
                        let (brightness, tweezer, led_on, effect) = {
                            let st = state.lock().unwrap();
                            (st.brightness, st.tweezer, st.led_on, st.effect)
                        };
                        let jpeg = render_synthetic_otoscope_jpeg(
                            320, 320, t, angle_deg, brightness, tweezer, led_on, effect,
                        );
                        frame_id = frame_id.wrapping_add(1);
                        let chunk_size = 1200usize;
                        let total_chunks = jpeg.len().div_ceil(chunk_size);
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let raw_angle = (angle_deg * 10.0).round() as u16;
                        let hi = ((raw_angle >> 8) & 0xFF) as u8;
                        let lo = (raw_angle & 0xFF) as u8;

                        for (i, chunk) in jpeg.chunks(chunk_size).enumerate() {
                            let is_last = i + 1 == total_chunks;
                            let end_byte = if is_last {
                                if hi == 0 { 0x0F } else { hi }
                            } else {
                                0
                            };
                            let mut pkt = Vec::with_capacity(HF_HEADER_LEN + chunk.len());
                            pkt.push(frame_id);
                            pkt.push(end_byte);
                            #[allow(clippy::cast_possible_truncation)]
                            pkt.push((i + 1) as u8);
                            pkt.push(if is_last { lo } else { 0 });
                            pkt.extend_from_slice(chunk);
                            let _ = video_sock.send_to(&pkt, dest);
                        }
                    }
                }
            }));
        }

        // Sensor thread (UDP 58098)
        {
            let stop = Arc::clone(&stop);
            let _ = sensor_sock.set_read_timeout(Some(Duration::from_millis(50)));
            threads.push(std::thread::spawn(move || {
                let mut client: Option<SocketAddr> = None;
                let mut buf = [0u8; 32];
                let started = Instant::now();
                let mut next_tick = Instant::now();
                while !stop.load(Ordering::Relaxed) {
                    if let Ok((n, src)) = sensor_sock.recv_from(&mut buf)
                        && n >= 3
                        && buf[0] == 0x86
                        && buf[1] == 0x06
                    {
                        client = if buf[2] != 0 { Some(src) } else { None };
                    }
                    if let Some(dest) = client
                        && Instant::now() >= next_tick
                    {
                        next_tick = Instant::now() + Duration::from_millis(50);
                        let t = started.elapsed().as_secs_f32();
                        #[allow(clippy::cast_possible_truncation)]
                        let angle = (t * 25.0).rem_euclid(360.0) as i16;
                        let mut pkt = [0u8; 34];
                        pkt[18..20].copy_from_slice(&angle.to_be_bytes());
                        pkt[26..28].copy_from_slice(&1i16.to_be_bytes());
                        pkt[28..30].copy_from_slice(&2i16.to_be_bytes());
                        pkt[30..32].copy_from_slice(&3i16.to_be_bytes());
                        pkt[32..34].copy_from_slice(&4i16.to_be_bytes());
                        let _ = sensor_sock.send_to(&pkt, dest);
                    }
                }
            }));
        }

        Ok(Self {
            family: ProtocolFamily::Hf,
            ip,
            ctrl_port,
            video_port,
            sensor_port: Some(sensor_port),
            stop,
            threads,
        })
    }

    /// Starts an ML mock camera (UDP control + UDP video with `encode_index` obfuscation).
    pub fn start_ml(use_default_ports: bool) -> std::io::Result<Self> {
        let ip = Ipv4Addr::LOCALHOST;
        let ctrl_sock = UdpSocket::bind(SocketAddrV4::new(
            ip,
            if use_default_ports {
                ml::ML_CTRL_PORT
            } else {
                0
            },
        ))?;
        let video_sock = UdpSocket::bind(SocketAddrV4::new(
            ip,
            if use_default_ports {
                ml::ML_VIDEO_UDP_PORT
            } else {
                0
            },
        ))?;
        let ctrl_port = ctrl_sock.local_addr()?.port();
        let video_port = video_sock.local_addr()?.port();

        let stop = Arc::new(AtomicBool::new(false));
        let mut init_state = MockState::default();
        init_state.board_info.soc = Some("ML-BlackBee".into());
        init_state.board_info.model = Some("M9".into());
        init_state.board_info.nickname = Some("M9 Simulator".into());
        init_state.board_info.firmware = Some("2.0.2".into());
        let state = Arc::new(Mutex::new(init_state));
        let mut threads = Vec::new();

        // ML UDP control thread
        {
            let stop = Arc::clone(&stop);
            let state = Arc::clone(&state);
            let _ = ctrl_sock.set_read_timeout(Some(Duration::from_millis(100)));
            threads.push(std::thread::spawn(move || {
                let mut buf = [0u8; 2048];
                let mut press_cnt = 1u8;
                while !stop.load(Ordering::Relaxed) {
                    let Ok((n, src)) = ctrl_sock.recv_from(&mut buf) else {
                        continue;
                    };
                    if n >= 18 && &buf[0..6] == b"SETCMD" {
                        let mut resp = [0u8; 20];
                        resp[0..6].copy_from_slice(b"RETCMD");
                        resp[6..10].copy_from_slice(&buf[6..10]);
                        resp[10..12].copy_from_slice(&ml::cmd::LEGACY_REMOTE_KEY.to_le_bytes());
                        resp[15] = 1;
                        resp[18] = press_cnt;
                        press_cnt = press_cnt.wrapping_add(1);
                        let _ = ctrl_sock.send_to(&resp, src);
                        continue;
                    }
                    let Ok(req) = MlCtrlHeader::decode(&buf[..n]) else {
                        continue;
                    };
                    let mut st = state.lock().unwrap();
                    let mut resp_hdr = MlCtrlHeader::new(req.cmd, req.seq, 0, 0);
                    let mut resp_payload = Vec::new();
                    match req.cmd {
                        ml::cmd::GET_REMOTE_VERSION => resp_hdr.param = 202,
                        ml::cmd::GET_CAMERA_PWM => resp_hdr.param = u32::from(st.brightness),
                        ml::cmd::SET_CAMERA_PWM => {
                            #[allow(clippy::cast_possible_truncation)]
                            {
                                st.brightness = (req.param.min(100)) as u8;
                            }
                            resp_hdr.param = 1;
                        }
                        ml::cmd::GET_REMOTE_BATTERY => {
                            resp_hdr.param = 3880; // ~80%
                            resp_hdr.extra0 = 0x0001_0052; // 82%
                        }
                        ml::cmd::GET_TOOTH_CLEAN_LED => resp_hdr.param = st.tooth_leds.pack(),
                        ml::cmd::SET_TOOTH_CLEAN_LED => {
                            st.tooth_leds = ToothCleanLeds::unpack(req.param);
                            resp_hdr.param = 1;
                        }
                        ml::cmd::SET_UT_LEVEL => {
                            st.ut_level = req.param;
                            resp_hdr.param = 1;
                        }
                        ml::cmd::GET_UT_LEVEL => resp_hdr.param = st.ut_level,
                        ml::cmd::SET_TWEEZER_STATUS => {
                            #[allow(clippy::cast_possible_truncation)]
                            if let Some(ts) = TweezerState::from_wire(req.param as i8) {
                                st.tweezer = ts;
                            }
                            resp_hdr.param = 0;
                        }
                        ml::cmd::SET_AGING => {
                            st.aging = req.param != 0;
                            resp_hdr.param = 1;
                        }
                        ml::cmd::GET_AGING => resp_hdr.param = u32::from(st.aging),
                        ml::cmd::GET_SSID_LIST => {
                            resp_payload = b"HomeWiFi\nBebirdAP\0".to_vec();
                            #[allow(clippy::cast_possible_truncation)]
                            {
                                resp_hdr.payload_len = resp_payload.len() as u32;
                            }
                        }
                        ml::cmd::GET_WIFI_STATE => {
                            resp_payload = b"AP_MODE\0".to_vec();
                            #[allow(clippy::cast_possible_truncation)]
                            {
                                resp_hdr.payload_len = resp_payload.len() as u32;
                            }
                        }
                        ml::cmd::GET_BOARD_INFO => {
                            if let Ok(json) = serde_json::to_vec(&st.board_info) {
                                resp_hdr.param = u32::from(board_info_checksum(&json));
                                #[allow(clippy::cast_possible_truncation)]
                                {
                                    resp_hdr.payload_len = json.len() as u32;
                                }
                                resp_payload = json;
                            }
                        }
                        ml::cmd::SET_BOARD_INFO => {
                            let plen = (req.payload_len as usize).min(n - MlCtrlHeader::SIZE);
                            let slice = &buf[MlCtrlHeader::SIZE..MlCtrlHeader::SIZE + plen];
                            if u32::from(board_info_checksum(slice)) == (req.param & 0xFF)
                                && let Ok(info) =
                                    BoardInfo::parse_lenient(&String::from_utf8_lossy(slice))
                            {
                                st.board_info = info;
                                resp_hdr.param = 1;
                            }
                        }
                        _ => resp_hdr.param = 1,
                    }
                    let mut out = Vec::with_capacity(MlCtrlHeader::SIZE + resp_payload.len());
                    out.extend_from_slice(&resp_hdr.encode());
                    out.extend_from_slice(&resp_payload);
                    let _ = ctrl_sock.send_to(&out, src);
                }
            }));
        }

        // ML UDP video thread (port 8030)
        {
            let stop = Arc::clone(&stop);
            let state = Arc::clone(&state);
            let _ = video_sock.set_read_timeout(Some(Duration::from_millis(33)));
            threads.push(std::thread::spawn(move || {
                let mut client: Option<SocketAddr> = None;
                let mut buf = [0u8; 64];
                let mut seq = 0u32;
                let started = Instant::now();
                let mut next_frame = Instant::now();

                while !stop.load(Ordering::Relaxed) {
                    if let Ok((n, src)) = video_sock.recv_from(&mut buf)
                        && let Ok(hdr) = MlCtrlHeader::decode(&buf[..n])
                    {
                        if hdr.cmd == ml::cmd::VIDEO_UDP_START {
                            client = Some(src);
                        } else if hdr.cmd == ml::cmd::VIDEO_UDP_STOP {
                            client = None;
                        }
                    }

                    if let Some(dest) = client
                        && Instant::now() >= next_frame
                    {
                        next_frame = Instant::now() + Duration::from_millis(45);
                        let t = started.elapsed().as_secs_f32();
                        let angle_deg = (t * 25.0).rem_euclid(360.0);
                        let (brightness, tweezer) = {
                            let st = state.lock().unwrap();
                            (st.brightness, st.tweezer)
                        };
                        let mut jpeg = render_synthetic_otoscope_jpeg(
                            320, 320, t, angle_deg, brightness, tweezer, true, 0,
                        );
                        seq = seq.wrapping_add(1);
                        let seed = seq.wrapping_mul(2_654_435_761);
                        deobfuscate_udp_frame(&mut jpeg, seed);

                        let stride = ml::ML_UDP_DEFAULT_STRIDE;
                        let total_chunks = jpeg.len().div_ceil(stride);
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let gyro_raw = (2u32 << 30) | ((angle_deg * 1000.0) as u32);

                        for (i, chunk) in jpeg.chunks(stride).enumerate() {
                            let mut pkt = vec![0u8; ML_UDP_VIDEO_HEADER_LEN + chunk.len()];
                            pkt[0..2].copy_from_slice(&ml::ML_MAGIC.to_le_bytes());
                            pkt[2..4].copy_from_slice(&ml::cmd::VIDEO_UDP_DATA.to_le_bytes());
                            pkt[8..12].copy_from_slice(&gyro_raw.to_le_bytes());
                            pkt[16..20].copy_from_slice(&0u32.to_le_bytes()); // obfuscated
                            pkt[24] = 1; // MJPEG
                            pkt[25..29].copy_from_slice(&seq.to_le_bytes());
                            #[allow(clippy::cast_possible_truncation)]
                            pkt[29..33].copy_from_slice(&(jpeg.len() as u32).to_le_bytes());
                            #[allow(clippy::cast_possible_truncation)]
                            pkt[33..35].copy_from_slice(&((i + 1) as u16).to_le_bytes());
                            #[allow(clippy::cast_possible_truncation)]
                            pkt[35..37].copy_from_slice(&(total_chunks as u16).to_le_bytes());
                            #[allow(clippy::cast_possible_truncation)]
                            pkt[37..39].copy_from_slice(&(chunk.len() as u16).to_le_bytes());
                            pkt[47..51].copy_from_slice(&seed.to_le_bytes());
                            pkt[ML_UDP_VIDEO_HEADER_LEN..].copy_from_slice(chunk);
                            let _ = video_sock.send_to(&pkt, dest);
                        }
                    }
                }
            }));
        }

        // Keep ML_TCP_HEADER_LEN referenced so no dead-code warnings
        let _ = ML_TCP_HEADER_LEN;

        Ok(Self {
            family: ProtocolFamily::Ml,
            ip,
            ctrl_port,
            video_port,
            sensor_port: None,
            stop,
            threads,
        })
    }
}

impl Drop for MockCamera {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
    }
}

/// Renders a lightweight synthetic endoscope/otoscope test JPEG reflecting live brightness,
/// rotation angle, tweezers position, LED state, and color effect.
#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn render_synthetic_otoscope_jpeg(
    width: u32,
    height: u32,
    t: f32,
    angle_deg: f32,
    brightness: u8,
    tweezer: TweezerState,
    led_on: bool,
    effect: u8,
) -> Vec<u8> {
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    let radius = cx.min(cy) * 0.94;
    let gain = if led_on {
        0.25 + (f32::from(brightness) / 100.0) * 0.85
    } else {
        0.12
    };
    let rad = angle_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();

    let img: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(width, height, |x, y| {
        let dx = x as f32 - cx;
        let dy = y as f32 - cy;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist > radius {
            return Rgb([8, 10, 14]);
        }

        // Rotate coordinates by camera angle so UI gyro stabilization visibly locks the horizon!
        let rx = dx * cos_a - dy * sin_a;
        let ry = dx * sin_a + dy * cos_a;
        let norm_r = (dist / radius).clamp(0.0, 1.0);
        let vignette = (1.0 - 0.55 * norm_r * norm_r).max(0.2);

        // Warm otoscope interior gradient + animated depth rings
        let wave = ((norm_r * 14.0 - t * 2.0).sin() * 0.08 + 1.0).clamp(0.85, 1.15);
        let mut r = (210.0 * vignette * gain * wave).clamp(0.0, 255.0);
        let mut g = (145.0 * vignette * gain * wave).clamp(0.0, 255.0);
        let mut b = (118.0 * vignette * gain * wave).clamp(0.0, 255.0);

        // Horizon marker bar ("UP" indicator) in rotated world coordinates
        if ry < -radius * 0.55 && ry > -radius * 0.72 && rx.abs() < radius * 0.12 {
            r = 70.0;
            g = 230.0;
            b = 180.0;
        }
        // Subtle crosshair grid
        if rx.abs() < 1.2 || ry.abs() < 1.2 {
            r *= 0.78;
            g *= 0.78;
            b *= 0.78;
        }

        // Tweezer silhouettes protruding from bottom of lens
        let gap = match tweezer {
            TweezerState::Open => radius * 0.24,
            TweezerState::Closed => radius * 0.05,
        };
        if dy > radius * 0.22 && (dx.abs() - gap).abs() < radius * 0.055 {
            r = 175.0 * gain;
            g = 185.0 * gain;
            b = 200.0 * gain;
        }

        // Camera effect tint
        match effect % 4 {
            1 => {
                let gray = 0.299 * r + 0.587 * g + 0.114 * b;
                r = gray;
                g = gray;
                b = gray;
            }
            2 => {
                r = (r * 0.8).clamp(0.0, 255.0);
                b = (b * 1.35).clamp(0.0, 255.0);
            }
            3 => {
                r = (r * 1.2).clamp(0.0, 255.0);
                g = (g * 1.05).clamp(0.0, 255.0);
                b = (b * 0.75).clamp(0.0, 255.0);
            }
            _ => {}
        }

        Rgb([r as u8, g as u8, b as u8])
    });

    let mut out = Cursor::new(Vec::with_capacity(16_384));
    let _ = img.write_to(&mut out, image::ImageFormat::Jpeg);
    out.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::hf::HfControlClient;
    use crate::protocol::ml::MlControlClient;

    #[test]
    fn mock_hf_control_and_video_roundtrip() {
        let mock = MockCamera::start_hf(false).expect("start HF mock");
        let ctrl = HfControlClient::with_port(mock.ip, mock.ctrl_port, None);

        let info = ctrl.get_board_info().expect("board info");
        assert_eq!(info.soc.as_deref(), Some("BK7252N"));

        let batt = ctrl.get_battery(Some(&info)).expect("battery");
        assert_eq!(batt.percent, 87);

        ctrl.set_camera_brightness(42).expect("set brightness");
        assert_eq!(ctrl.set_camera_brightness(-2).expect("query"), Some(42));

        assert_eq!(
            ctrl.trigger_tweezers(1).expect("open tweezers"),
            Some(TweezerState::Open)
        );
        assert_eq!(
            ctrl.trigger_tweezers(-2).expect("query tweezers"),
            Some(TweezerState::Open)
        );

        let w30 = ctrl.get_w30_device_info().expect("w30");
        assert_eq!(w30.bytes[2], 42);

        // Verify UDP video stream delivers a valid JPEG frame
        let stop = Arc::new(AtomicBool::new(false));
        let stop_rx = Arc::clone(&stop);
        let (tx, rx) = crossbeam_channel::bounded(2);
        let vport = mock.video_port;
        let handle = std::thread::spawn(move || {
            hf::run_udp_video_loop(mock.ip, vport, None, true, false, &stop_rx, |frame| {
                let _ = tx.try_send(frame);
            });
        });

        let frame = rx.recv_timeout(Duration::from_secs(3)).expect("HF frame");
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        assert_eq!(&frame.data[..2], &[0xFF, 0xD8]);
        assert!(frame.angle_deg.is_some());
    }

    #[test]
    fn mock_ml_control_and_video_roundtrip() {
        let mock = MockCamera::start_ml(false).expect("start ML mock");
        let mut ctrl = MlControlClient::with_port(mock.ip, mock.ctrl_port, None);

        assert_eq!(ctrl.get_remote_version().expect("version"), 202);
        let info = ctrl.get_board_info().expect("board info");
        assert_eq!(info.model.as_deref(), Some("M9"));

        ctrl.set_camera_pwm(66).expect("set pwm");
        assert_eq!(ctrl.get_camera_pwm().expect("get pwm"), 66);

        let batt = ctrl.get_battery(info.model.as_deref()).expect("battery");
        assert_eq!(batt.percent, 82);

        let key = ctrl.poll_remote_key().expect("key poll");
        assert!(key.is_some());

        // Verify ML UDP obfuscated video stream delivers valid JPEG frame
        let stop = Arc::new(AtomicBool::new(false));
        let stop_rx = Arc::clone(&stop);
        let (tx, rx) = crossbeam_channel::bounded(2);
        let vport = mock.video_port;
        let handle = std::thread::spawn(move || {
            ml::run_udp_video_loop(mock.ip, vport, None, &stop_rx, |frame| {
                let _ = tx.try_send(frame);
            });
        });

        let frame = rx.recv_timeout(Duration::from_secs(3)).expect("ML frame");
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        assert_eq!(&frame.data[..2], &[0xFF, 0xD8]);
        assert!(frame.angle_deg.is_some());
    }

    #[test]
    fn camera_session_streams_from_hf_and_ml_simulators() {
        use crate::protocol::ConnectionTarget;
        use crate::session::{CameraSession, PortOverrides, SessionEvent};

        for family in [ProtocolFamily::Hf, ProtocolFamily::Ml] {
            let mock = match family {
                ProtocolFamily::Hf => MockCamera::start_hf(false).expect("start HF mock"),
                ProtocolFamily::Ml => MockCamera::start_ml(false).expect("start ML mock"),
            };
            let target = match family {
                ProtocolFamily::Hf => ConnectionTarget::Hf {
                    ip: mock.ip,
                    stream_url: None,
                },
                ProtocolFamily::Ml => ConnectionTarget::Ml { ip: mock.ip },
            };
            let ports = PortOverrides {
                ctrl_port: Some(mock.ctrl_port),
                video_udp_port: Some(mock.video_port),
                video_tcp_port: None,
                sensor_port: mock.sensor_port,
            };
            let session =
                CameraSession::start(target, Some(Ipv4Addr::LOCALHOST), ports, None, None);

            let deadline = Instant::now() + Duration::from_secs(4);
            let mut got_info = false;
            let mut got_battery = false;
            let mut got_frame = false;

            while Instant::now() < deadline && !(got_info && got_battery && got_frame) {
                for ev in session.drain_events() {
                    match ev {
                        SessionEvent::BoardInfo(info) => {
                            assert!(
                                info.model_spec().is_some(),
                                "{family:?} simulator should resolve in model catalog: {:?}",
                                info.model
                            );
                            got_info = true;
                        }
                        SessionEvent::Battery(b) => {
                            assert!(b.percent > 0);
                            got_battery = true;
                        }
                        _ => {}
                    }
                }
                if let Some(frame) = session.latest_frame() {
                    assert_eq!(frame.width, 320);
                    assert_eq!(frame.height, 320);
                    got_frame = true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }

            assert!(got_info, "{family:?} simulator did not deliver BoardInfo");
            assert!(got_battery, "{family:?} simulator did not deliver Battery");
            assert!(
                got_frame,
                "{family:?} simulator did not deliver video frame"
            );
        }
    }
}
