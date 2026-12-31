//! Core wire types, Board Info schema, battery curves, and shared helpers for both
//! Bebird wireless camera protocol families (BlackBee/ML and BebirdTube/HF).

pub mod ble;
pub mod discovery;
pub mod hf;
pub mod ml;
#[cfg(test)]
pub mod mock;
pub mod models;

pub use models::{MODEL_CATALOG, ModelSpec, ProductCategory, identify_model};

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::net::Ipv4Addr;

/// Default AP IPv4 address for Family 1 (BlackBee / ML) cameras.
pub const ML_DEFAULT_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 10, 123);
/// Default AP IPv4 address for Family 2 (BebirdTube / HF) cameras.
pub const HF_DEFAULT_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 5, 1);
/// Alternate XZX/HF AP IPv4 address.
pub const HF_ALT_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 10, 1);

/// JPEG Start-of-Image marker.
pub const JPEG_SOI: [u8; 2] = [0xFF, 0xD8];
/// JPEG End-of-Image marker.
pub const JPEG_EOI: [u8; 2] = [0xFF, 0xD9];

/// Which of the two Bebird camera protocol families a device speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProtocolFamily {
    /// Family 1 — BlackBee / "ML" native SDK (`libBBCameraLibs.so`, little-endian).
    Ml,
    /// Family 2 — BebirdTube / "HF" / Beken (`BebirdTube`, big-endian integers).
    Hf,
}

impl ProtocolFamily {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ml => "BlackBee / ML",
            Self::Hf => "BebirdTube / HF",
        }
    }

    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Ml => "ML",
            Self::Hf => "HF",
        }
    }
}

/// Optional stream transport override (normally UDP/TCP automatic per family).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionTarget {
    /// Standard ML device at IPv4 (UDP 50000 ctrl, TCP 7060 + UDP 8030 video).
    Ml { ip: Ipv4Addr },
    /// Standard HF device at IPv4 (UDP 58090 ctrl, UDP 58080 video, UDP 58098 sensor).
    Hf {
        ip: Ipv4Addr,
        /// Optional custom stream URL (`tcp://ip:port` or `http://ip:port/path`).
        stream_url: Option<String>,
    },
    /// Raw TCP or HTTP MJPEG stream URL without control channel.
    RawStream { url: String },
}

impl ConnectionTarget {
    #[must_use]
    pub fn display_address(&self) -> String {
        match self {
            Self::Ml { ip }
            | Self::Hf {
                ip,
                stream_url: None,
            } => ip.to_string(),
            Self::Hf {
                stream_url: Some(url),
                ..
            }
            | Self::RawStream { url } => url.clone(),
        }
    }

    #[must_use]
    pub const fn family(&self) -> Option<ProtocolFamily> {
        match self {
            Self::Ml { .. } => Some(ProtocolFamily::Ml),
            Self::Hf { .. } => Some(ProtocolFamily::Hf),
            Self::RawStream { .. } => None,
        }
    }
}

/// Video codec carried in a frame payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    Mjpeg,
    H264,
}

/// A complete, reassembled, deobfuscated video frame ready for decoding or recording.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub seq: u32,
    pub codec: VideoCodec,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Orientation angle in degrees (`0.0..360.0`), if embedded in the video stream.
    pub angle_deg: Option<f32>,
    /// Clean JPEG (or H.264 NAL) payload bytes.
    pub data: Vec<u8>,
}

/// Charging / connection state of the camera battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryState {
    Discharging,
    Charging,
    Disconnected,
}

/// Decoded camera battery reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryStatus {
    pub state: BatteryState,
    /// Clamped percentage `0..=100`.
    pub percent: u8,
    /// Raw voltage in millivolts when reported in mV mode.
    pub voltage_mv: Option<u16>,
    /// Raw device word for diagnostics.
    pub raw: i32,
}

/// Tweezer actuator position (`1` = open, `2` = closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TweezerState {
    Open = 1,
    Closed = 2,
}

impl TweezerState {
    #[must_use]
    pub const fn from_wire(v: i8) -> Option<Self> {
        match v {
            1 => Some(Self::Open),
            2 => Some(Self::Closed),
            _ => None,
        }
    }

    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Open => Self::Closed,
            Self::Closed => Self::Open,
        }
    }
}

/// Four-channel LED brightness/state packed into a single `u32` for ML `0x101C`/`0x101D`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToothCleanLeds {
    pub camera: u8,
    pub blue: u8,
    pub white: u8,
    pub warm_blue: u8,
}

impl ToothCleanLeds {
    #[must_use]
    pub const fn pack(self) -> u32 {
        ((self.warm_blue as u32) << 24)
            | ((self.white as u32) << 16)
            | ((self.blue as u32) << 8)
            | (self.camera as u32)
    }

    #[must_use]
    pub const fn unpack(raw: u32) -> Self {
        Self {
            camera: (raw & 0xFF) as u8,
            blue: ((raw >> 8) & 0xFF) as u8,
            white: ((raw >> 16) & 0xFF) as u8,
            warm_blue: ((raw >> 24) & 0xFF) as u8,
        }
    }
}

/// Telemetry from the HF standalone UDP `58098` sensor channel (`[i16 BE; 16..=17]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensorTelemetry {
    /// Rotation angle in integer degrees (`s[9]`, `0..=359`).
    pub angle_deg: i16,
    /// Auxiliary telemetry (`s[13]`, `s[14]`, `s[15]`).
    pub aux: [i16; 3],
    /// Optional extra short (`s[16]`, `-1` if absent).
    pub extra: i16,
}

/// Raw 16-byte status payload returned by HF W30 `66 73 00`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct W30Status {
    pub bytes: [u8; 16],
}

/// Edge-triggered physical button press from ML legacy `SETCMD` (`0x0090`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteKeyEvent {
    pub key_val: u8,
    pub press_count: u8,
}

/// Deserializes `Option<bool>` leniently from JSON booleans, integers (`0`/`1`), or strings.
fn de_opt_bool_lenient<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    Ok(match val {
        Some(serde_json::Value::Bool(b)) => Some(b),
        Some(serde_json::Value::Number(n)) => n
            .as_i64()
            .map(|v| v != 0)
            .or_else(|| n.as_u64().map(|v| v != 0))
            .or_else(|| n.as_f64().map(|v| v != 0.0)),
        Some(serde_json::Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

/// Deserializes `Option<String>` leniently from JSON strings, integers, floats, or booleans.
fn de_opt_string_lenient<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    Ok(match val {
        Some(serde_json::Value::String(s)) => Some(s),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        Some(serde_json::Value::Bool(b)) => Some(b.to_string()),
        _ => None,
    })
}

/// Wi-Fi channel value as emitted by Bebird firmware: either a single integer (`6`)
/// or a 2-element `[ch_2g, ch_5g]` array (e.g. `[255, 255]` on `xrc8m4`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum WifiChannel {
    Single(i32),
    List(Vec<i32>),
}

/// Unified Board Info JSON schema returned by ML (`0x1060`), HF (`66 39 01 01` / UDP `58099`),
/// and BLE GATT (`0xFE04`). Leniently accepts real-world Bebird firmware types (`0`/`1` ints for
/// booleans, integer `cam_chipid`, array `wifi_channel`, `videot_hdq` alias) and preserves unknown
/// keys in `extra`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BoardInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fw_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssid_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub macid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub macrd: Option<String>,
    #[serde(
        default,
        deserialize_with = "de_opt_string_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub cam_chipid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cam_devid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cam_brightness: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cam_initex: Option<Vec<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imu_axis: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imu_devid: Option<i32>,
    #[serde(
        default,
        deserialize_with = "de_opt_bool_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub float_angle: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate_angle: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_type: Option<String>,
    #[serde(
        default,
        alias = "videot_hdq",
        deserialize_with = "de_opt_bool_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub video_hdq: Option<bool>,
    #[serde(
        default,
        deserialize_with = "de_opt_bool_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub wifi_5g: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wifi_mode: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wifi_channel: Option<WifiChannel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wifi_power: Option<Vec<i32>>,
    #[serde(
        default,
        deserialize_with = "de_opt_bool_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub wifi_encrypt: Option<bool>,
    #[serde(
        default,
        deserialize_with = "de_opt_bool_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub wifi_direct: Option<bool>,
    #[serde(
        default,
        deserialize_with = "de_opt_bool_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub has_ble: Option<bool>,
    #[serde(
        default,
        deserialize_with = "de_opt_bool_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub has_http: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bat_capacity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bat_charge: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bat_cycle: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bat_discharge: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bat_life: Option<Vec<i32>>,
    #[serde(
        default,
        deserialize_with = "de_opt_bool_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub factory: Option<bool>,
    #[serde(
        default,
        deserialize_with = "de_opt_bool_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub reliability: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub production_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_conn_date: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Extracts the first balanced `{ ... }` JSON object from `input`, respecting JSON string
/// quotes and backslash escapes (so concatenated `{...}{...}` UDP packets parse cleanly).
fn extract_first_json_object(input: &str) -> Option<&str> {
    let start = input.find('{')?;
    let bytes = input.as_bytes();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (rel, &b) in bytes[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&input[start..=start + rel]);
                }
            }
            _ => {}
        }
    }
    // Fall back to outer `{ .. }` if unclosed
    input
        .rfind('}')
        .filter(|&end| end >= start)
        .map(|end| &input[start..=end])
}

/// Sanitizes common FastJSON-tolerant quirks emitted by embedded firmware:
/// strips trailing commas before `}`/`]` and replaces raw control characters inside strings.
fn sanitize_fastjson(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_string = false;
    let mut escaped = false;
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            if escaped {
                out.push(c);
                escaped = false;
            } else if c == '\\' {
                out.push(c);
                escaped = true;
            } else if c == '"' {
                out.push(c);
                in_string = false;
            } else if (c as u32) < 0x20 {
                // Replace raw unescaped control chars inside strings with space
                out.push(' ');
            } else {
                out.push(c);
            }
        } else if c == '"' {
            out.push(c);
            in_string = true;
        } else if c == ',' {
            // Skip trailing commas immediately before `}` or `]`
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j], '}' | ']') {
                i += 1;
                continue;
            }
            out.push(c);
        } else if c != '\0' {
            out.push(c);
        }
        i += 1;
    }
    out
}

fn val_as_string(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn val_as_bool(v: &serde_json::Value) -> Option<bool> {
    match v {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(|x| x != 0)
            .or_else(|| n.as_u64().map(|x| x != 0))
            .or_else(|| n.as_f64().map(|x| x != 0.0)),
        serde_json::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

#[allow(clippy::cast_possible_truncation)]
fn val_as_i32(v: &serde_json::Value) -> Option<i32> {
    match v {
        serde_json::Value::Number(n) => n
            .as_i64()
            .and_then(|x| i32::try_from(x).ok())
            .or_else(|| n.as_f64().map(|f| f.round() as i32)),
        serde_json::Value::String(s) => s
            .trim()
            .parse::<i32>()
            .ok()
            .or_else(|| s.trim().parse::<f64>().ok().map(|f| f.round() as i32)),
        serde_json::Value::Bool(b) => Some(i32::from(*b)),
        _ => None,
    }
}

fn val_as_vec_i32(v: &serde_json::Value) -> Option<Vec<i32>> {
    match v {
        serde_json::Value::Array(arr) => Some(arr.iter().filter_map(val_as_i32).collect()),
        _ => val_as_i32(v).map(|x| vec![x]),
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn val_as_vec_u64(v: &serde_json::Value) -> Option<Vec<u64>> {
    match v {
        serde_json::Value::Array(arr) => Some(
            arr.iter()
                .filter_map(|item| match item {
                    serde_json::Value::Number(n) => {
                        n.as_u64().or_else(|| n.as_i64().map(|x| x as u64))
                    }
                    serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    }
}

fn val_as_wifi_channel(v: &serde_json::Value) -> Option<WifiChannel> {
    match v {
        serde_json::Value::Array(arr) => Some(WifiChannel::List(
            arr.iter().filter_map(val_as_i32).collect(),
        )),
        _ => val_as_i32(v).map(WifiChannel::Single),
    }
}

impl BoardInfo {
    /// Parses a Board Info JSON string with full Alibaba FastJSON compatibility:
    /// extracts only the first balanced `{ ... }` object (ignoring duplicate/concatenated
    /// packets and stray framing bytes), sanitizes trailing commas/control characters, and
    /// parses every field leniently from a generic JSON object so no single mismatched field
    /// type can ever fail the whole `BoardInfo`.
    #[allow(clippy::similar_names)]
    pub fn parse_lenient(raw: &str) -> crate::error::Result<Self> {
        let trimmed = raw.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        let first_obj = extract_first_json_object(trimmed).unwrap_or(trimmed);
        let cleaned = sanitize_fastjson(first_obj);
        let val: serde_json::Value = serde_json::from_str(&cleaned)?;
        let serde_json::Value::Object(mut map) = val else {
            return Err(crate::error::Error::InvalidResponse(
                "BoardInfo JSON is not an object".into(),
            ));
        };

        let take_str = |m: &mut serde_json::Map<String, serde_json::Value>, k: &str| {
            m.remove(k).and_then(|v| val_as_string(&v))
        };
        let take_i32 = |m: &mut serde_json::Map<String, serde_json::Value>, k: &str| {
            m.remove(k).and_then(|v| val_as_i32(&v))
        };
        let take_bool = |m: &mut serde_json::Map<String, serde_json::Value>, k: &str| {
            m.remove(k).and_then(|v| val_as_bool(&v))
        };

        let soc = take_str(&mut map, "soc");
        let firmware = take_str(&mut map, "firmware");
        let fw_date = take_str(&mut map, "fw_date");
        let hardware = take_str(&mut map, "hardware");
        let brand = take_str(&mut map, "brand");
        let parent = take_str(&mut map, "parent");
        let model = take_str(&mut map, "model");
        let nickname = take_str(&mut map, "nickname");
        let ssid_prefix = take_str(&mut map, "ssid_prefix");
        let uuid = take_str(&mut map, "uuid");
        let sn = take_str(&mut map, "sn");
        let macid = take_str(&mut map, "macid");
        let macrd = take_str(&mut map, "macrd");
        let cam_chipid = take_str(&mut map, "cam_chipid");
        let stream_type = take_str(&mut map, "stream_type");
        let bat_capacity = take_str(&mut map, "bat_capacity");
        let production_date = take_str(&mut map, "production_date");
        let activation_date = take_str(&mut map, "activation_date");
        let last_conn_date = take_str(&mut map, "last_conn_date");

        let cam_devid = take_i32(&mut map, "cam_devid");
        let cam_brightness = take_i32(&mut map, "cam_brightness");
        let imu_axis = take_i32(&mut map, "imu_axis");
        let imu_devid = take_i32(&mut map, "imu_devid");
        let rotate_angle = take_i32(&mut map, "rotate_angle");
        let bat_charge = take_i32(&mut map, "bat_charge");
        let bat_cycle = take_i32(&mut map, "bat_cycle");
        let bat_discharge = take_i32(&mut map, "bat_discharge");

        let float_angle = take_bool(&mut map, "float_angle");
        let video_hdq =
            take_bool(&mut map, "video_hdq").or_else(|| take_bool(&mut map, "videot_hdq"));
        let wifi_5g = take_bool(&mut map, "wifi_5g");
        let wifi_encrypt = take_bool(&mut map, "wifi_encrypt");
        let wifi_direct = take_bool(&mut map, "wifi_direct");
        let has_ble = take_bool(&mut map, "has_ble");
        let has_http = take_bool(&mut map, "has_http");
        let factory = take_bool(&mut map, "factory");
        let reliability = take_bool(&mut map, "reliability");

        let cam_initex = map.remove("cam_initex").and_then(|v| val_as_vec_u64(&v));
        let wifi_mode = map.remove("wifi_mode");
        let wifi_channel = map
            .remove("wifi_channel")
            .and_then(|v| val_as_wifi_channel(&v));
        let wifi_power = map.remove("wifi_power").and_then(|v| val_as_vec_i32(&v));
        let bat_life = map.remove("bat_life").and_then(|v| val_as_vec_i32(&v));

        let extra: BTreeMap<String, serde_json::Value> = map.into_iter().collect();

        Ok(Self {
            soc,
            firmware,
            fw_date,
            hardware,
            brand,
            parent,
            model,
            nickname,
            ssid_prefix,
            uuid,
            sn,
            macid,
            macrd,
            cam_chipid,
            cam_devid,
            cam_brightness,
            cam_initex,
            imu_axis,
            imu_devid,
            float_angle,
            rotate_angle,
            stream_type,
            video_hdq,
            wifi_5g,
            wifi_mode,
            wifi_channel,
            wifi_power,
            wifi_encrypt,
            wifi_direct,
            has_ble,
            has_http,
            bat_capacity,
            bat_charge,
            bat_cycle,
            bat_discharge,
            bat_life,
            factory,
            reliability,
            production_date,
            activation_date,
            last_conn_date,
            extra,
        })
    }

    /// Resolves this board against the 38-model Bebird catalog (`MyBoardUtils` / `BoardInfoConfig`).
    #[must_use]
    pub fn model_spec(&self) -> Option<&'static ModelSpec> {
        models::identify_model(Some(self), None)
    }

    /// Returns `true` if the SoC is `BK7252N` (requires YUV byte-shift detection).
    #[must_use]
    pub fn is_bk7252n(&self) -> bool {
        self.soc
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("BK7252N"))
    }

    /// Returns `true` if firmware version is `4.0.0` or higher (delayed lens close / explicit LED).
    #[must_use]
    pub fn is_firmware_4_or_newer(&self) -> bool {
        self.firmware
            .as_deref()
            .and_then(|fw| fw.split('.').next())
            .and_then(|major| major.parse::<u32>().ok())
            .is_some_and(|major| major >= 4)
    }

    /// Returns `true` if firmware version is `1.0.46` (battery `/ 0.85` scaling quirk).
    #[must_use]
    pub fn is_firmware_1_0_46(&self) -> bool {
        self.firmware.as_deref() == Some("1.0.46")
    }

    /// Returns `true` if firmware starts with `4.0.24` and `wifi_power` is not `[17, 15, 14, 6]`.
    #[must_use]
    pub fn needs_4_0_24_wifi_power_fix(&self) -> bool {
        let is_4024 = self
            .firmware
            .as_deref()
            .is_some_and(|fw| fw.starts_with("4.0.24"));
        if !is_4024 {
            return false;
        }
        self.wifi_power.as_deref() != Some(&[17, 15, 14, 6])
    }

    /// Returns `true` if `wifi_5g` is enabled or `soc == "xrc8m4"` (`BoardUtils.getIsShowChangeWifi`).
    #[must_use]
    pub fn supports_wifi_5g(&self) -> bool {
        self.wifi_5g == Some(true)
            || self
                .soc
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("xrc8m4"))
    }

    /// Returns `true` if `2.1.82 <= firmware < 3.0.0` (`BoardUtils.getCanChangeWifiChannel`).
    #[must_use]
    pub fn can_change_wifi_channel(&self) -> bool {
        self.firmware.as_deref().is_some_and(|fw| {
            models::compare_semver(fw, "2.1.82").is_ge()
                && models::compare_semver(fw, "3.0.0").is_lt()
        })
    }

    /// Human-readable model name (canonical catalog match first, then `nickname`, then `model`).
    #[must_use]
    pub fn display_model(&self) -> &str {
        if let Some(spec) = self.model_spec() {
            return spec.canonical_name;
        }
        self.nickname
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.model.as_deref().filter(|s| !s.is_empty()))
            .or_else(|| self.soc.as_deref().filter(|s| !s.is_empty()))
            .unwrap_or("Bebird Camera")
    }
}

/// Converts a battery voltage in millivolts to percentage (`0..=100`) matching
/// `DevicePowerEntity.getPowerByPressur(int)` in the reference app.
///
/// - Product `"13"` (Note3): `(mv - 3700) / 3.0`
/// - Product `"11"` (R3): `(mv - 3600) / 3.0`
/// - Default (all other models): `(mv - 3400) / 6.0`
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn battery_percent_from_mv(mv: i32, model: Option<&str>) -> u8 {
    let pct_f = match model.map(str::to_ascii_lowercase).as_deref() {
        Some("note3" | "n3" | "13") => (mv - 3700) as f32 / 3.0,
        Some("r3" | "11") => (mv - 3600) as f32 / 3.0,
        _ => (mv - 3400) as f32 / 6.0,
    };
    if pct_f <= 0.0 {
        0
    } else if pct_f >= 100.0 {
        100
    } else {
        pct_f.trunc() as u8
    }
}

/// Finds the first occurrence of a 2-byte marker (`FF D8` or `FF D9`) in `buf`.
#[must_use]
pub fn find_marker(buf: &[u8], marker: [u8; 2]) -> Option<usize> {
    buf.windows(2).position(|w| w == marker)
}

/// Finds the last occurrence of a 2-byte marker (`FF D9`) within `buf`.
#[must_use]
pub fn rfind_marker(buf: &[u8], marker: [u8; 2]) -> Option<usize> {
    buf.windows(2).rposition(|w| w == marker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_curves_match_reference() {
        assert_eq!(battery_percent_from_mv(3400, None), 0);
        assert_eq!(battery_percent_from_mv(3700, None), 50);
        assert_eq!(battery_percent_from_mv(4000, None), 100);
        assert_eq!(battery_percent_from_mv(4200, None), 100);
        assert_eq!(battery_percent_from_mv(3850, Some("Note3")), 50);
        assert_eq!(battery_percent_from_mv(3750, Some("R3")), 50);
    }

    #[test]
    fn tooth_clean_led_packing_roundtrip() {
        let leds = ToothCleanLeds {
            camera: 0x11,
            blue: 0x22,
            white: 0x33,
            warm_blue: 0x44,
        };
        assert_eq!(leds.pack(), 0x4433_2211);
        assert_eq!(ToothCleanLeds::unpack(0x4433_2211), leds);
    }

    #[test]
    fn board_info_helpers() {
        let info = BoardInfo::parse_lenient(
            r#"{"soc":"BK7252N","firmware":"4.0.24","model":"Note5","float_angle":true,"wifi_power":[10,10,10,6]}"#,
        )
        .unwrap();
        assert!(info.is_bk7252n());
        assert!(info.is_firmware_4_or_newer());
        assert!(info.needs_4_0_24_wifi_power_fix());
        assert_eq!(info.float_angle, Some(true));
        assert_eq!(info.model_spec().map(|m| m.product_id), Some(27));
    }

    #[test]
    fn board_info_parses_verbatim_real_hf_firmware_json() {
        // Verbatim example embedded in BebirdTubeHelpter.safeParseBoardInfo
        let raw = r#"{
            "activation_date":"2020-11-11 21:20:02",
            "bat_capacity":"300mAh",
            "bat_charge":1,
            "bat_cycle":77,
            "bat_discharge":72,
            "bat_life":[865,885,960],
            "batch_no":[1976261652118638592,251009323],
            "brand":"bebird",
            "calibrated":["-53","-61",15,0,0,0,0,0,0,0,0,0],
            "cam_brightness":100,
            "cam_chipid":0,
            "cam_devid":0,
            "conn_cnt":1,
            "country":"CN",
            "dbg_output":0,
            "designed_by":"Heifeng Zhizao Technology Co., Ltd",
            "factory":0,
            "firmware":"2.1.0.29",
            "float_angle":0,
            "fw_date":"Nov 13 2025 17:46:13",
            "hardware":"3.5.0",
            "has_ble":1,
            "has_http":0,
            "hidden_ssid":0,
            "imu_axis":3,
            "imu_devid":25,
            "last_conn_date":"2020-01-20 09:34:43",
            "macid":"FC89BFAD81C6",
            "macrd":"3efeef56e104",
            "manufacturer":"Foxconn Technology Group",
            "model":"bebird",
            "mp_test_cnt":1,
            "mp_test_date":"2025-11-22 19:11:46",
            "nickname":"bebird",
            "ota_cnt":1,
            "ota_url":"n",
            "parent":"BC",
            "powerup_cnt":490,
            "production_date":"2020-08-18 17:56:18",
            "random_num":832998,
            "random_pwd":0,
            "reliability":0,
            "rlb_time":0,
            "rotate_angle":0,
            "save_ap":0,
            "show_fname":1,
            "sn":"9sj50985TiE3EiAbReNptRcNLKkmD7QM",
            "soc":"xrc8m4",
            "soft_iron":[1,0,0,0,1,0,0,0,1],
            "ssid_prefix":"bebird",
            "stream_type":"mjpeg",
            "uuid":"1021F1BB5005EAD247D12E9B7DC1EE0C",
            "videot_hdq":0,
            "videot_on":0,
            "videotime":77593,
            "web_home_size":0,
            "wifi_5g":1,
            "wifi_channel":[255,255],
            "wifi_direct":0,
            "wifi_encrypt":0,
            "wifi_power":[19,16,15,13]
        }"#;
        let info = BoardInfo::parse_lenient(raw).expect("verbatim HF JSON must parse");
        assert_eq!(info.soc.as_deref(), Some("xrc8m4"));
        assert_eq!(info.firmware.as_deref(), Some("2.1.0.29"));
        assert_eq!(info.hardware.as_deref(), Some("3.5.0"));
        assert_eq!(info.cam_chipid.as_deref(), Some("0"));
        assert_eq!(info.float_angle, Some(false));
        assert_eq!(info.wifi_5g, Some(true));
        assert_eq!(info.has_ble, Some(true));
        assert_eq!(info.has_http, Some(false));
        assert_eq!(info.video_hdq, Some(false));
        assert_eq!(info.wifi_channel, Some(WifiChannel::List(vec![255, 255])));
        assert!(info.supports_wifi_5g());
    }

    #[test]
    fn board_info_handles_concatenated_and_fastjson_quirks() {
        // Two concatenated JSON packets + trailing comma + stringified numbers
        let dup = r#"{"model":"R1","firmware":"2.1.89","cam_brightness":"85","rotate_angle":"-90","float_angle":"1",}{"model":"R1","firmware":"2.1.89"}"#;
        let info = BoardInfo::parse_lenient(dup).expect("concatenated FastJSON must parse");
        assert_eq!(info.model.as_deref(), Some("R1"));
        assert_eq!(info.cam_brightness, Some(85));
        assert_eq!(info.rotate_angle, Some(-90));
        assert_eq!(info.float_angle, Some(true));
        assert_eq!(info.model_spec().map(|m| m.product_id), Some(10));
    }
}
