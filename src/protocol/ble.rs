//! BLE GATT provisioning protocol (`0xFE01` / `0xFE02` / `0xFE04`) used by newer HF devices.

use crate::error::{Error, Result};
use crate::protocol::BoardInfo;

/// Primary BLE GATT service UUID (`0xFE01`).
pub const BLE_SERVICE_UUID: &str = "0000fe01-0000-1000-8000-00805f9b34fb";
/// Write characteristic UUID (`0xFE02`).
pub const BLE_WRITE_CHAR_UUID: &str = "0000fe02-0000-1000-8000-00805f9b34fb";
/// Notify characteristic UUID (`0xFE04`).
pub const BLE_NOTIFY_CHAR_UUID: &str = "0000fe04-0000-1000-8000-00805f9b34fb";
/// Client Characteristic Configuration Descriptor UUID (`0x2902`).
pub const BLE_CCCD_UUID: &str = "00002902-0000-1000-8000-00805f9b34fb";

/// Requested GATT MTU size.
pub const BLE_MTU: u16 = 512;
/// Delay (in milliseconds) after writing config to `0xFE02` before enabling notify on `0xFE04`.
pub const BLE_POST_WRITE_DELAY_MS: u64 = 2000;

/// Returns `true` if a BLE advertised local name belongs to a Bebird / Xlife camera.
#[must_use]
pub fn is_bebird_ble_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("bebird") || lower.starts_with("xlife")
}

/// Encodes a Board Info JSON update payload for writing to GATT characteristic `0xFE02`.
///
/// Wire format: `[0x66, 0x39, 0x01, 0x02] || json_utf8 || [0x00]`.
#[must_use]
pub fn encode_ble_config_write(json: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + json.len());
    out.extend_from_slice(&[0x66, 0x39, 0x01, 0x02]);
    out.extend_from_slice(json.as_bytes());
    out.push(0x00);
    out
}

/// Convenience helper for the default auto-connect payload `{"wifi_5g":false}`.
#[must_use]
pub fn encode_disable_5g_payload() -> Vec<u8> {
    encode_ble_config_write(r#"{"wifi_5g":false}"#)
}

/// A discovered BLE Bebird peripheral.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlePeripheral {
    pub name: String,
    pub address: String,
    pub rssi: i32,
}

/// Stateful notification chunk reassembler for GATT characteristic `0xFE04`.
///
/// Starts accumulating on a chunk beginning with `'{'` (`0x7B`) and completes when a chunk
/// has `len >= 2 && chunk[len - 2] == '}'` (`0x7D`, NUL-terminated JSON) or ends with `'}'`.
#[derive(Debug, Default)]
pub struct BleJsonReassembler {
    active: bool,
    buf: Vec<u8>,
}

impl BleJsonReassembler {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.buf.clear();
    }

    /// Feeds one BLE notification chunk. Returns `Ok(Some(BoardInfo))` when a complete JSON
    /// payload has been reassembled.
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Result<Option<BoardInfo>> {
        if chunk.is_empty() {
            return Ok(None);
        }
        if chunk[0] == b'{' {
            self.buf.clear();
            self.active = true;
        }
        if !self.active {
            return Ok(None);
        }
        self.buf.extend_from_slice(chunk);

        let is_complete =
            (chunk.len() >= 2 && chunk[chunk.len() - 2] == b'}' && chunk[chunk.len() - 1] == 0)
                || chunk[chunk.len() - 1] == b'}';

        if !is_complete {
            return Ok(None);
        }

        self.active = false;
        let raw = std::str::from_utf8(&self.buf)
            .map_err(|e| Error::InvalidResponse(format!("invalid UTF-8 in BLE JSON: {e}")))?;
        let info = BoardInfo::parse_lenient(raw)?;
        self.buf.clear();
        Ok(Some(info))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ble_name_matching() {
        assert!(is_bebird_ble_name("bebird-R1-A1B2"));
        assert!(is_bebird_ble_name("BEBIRD-Note5"));
        assert!(is_bebird_ble_name("Xlife-1234"));
        assert!(!is_bebird_ble_name("AirPods Pro"));
    }

    #[test]
    fn ble_config_encoding() {
        let bytes = encode_disable_5g_payload();
        assert_eq!(&bytes[..4], &[0x66, 0x39, 0x01, 0x02]);
        assert_eq!(*bytes.last().unwrap(), 0x00);
        assert_eq!(&bytes[4..bytes.len() - 1], br#"{"wifi_5g":false}"#);
    }

    #[test]
    fn ble_chunk_reassembly() {
        let mut r = BleJsonReassembler::new();
        assert!(r.push_chunk(b"noise").unwrap().is_none());
        assert!(r.push_chunk(br#"{"model":"Note5","#).unwrap().is_none());
        let info = r
            .push_chunk(b"\"firmware\":\"4.0.24\"}\0")
            .unwrap()
            .expect("complete JSON");
        assert_eq!(info.model.as_deref(), Some("Note5"));
        assert_eq!(info.firmware.as_deref(), Some("4.0.24"));
    }
}
