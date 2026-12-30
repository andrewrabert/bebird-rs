# Bebird Wireless Camera Protocol Specification

> **Target implementation**: Clean-room Rust client (`bebird-rs`)  
> **Reference artifact analyzed**: `Bebird_6.4.83_APKPure.xapk` (`com.molink.john.hummingbird` v6.4.83, `versionCode 60483`, native `libBBCameraLibs.so` SDK v2.0.2, Java `com.blackbee.libbb.*`)  
> **End-to-end Android app interaction guide**: See [APP_INTERACTION.md](./APP_INTERACTION.md) for the complete bytecode-verified Wi-Fi/BLE/P2P connect, `ConnectAndScanEntity` polling state machine, `BebirdTube` socket binding, and `StreamSelfLiu40` startup sequence.

---

## Table of Contents

1. [Overview & Protocol Families](#1-overview--protocol-families)
2. [Port & Endpoint Reference Matrix](#2-port--endpoint-reference-matrix)
3. [Network Topology, Discovery & Auto-Detection](#3-network-topology-discovery--auto-detection)
4. [BLE GATT Provisioning & Configuration](#4-ble-gatt-provisioning--configuration)
5. [Protocol Family 1 — BlackBee / "ML" Native SDK](#5-protocol-family-1--blackbee--ml-native-sdk)
   - [5.1 Wire Conventions](#51-wire-conventions)
   - [5.2 UDP Control Protocol (Port `50000`)](#52-udp-control-protocol-port-50000)
   - [5.3 Legacy Remote Key Polling (`SETCMD`/`RETCMD`)](#53-legacy-remote-key-polling-setcmdretcmd)
   - [5.4 Dual-Transport Video Streaming (TCP `7060` & UDP `8030`)](#54-dual-transport-video-streaming-tcp-7060--udp-8030)
   - [5.5 Payload Deobfuscation](#55-payload-deobfuscation)
   - [5.6 Gyroscope & Orientation Decoding](#56-gyroscope--orientation-decoding)
6. [Protocol Family 2 — BebirdTube / "HF" (Beken / Heifeng)](#6-protocol-family-2--bebirdtube--hf-beken--heifeng)
   - [6.1 Wire Conventions](#61-wire-conventions)
   - [6.2 UDP Control Protocol (Port `58090`)](#62-udp-control-protocol-port-58090)
   - [6.3 Battery Voltage & Percentage Decoding](#63-battery-voltage--percentage-decoding)
   - [6.4 Video Streaming (UDP `58080`, TCP & HTTP MJPEG)](#64-video-streaming-udp-58080-tcp--http-mjpeg)
   - [6.5 Standalone Sensor & Angle Channel (UDP `58098`)](#65-standalone-sensor--angle-channel-udp-58098)
   - [6.6 Hardware Quirks, Watchdogs & Firmware Workarounds](#66-hardware-quirks-watchdogs--firmware-workarounds)
7. [Board Info JSON Schema](#7-board-info-json-schema)
8. [Rust Reimplementation Guide (`bebird-rs`)](#8-rust-reimplementation-guide-bebird-rs)

---

## 1. Overview & Protocol Families

Bebird wireless visual otoscope / endoscope cameras ship with **two completely distinct network protocol families** depending on the hardware generation and Wi-Fi SoC. A full client implementation should support both:

| Characteristic | Family 1 — BlackBee / **"ML"** | Family 2 — BebirdTube / **"HF"** (Beken) |
|---|---|---|
| **Internal ID (`BoardInfoConfig`)** | `ML` (`258` / `0x102`) | `BB` (`260` / `0x104`) |
| **Reference implementation** | Native `libBBCameraLibs.so` (C/C++, SDK v2.0.2) | Java `com.blackbee.libbb.BebirdTube` |
| **Typical SoCs / models** | Older BlackBee/Molink boards (M9, X7/X17, R1, R3, C3/T5, D3, Note3/5, P30, etc.) | Beken `BK7252`, `BK7252N`, `xrc8m4`, `HF616CL` (newer R1/R3/Note3/5, B31R–I35R, W30, ES/ESU/UltraX, Elite14, Max22, Pro18, etc.) |
| **Default AP IP** | `192.168.10.123` (or `192.168.10.1`) | `192.168.5.1` (`SOCKETIP_HF`) or `192.168.10.1` (`SOCKETIP_XZX`) |
| **Integer Endianness** | **Little-endian** | **Big-endian** |
| **Control Transport** | UDP `50000` (24-byte `0x9999` header) | UDP `58090` (compact `0x66 <cmd>` binary packets) |
| **Video Transport** | Concurrent TCP `7060` **and** UDP `8030` | UDP `58080` (optional `tcp://` or `http://` raw MJPEG) |
| **Video Payload Obfuscation** | Single-byte `^= 0xFF` (TCP middle byte; UDP `encode_index`) | **None** (raw JPEG chunks) |
| **Video Codecs** | MJPEG (`format = 1`), H.264/inter-frame (`format = 3`) | MJPEG (`FF D8` .. `FF D9`) |
| **Gyro / Angle Delivery** | Embedded `u32` in TCP & UDP video headers | Inline in UDP video final packet **and/or** standalone UDP `58098` |
| **Discovery** | Passive UDP `52110` + active probe `50000` | Active broadcast `58090` + passive listener `58099` |
| **BLE Provisioning** | N/A (Wi-Fi AP mode) | Optional BLE GATT `0xFE01` (`0xFE02` write / `0xFE04` notify) |

```mermaid
flowchart LR
    subgraph Discovery["Discovery & Provisioning"]
        BLE["BLE GATT 0xFE01\n(HF Wi-Fi Config)"]
        D_ML["UDP :52110 Passive\n+ Probe :50000"]
        D_HF["UDP :58090 Scan\n+ :58099 Passive"]
    end

    subgraph Family1["Family 1: BlackBee / ML (LE)"]
        ML_C["UDP :50000\n0x9999 Control"]
        ML_T["TCP :7060\nBoundaryS/E Video"]
        ML_U["UDP :8030\n0x9999 Video + Keepalive"]
    end

    subgraph Family2["Family 2: BebirdTube / HF (BE)"]
        HF_C["UDP :58090\n0x66 Control"]
        HF_V["UDP :58080\n4-Byte Header MJPEG"]
        HF_S["UDP :58098\n0x8606 Sensor/Angle"]
    end

    D_ML --> ML_C
    ML_C --> ML_T
    ML_C --> ML_U

    BLE -.-> D_HF
    D_HF --> HF_C
    HF_C --> HF_V
    HF_C --> HF_S
```

---

## 2. Port & Endpoint Reference Matrix

| Family | Protocol | Port | Direction | Purpose |
|---|---|---|---|---|
| **ML** | UDP | `50000` (`0xC350`) | Client → Device (req/resp) | Binary control commands (`0x9999` header) & legacy `SETCMD`/`RETCMD` key polling |
| **ML** | TCP | `7060` (`0x1B94`) | Client → Device | Framed video stream (`"BoundaryS"` + 32B header + payload + `"BoundaryE"`) |
| **ML** | UDP | `8030` (`0x1F5E`) | Client ↔ Device | Chunked video stream (`0x9999` start/keepalive/stop, 51B packet header) |
| **ML** | UDP | `52110` (`0xCB8E`) | Device → Client (broadcast/unicast) | Passive IP announcement listener (`ResponseMlListener`) |
| **HF** | UDP | `58080` (`0xE2E0`) | Client ↔ Device | Video stream (`20 36` start, `20 37` stop, 4B chunk header + raw JPEG) |
| **HF** | UDP | `58090` (`0xE2EA`) | Client → Device (req/resp & broadcast scan) | Binary control commands (`0x66 <cmd>`) & active Board Info discovery |
| **HF** | UDP | `58098` (`0xE2F2`) | Client ↔ Device | Standalone gyroscope/telemetry stream (`86 06 01/00`, 32–34B `[i16 BE]`) |
| **HF** | UDP | `58099` (`0xE2F3`) | Device → Client (broadcast) | Passive unsolicited Board Info JSON listener (`UdpListenerService`) |
| **HF** | TCP / HTTP | Dynamic (URL) | Client → Device | Optional raw MJPEG stream (`tcp://<ip>:<port>` or `http://<ip>:<port>/...`) |
| **HF** | BLE GATT | `0xFE01` | Client ↔ Device | Device Wi-Fi / board config (`0xFE02` write, `0xFE04` notify) |

---

## 3. Network Topology, Discovery & Auto-Detection

### 3.1 Wi-Fi AP & Station Subnets

Cameras operate in either **SoftAP mode** (camera creates an open/WPA2 Wi-Fi network, typically named `bebird-...` or `xlife-...`) or **Station (STA) mode** (camera joins the user's LAN router after provisioning).

The reference app recognizes the following private IPv4 subnets as direct camera AP networks (`BebirdTube.isDeviceLocalIp`):
- `192.168.4.0/24`
- `192.168.5.0/24` (default HF AP IP: **`192.168.5.1`**)
- `192.168.10.0/24` (default ML AP IP: **`192.168.10.123`**; alternate XZX/HF AP IP: **`192.168.10.1`**)
- `192.168.188.0/24`

> **Routing Note (Linux / macOS / Mobile)**: Because the camera's SoftAP provides no internet gateway, multi-homed hosts (e.g., Ethernet + Wi-Fi, or cellular + Wi-Fi) may route traffic to `192.168.x.x` or broadcast `255.255.255.255` out the wrong interface. Bind UDP/TCP sockets explicitly to the local IPv4 address of the Wi-Fi interface connected to the camera (or use `SO_BINDTODEVICE` on Linux).

### 3.2 Family 1 (ML) Discovery

1. **Passive Announcement Listener (UDP `52110`)**:
   - Bind a UDP socket with `SO_REUSEADDR` to `0.0.0.0:52110`.
   - Read up to 512 bytes per datagram.
   - The **source IP address** (`DatagramPacket.getAddress()`) is adopted as the camera's IP address (`gDeviceIpAddress`), overriding the default `192.168.10.123`. (The payload bytes are logged/ignored by the app.)
2. **Active Probe (UDP `50000`)**:
   - Send `GetRemoteBattery` (`cmd = 0x1017`, 24-byte header) to `<candidate_ip>:50000` (default `192.168.10.123:50000`).
   - A valid 24-byte `0x9999` response confirms an ML device is online. Follow up with `GetBoardInfo` (`cmd = 0x1060`) and `GetRemoteVersion` (`cmd = 0x1002`).

### 3.3 Family 2 (HF) Discovery

The HF family supports three complementary discovery mechanisms:

1. **Active Subnet Broadcast Scan (UDP `58090`, `BebirdTube.StartScan`)**:
   - Open a UDP socket with `SO_BROADCAST = true`, `SO_REUSEADDR = true`, `SO_RCVTIMEO = 500 ms`, bound to the local Wi-Fi IP (ephemeral port).
   - Compute subnet broadcast address (e.g., `192.168.5.255` from interface prefix, or fallback to `<a.b.c>.1` unicast if broadcast fails).
   - Send `BK_START_CONF` (`66 39 01 01`, 4 bytes) to `<broadcast>:58090`.
   - Receive up to **5 UDP datagrams** (max 1024 B each) from the same source IP and concatenate their UTF-8 payload chunks until the last received byte is `'}'` (`0x7D`) or socket times out.
   - Optionally send `66 39 01 00` to `<device_ip>:58090` to stop config broadcast mode.
   - Parse the concatenated string as Board Info JSON (Section 7).
2. **Passive Broadcast Listener (UDP `58099`, `UdpListenerService`)**:
   - Bind a UDP socket with `SO_REUSEADDR` to `0.0.0.0:58099` (`SO_RCVTIMEO = 1500 ms` or blocking).
   - Devices in STA/AP mode periodically broadcast their UTF-8 Board Info JSON (up to 4096 B) to port `58099`.
   - Extract the sender's IP address and parse the JSON payload.
3. **Direct AP Battery Fallback (`BebirdTube.probeBatteryAtDeviceAp`)**:
   - If broadcast packets are dropped by the OS/router while associated with a camera AP, send `BK_GET_BAT_VOLTAGE` (`66 3a`, 2 bytes) directly to `192.168.5.1:58090` (`SO_RCVTIMEO = 500 ms`).
   - A 4-byte response confirms an HF device at `192.168.5.1`; follow up with unicast `GetBoardInfo` (`66 39 01 01`) to `192.168.5.1:58090`.

### 3.4 Recommended Auto-Detection Flow

```
1. Start passive listeners on UDP :58099 (HF) and UDP :52110 (ML) if running in STA/discovery mode.
2. Inspect local Wi-Fi IPv4 address:
   a. Send HF broadcast scan (66 39 01 01) to <subnet_bcast>:58090 (500ms timeout).
   b. In parallel, if on 192.168.5.x, unicast probe 66 3a to 192.168.5.1:58090.
   c. In parallel, if on 192.168.10.x (or default), probe ML 0x1017 to 192.168.10.123:50000
      and HF 66 39 01 01 to 192.168.10.1:58090.
3. First valid response selects ProtocolFamily::Hf(ip, board_info) or ProtocolFamily::Ml(ip).
```

---

## 4. BLE GATT Provisioning & Configuration

Newer HF-family devices advertise over Bluetooth Low Energy to allow Wi-Fi/board configuration before connecting over Wi-Fi (`BluetoothConnector` / `BluetoothScanCallback`).

### 4.1 Advertisement Filtering
- Match peripherals whose advertised device name (`local_name`) starts with `"bebird"` or `"xlife"` (case-insensitive).

### 4.2 GATT Profile

| Role | UUID | Short ID |
|---|---|---|
| **Primary Service** | `0000fe01-0000-1000-8000-00805f9b34fb` | `0xFE01` |
| **Write Characteristic** | `0000fe02-0000-1000-8000-00805f9b34fb` | `0xFE02` |
| **Notify Characteristic** | `0000fe04-0000-1000-8000-00805f9b34fb` | `0xFE04` |
| **Client Characteristic Config (CCCD)** | `00002902-0000-1000-8000-00805f9b34fb` | `0x2902` |

### 4.3 Provisioning & Query Handshake

1. Connect GATT and request **MTU = `512`**.
2. Discover services and locate service `0xFE01` with characteristics `0xFE02` (write) and `0xFE04` (notify).
3. Write a Board Info update command to `0xFE02` (same wire format as UDP `58090` `UpdateBoardInfo`):
   ```
   [0x66, 0x39, 0x01, 0x02] || <UTF-8 JSON bytes> || [0x00]
   ```
   Example payload sent by the app during auto-connect: `{"wifi_5g":false}` →
   `66 39 01 02 7b 22 77 69 66 69 5f 35 67 22 3a 66 61 6c 73 65 7d 00`.
4. Wait **2000 ms** (`Thread.sleep(2000)` in reference app), then enable notifications on `0xFE04` by writing `0x01, 0x00` (`ENABLE_NOTIFICATION_VALUE`) to its CCCD (`0x2902`).
5. **Notification Chunk Reassembly**:
   - The device streams its Board Info JSON back across one or more notifications on `0xFE04`, NUL-terminated.
   - Start accumulating when a chunk begins with `'{'` (`0x7B`).
   - Append subsequent chunks until a chunk has `len >= 2` and `chunk[len - 2] == '}'` (`0x7D`) (indicating `...}\0`).
   - Strip trailing `0x00` and parse as UTF-8 Board Info JSON (typically includes SSID/credentials or mode metadata).

---

## 5. Protocol Family 1 — BlackBee / "ML" Native SDK

Implemented in `libBBCameraLibs.so` (`SDK v2.0.2`).

### 5.1 Wire Conventions
- **Byte order**: All multi-byte integers (`u16`, `u32`, `i32`) are **little-endian**.
- **Magic**: `0x9999` (bytes `99 99`) for all UDP control (`50000`) and UDP video (`8030`) packets.
- **Sequence counter**: Global monotonic `u32` (`cmdSendIndex`), incremented on every control request.

---

### 5.2 UDP Control Protocol (Port `50000`)

#### Packet Header (24 bytes / `0x18`, Little-Endian)

```
 0                   1                   2                   3
 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|          magic = 0x9999       |            cmd (u16)          |  +0x00
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                           seq (u32)                           |  +0x04
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                     param_or_result (u32)                     |  +0x08
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                       payload_len (u32)                       |  +0x0C
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                         extra0 (u32)                          |  +0x10
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                         extra1 (u32)                          |  +0x14
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                   payload [payload_len bytes]                 |  +0x18..
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
```

| Offset | Size | Type | Field | Notes |
|---|---|---|---|---|
| `+0x00` | 2 | `u16 LE` | `magic` | Always `0x9999` |
| `+0x02` | 2 | `u16 LE` | `cmd` | Command ID (echoed in response) |
| `+0x04` | 4 | `u32 LE` | `seq` | Request sequence number (`cmdSendIndex++`). Response matching checks `resp.magic == 0x9999 && resp.cmd == req.cmd && resp.seq == req.seq` (some commands check only `magic` and `cmd`). |
| `+0x08` | 4 | `u32 LE` | `param_or_result` | Request argument or response return value / status / checksum |
| `+0x0C` | 4 | `u32 LE` | `payload_len` | Byte length of trailing payload (0 for header-only packets) |
| `+0x10` | 4 | `u32 LE` | `extra0` | Secondary response field (used by `0x1017` `GetRemoteBattery2`) |
| `+0x14` | 4 | `u32 LE` | `extra1` | Reserved (`0`) |
| `+0x18` | `N` | `[u8]` | `payload` | Optional payload of `payload_len` bytes |

#### Default Socket Settings & Retries
- Default (`udp_open_socket`): `SO_RCVTIMEO = 200 ms`, `SO_SNDTIMEO = 100 ms`, up to **3 attempts** (resend on timeout).
- Custom timeout (`udp_open_socket_timeout(timeout_ms)`): `SO_RCVTIMEO = timeout_ms`, `SO_SNDTIMEO = 100 ms`.

#### Command Reference Table

| `cmd` (Hex) | Name | Request `param` / Payload | Timeout / Retries | Response Semantics |
|---|---|---|---|---|
| `0x1002` | `GetRemoteVersion` | `param = 0`, no payload | 200 ms / 3 | `resp.param` as `i32` (`> 0 ? val : 0`, firmware version integer) |
| `0x1010` | `SetApParams` | `param = 0`, **65-byte payload** (see below) | 200 ms / 3 | `resp.param` as `i32` (`0` = fail, non-zero = success) |
| `0x1011` | `ClearApParams` | `param = 0`, no payload | 200 ms / 3 | `resp.param` as `i32` |
| `0x1015` | `GetCameraPwm` | `param = 0`, no payload | 200 ms / 3 | `resp.param` as `i32` (LED brightness PWM `0..=100`, `< 0` on error) |
| `0x1016` | `SetCameraPwm` | `param = pwm` (`0..=100`), no payload | 200 ms / 3 | `resp.param` as `i32` |
| `0x1017` | `GetRemoteBattery` / `GetRemoteBattery2` | `param = 0`, no payload | 200 ms / 3 | `resp.param` = battery word; `resp.extra0` = secondary telemetry (see below) |
| `0x1019` | `SetDevicePowerOff` | `param = 0`, no payload | 200 ms / 3 | Powers off device; `resp.param` |
| `0x101A` | `SendGetSSIDList` | `param = arg` (`0` = scan, non-zero = cached/mode), no payload | **6000 ms** / `3` if `arg==0` else `1` | `resp.payload[0..payload_len]` (UTF-8 SSID list) |
| `0x101C` | `GetToothCleanLed` (`GetPwmStatus`) | `param = 0`, no payload | 200 ms / 3 | `resp.param` packs 4 LED bytes (see below) |
| `0x101D` | `SetToothCleanLed` (`SetPwmStatus`) | `param` packs 4 LED bytes (see below) | 200 ms / 3 | `resp.param` as `i32` |
| `0x1030` | `SendGetWiFiState` | `param = 0`, no payload | **1200 ms** / 3 | `resp.payload[0..payload_len]` (UTF-8 Wi-Fi state) |
| `0x1051` | `SendUpdateFirmware` | `param = 0`, **134-byte payload** (see below) | **800 ms** / 5–10 | `resp.param`: `1` = OK, `2` = busy (sleep 500 ms & retry), `0` = fail |
| `0x1052` | `SetUTLevel` | `param = level` (ultrasonic tooth cleaner level), no payload | 200 ms / 3 | `resp.param` as `i32` |
| `0x1053` | `GetUTLevel` | `param = 0`, no payload | 200 ms / 3 | `resp.param` as `i32` |
| `0x1054` | `SetTweezerStatus` | `param = status` (`1` = open, `2` = close), no payload | 200 ms / 3 | `0` on success, `< 0` on error |
| `0x1058` | `SetAging` | `param = if enable == 1 { 0xFF } else { 0x00 }` | 200 ms / 3 | `resp.param` as `i32` |
| `0x1059` | `GetAging` | `param = 0`, no payload | 200 ms / 3 | `resp.param` as `i32` |
| `0x1060` | `GetBoardInfo` | `param = 0`, no payload | 200 ms / 3 | `resp.payload[0..payload_len]` UTF-8 JSON; verified via XOR checksum in `resp.param` |
| `0x1061` | `SetBoardInfo` | `param = xor_fold(json)`, `payload = json` (1..=1024 B) | 200 ms / 3 | `resp.param > 0` indicates success |

#### Detailed Payload Formats

1. **`0x1010` `SetApParams` (65 bytes / `0x41`, `payload_len = 65`)**:
   - `+0x00` (`u8`): `mode` (AP/STA mode flag)
   - `+0x01..+0x21` (`[u8; 32]`): `ssid` — zero-padded, NUL-terminated UTF-8 string (max 31 chars)
   - `+0x21..+0x41` (`[u8; 32]`): `password` — zero-padded, NUL-terminated UTF-8 string (max 31 chars)

2. **`0x1017` `GetRemoteBattery` / `GetRemoteBattery2`**:
   - **`resp.param` (`+0x08`)**:
     - `charging = ((resp.param >> 16) & 1) != 0`
     - `voltage_mv = resp.param & 0xFFFF` (millivolts)
     - Native SDK quick percentage (`GetRemoteBattery` helper): `((voltage_mv - 3500) as f32 / 500.0) * 100.0` (clamped `0..=100`).
     - App-level (`ConnectAndScanEntity.connectML`):
       - Applies downward-only spike smoothing after 2 readings: ignores upward jumps (`v > last`) and drops where `13 <= last - v <= 23` mV.
       - Converts `voltage_mv` via `DevicePowerEntity.getPowerByPressur(mv)` (see Section 6.3).
   - **`resp.extra0` (`+0x10`)** (returned as `result[1]` in `GetRemoteBattery2`):
     - If `(resp.extra0 & 0x1_0000) != 0`: valid value is `(resp.extra0 & 0xFFFF) as i32` (pre-computed percentage or secondary sensor).
     - Otherwise: `-1` (unavailable; fall back to `voltage_mv` in `resp.param`).

3. **`0x101C` / `0x101D` `GetToothCleanLed` / `SetToothCleanLed`**:
   - Packs four 8-bit LED values into a single `u32`:
     ```rust
     let packed: u32 = ((led_wb as u32) << 24)
         | ((led_w as u32) << 16)
         | ((led_b as u32) << 8)
         | (led_cam as u32);
     ```
   - `led_cam` (bits 0..7): camera LED; `led_b` (bits 8..15): blue LED; `led_w` (bits 16..23): white LED; `led_wb` (bits 24..31): warm/white-blue LED.

4. **`0x1051` `SendUpdateFirmware` (134 bytes / `0x86`, `payload_len = 134`)**:
   - `+0x00` (`u32 LE`): `server_ip` (IPv4 address in network/raw `u32` as passed to `inet_ntoa`)
   - `+0x04` (`u16 LE`): `server_port`
   - `+0x06..+0x86` (`[u8; 128]`): NUL-terminated ASCII URL formatted as `url://<ip_dotted_quad>/<path>`
   - Retry behavior: Socket timeout `800 ms`. On `resp.param == 2` (device busy), sleep `500 ms` and retry up to 5–10 times.

5. **`0x1060` / `0x1061` `GetBoardInfo` / `SetBoardInfo` Checksum**:
   - Payload length must be `1..=1024` bytes.
   - The checksum stored in `param` (`+0x08`) is the **bitwise XOR of all payload bytes** (equivalent to XORing a 1024-byte zero-padded buffer, since `x ^ 0 == x`):
     ```rust
     pub fn ml_board_info_checksum(payload: &[u8]) -> u32 {
         payload.iter().fold(0u8, |acc, &b| acc ^ b) as u32
     }
     ```
   - On `GetBoardInfo`, reject the response if `resp.payload_len == 0 || resp.payload_len > 1024` or `ml_board_info_checksum(&payload) != (resp.param & 0xFF)`.

---

### 5.3 Legacy Remote Key Polling (`SETCMD`/`RETCMD`)

Used by `libBBCmdGetRemoteKey` on **UDP port `50000`** to detect physical button presses on older ML devices.

#### Request (18 bytes)

| Offset | Size | Value / Field |
|---|---|---|
| `+0x00` | 6 | ASCII `"SETCMD"` (`53 45 54 43 4D 44`) |
| `+0x06` | 4 | `seq: u32 LE` (`cmdSendIndex++`) |
| `+0x0A` | 2 | `cmd: u16 LE = 0x0090` |
| `+0x0C` | 2 | `len: u16 LE = 0x0004` |
| `+0x0E` | 4 | `0x00000000` (4 zero bytes) |

#### Response (`>= 19` bytes)

| Offset | Size | Value / Field |
|---|---|---|
| `+0x00` | 6 | ASCII `"RETCMD"` (`52 45 54 43 4D 44`) |
| `+0x06` | 4 | `seq: u32 LE` |
| `+0x0A` | 2 | `cmd: u16 LE` (must equal `0x0090`) |
| `+0x0C` | 3 | Header/status bytes |
| `+0x0F` | 1 | `key_val: u8` |
| `+0x10` | 2 | Padding / reserved |
| `+0x12` | 1 | `press_cnt: u8` |

> **Edge Detection**: The SDK stores `last_press_cnt` (initialized to `1000`). A key event (`key_val`) is only reported when `press_cnt != last_press_cnt`, preventing duplicate triggers when polling continuously.

---

### 5.4 Dual-Transport Video Streaming (TCP `7060` & UDP `8030`)

When `BlackBeeCamera::startPreview()` is called, the native SDK spawns **both** a TCP receiver thread (port `7060`) and a UDP receiver thread (port `8030`) concurrently, feeding decoded frames into a shared ring queue (`bb_queue`). Depending on firmware, the camera streams over one of the two transports.

#### A. TCP Video Stream (Port `7060`)

- **Socket options**: Connect timeout `3 s`, `SO_RCVTIMEO = 3 s`, `SO_RCVBUF = 102400` (`0x19000`), `SO_SNDBUF = 102400` (`0x19000`).
- **Stream framing**: Continuous byte stream delimited by 9-byte ASCII markers:
  ```
  "BoundaryS" (9 bytes: 42 6f 75 6e 64 61 72 79 53)
  <32-byte Frame Header (LE)>
  <payload_len bytes of video/audio payload>
  "BoundaryE" (9 bytes: 42 6f 75 6e 64 61 72 79 45)
  ```
- **Max frame buffer**: `1,572,864` bytes (`0x180000`, 1.5 MiB).

##### 32-Byte (`0x20`) TCP Frame Header (Little-Endian)

| Offset | Size | Type | Field | Notes |
|---|---|---|---|---|
| `+0x00` | 1 | `u8` | `reserved0` | — |
| `+0x01` | 1 | `u8` | `frame_type` | `0` = video, `1` = audio/other; any other value is rejected |
| `+0x02` | 1 | `u8` | `video_format` | When `frame_type == 0`: if `0`, coerced to `1` (MJPEG); `3` = H.264/inter-frame (never dropped on queue pressure) |
| `+0x03` | 1 | `u8` | `reserved1` | — |
| `+0x04` | 4 | `u32 LE` | `payload_len` | Must be `> 0` and equal `(boundary_end - boundary_start_after_marker) - 0x20` |
| `+0x08` | 4 | `u32 LE` | `reserved2` | — |
| `+0x0C` | 4 | `u32 LE` | `frame_seq` | Frame sequence / timestamp |
| `+0x10` | 4 | `u32 LE` | `reserved3` | — |
| `+0x14` | 4 | `u32 LE` | `gyro_raw` | Raw 32-bit gyro/accelerometer word (Section 5.6) |
| `+0x18` | 4 | `u32 LE` | `width` | Frame width in pixels (valid when `frame_type == 0`) |
| `+0x1C` | 4 | `u32 LE` | `height` | Frame height in pixels (valid when `frame_type == 0`) |

##### TCP Frame Validation & Trimming (`decode_one_frame`)
1. If `frame_type == 0`: deobfuscate payload (Section 5.5).
2. If `video_format == 1` (MJPEG):
   - Verify SOI `FF D8` at `payload[0..2]`.
   - Scan the final 16 bytes (`payload[payload_len - 16 .. payload_len]`) for EOI `FF D9` to strip trailing zero/alignment padding (`trim` bytes removed after `FF D9`).

---

#### B. UDP Video Stream (Port `8030`)

- **Start / Keepalive packet (24 bytes)**:
  ```
  99 99 01 00  00 00 00 00  00 00 00 00  00 00 00 00  00 00 00 00  00 00 00 00
  ```
  Sent immediately on stream start, and **resent whenever `now_ms - last_send_ms >= 601`** (`0x259` ms).
- **Stop packet (24 bytes)**:
  ```
  99 99 02 00  00 00 00 00  00 00 00 00  00 00 00 00  00 00 00 00  00 00 00 00
  ```
- **Receive buffer**: Read up to `3072` bytes (`0xC00`) per datagram.

##### 51-Byte (`0x33`) UDP Video Packet Header (Little-Endian)

| Offset | Size | Type | Field | Notes |
|---|---|---|---|---|
| `+0x00` | 2 | `u16 LE` | `magic` | Must be `0x9999` |
| `+0x02` | 2 | `u16 LE` | `pkt_type` | Must be `0x0003` (video data chunk) |
| `+0x04` | 4 | `u32 LE` | `reserved0` | — |
| `+0x08` | 4 | `u32 LE` | `gyro_raw` | Raw 32-bit gyro/accelerometer word (Section 5.6) |
| `+0x0C` | 4 | `u32 LE` | `reserved1` | — |
| `+0x10` | 4 | `u32 LE` | `is_plain` | `0` = obfuscated with `encode_index`; non-zero = unobfuscated |
| `+0x14` | 4 | `u32 LE` | `reserved2` | — |
| `+0x18` | 1 | `u8` | `video_format` | `1` = MJPEG, `3` = H.264/non-droppable |
| `+0x19` | 4 | `u32 LE` | `frame_seq` | Monotonic frame identifier |
| `+0x1D` | 4 | `u32 LE` | `frame_total_size` | Total reassembled frame byte length (max 1 MiB) |
| `+0x21` | 2 | `u16 LE` | `pkt_idx` | **1-based** chunk index (`1..=pkt_total`) |
| `+0x23` | 2 | `u16 LE` | `pkt_total` | Total chunks in this frame (max `1024`) |
| `+0x25` | 2 | `u16 LE` | `chunk_len` | Byte length of chunk payload in this packet |
| `+0x27` | 4 | `u32 LE` | `timestamp` | Frame timestamp / metadata |
| `+0x2B` | 4 | `u32 LE` | `reserved3` | — |
| `+0x2F` | 4 | `u32 LE` | `encode_seed` | Seed passed to `encode_index(seed, frame_total_size)` |
| `+0x33` | `chunk_len` | `[u8]` | `chunk_data` | Raw chunk bytes |

##### Dynamic Chunk Stride (MTU Adaptation) & Reassembly
- Default chunk stride is **`2900` bytes** (`0xB54`).
- If a received UDP datagram has total length:
  - `1439` (`0x59F`) → candidate stride `1388` (`1439 - 51`)
  - `1441` (`0x5A1`) → candidate stride `1390` (`1441 - 51`)
  - `2951` (`0xB87`) → candidate stride `2900` (`2951 - 51`)
  and `candidate_stride != current_stride` for **3 consecutive packets** (`count > 2`), update `current_stride = candidate_stride`.
- The receiver maintains **2 concurrent 1 MiB reassembly slots** (double-buffered by `frame_seq`, each with a 1024-byte received-chunk bitmap) to tolerate out-of-order packets across adjacent frame boundaries.
- Each valid packet copies `chunk_data[0..chunk_len]` into `slot.buf[(pkt_idx - 1) * current_stride ..]`.
- When all `pkt_total` chunks (`1..=pkt_total`) have arrived:
  - If `is_plain == 0`, apply UDP deobfuscation (Section 5.5) using `encode_seed` and `frame_total_size`.
  - If `video_format == 1` (MJPEG), verify `FF D8` and trim trailing padding after `FF D9`.

---

### 5.5 Payload Deobfuscation

Family 1 cameras invert (`XOR 0xFF`) **a single byte** of every obfuscated video frame:

- **TCP Stream (`7060`, `frame_type == 0`)**:
  ```rust
  pub fn deobfuscate_ml_tcp(frame: &mut [u8]) {
      if !frame.is_empty() {
          let mid = frame.len() >> 1;
          frame[mid] ^= 0xFF;
      }
  }
  ```

- **UDP Stream (`8030`, when `is_plain == 0`)**:
  Exact port of `encode_index(uint32_t seed, uint32_t len)` from `libBBCameraLibs.so`:
  ```rust
  pub fn ml_udp_encode_index(seed: u32, len: u32) -> usize {
      let odd_bonus = (!len) & 1; // 1 if len is even, 0 if len is odd
      let idx = (((len ^ seed).wrapping_add(len).wrapping_add(odd_bonus)) ^ len) % len;
      idx as usize
  }

  pub fn deobfuscate_ml_udp(frame: &mut [u8], seed: u32) {
      if !frame.is_empty() {
          let idx = ml_udp_encode_index(seed, frame.len() as u32);
          frame[idx] ^= 0xFF;
      }
  }
  ```

---

### 5.6 Gyroscope & Orientation Decoding

`BlackBeeCamera::getDegree()` decodes the 32-bit `gyro_raw` field (from TCP `+0x14` or UDP `+0x08`) into **radians** (Java multiplies by `180.0 / PI = 57.29577951308232` to obtain degrees).

The top two bits `(gyro_raw >> 30)` select the encoding mode:

1. **Mode `0b11` (`(raw >> 30) == 3`)** — Direct millidegrees with `+100.0` rad offset flag:
   ```
   millideg = (raw & 0x3FFF_FFFF) as f32
   radians  = ((millideg / 1000.0) as f64 / 180.0 * PI + 100.0) as f32
   ```
2. **Mode `0b10` (`(raw >> 30) == 2`)** — Direct millidegrees:
   ```
   millideg = (raw & 0x3FFF_FFFF) as f32
   radians  = ((millideg / 1000.0) as f64 / 180.0 * PI) as f32
   ```
3. **Mode `0b0x` (`(raw >> 31) == 0`)** — Packed 3 × 10-bit XYZ accelerometer:
   - Sentinel values: if `raw == 0 || raw == 0x0001_0001`, return `-1.0` (no valid angle).
   - Unpack:
     - `x = (raw & 0x3FF) as i32`
     - `y = ((raw >> 10) & 0x3FF) as i32`
     - `z = ((raw >> 20) & 0x3FF) as i32`
   - Fold magnitudes (`0..=512`):
     - `x_mag = if x > 511 { 1024 - x } else { x } as f64`
     - `y_mag = if y > 511 { 1024 - y } else { y } as f64`
     - `z_mag = if (z & 0x200) != 0 { 1024 - z } else { z } as f64`
   - Deadzone: if `x_mag < 64.0 && y_mag < 64.0`, hold and return the previous filtered angle.
   - Compute angle in `[0, 2π)`:
     - `mut angle = (y_mag / x_mag).atan()` (with `x_mag == 0.0` yielding `π/2`)
     - `if x >= 513 { angle = PI - angle; }`
     - `if y >= 513 { angle = 2.0 * PI - angle; }`
   - Jitter filter:
     - `threshold = if z_mag < 25.0 { 0.04 } else { 0.009 }` (radians)
     - If `(angle - last_angle).abs() > threshold`, update `last_angle = angle`; else return `last_angle`.

---

## 6. Protocol Family 2 — BebirdTube / "HF" (Beken / Heifeng)

Implemented in `com.blackbee.libbb.BebirdTube`, `StreamSelfLiu`, and `StreamSelfLiu40`.

### 6.1 Wire Conventions
- **Byte order**: Multi-byte binary responses (`GetBatteryVoltage` `i32`, `GetAngle` `[i16]`) are **big-endian** (Java `ByteBuffer` default).
- **Command prefixes**:
  - `0x20` (`20 36` / `20 37`): Video stream control on UDP `58080`.
  - `0x66`: Device control & query commands on UDP `58090` (and `66 39 01 02` on BLE GATT `0xFE02`).
  - `0x86`: Sensor channel control (`86 06 01` / `86 06 00`) on UDP `58098`.
- **String payloads**: UTF-8, **NUL-terminated** (`0x00` appended on wire).

---

### 6.2 UDP Control Protocol (Port `58090`)

- **Socket configuration**: Persistent UDP socket to `<device_ip>:58090`, `SO_RCVTIMEO = 500 ms` (or `1500 ms` during `probeBatteryAtDeviceAp()`), receive buffer `4096` bytes.
- **`GetBoardInfo` (`66 39 01 01`) reassembly quirk**: `BebirdTube.GetBoardInfo()` sends `66 39 01 01` and reads up to 5 packets until the buffer ends with `'}'` (`0x7D`), ignoring spurious short packets (`len < 5 && last_byte != '}'`). It does **not** send `66 39 01 00` after receiving JSON.
- **`GetBatteryVoltage` (`66 3A`) retry quirk**: `ConnectAndScanEntity` retries once after sleeping `500 ms` (or `1000 ms` in full-device mode) when the first `GetBatteryVoltage()` fails/times out (`"休眠后再次获取1"`), and `probeBatteryAtDeviceAp()` uses a `1500 ms` receive timeout.

#### Complete Command Reference Table

| Hex Command | Name | Request Wire Format | Response Wire Format |
|---|---|---|---|
| `66 38` | `StartOTA` | `66 38 <url_utf8> 00` | None (fire-and-forget) |
| `66 39 01 01` | `GetBoardInfo` / `StartScan` | `66 39 01 01` (4B; `GetBoardInfo2` sends `66 39 01 01 00`) | 1–5 UDP packets of UTF-8 JSON; concatenate until trailing `'}'` (`0x7D`) |
| `66 39 01 00` | `StopScan` | `66 39 01 00` (4B) | None |
| `66 39 01 02` | `UpdateBoardInfo` | `66 39 01 02 <json_utf8> 00` | Ack packet (1+ bytes) or timeout |
| `66 39 02` | `GetApList` | `66 39 02` (3B) | Multiple UTF-8 packets concatenated until `SO_RCVTIMEO` |
| `66 39 03` | `ConnectAP` | `66 39 03 <save:0x00\|0x01> <creds_utf8> 00` | None (device switches to STA mode) |
| `66 39 04` | `ForgetAP` | `66 39 04 <ssid_utf8> 00` | None |
| `66 39 05` | `GetConnectedAP` | `66 39 05` (3B) | Single UTF-8 string packet |
| `66 39 06` | `GetSelfAP` | `66 39 06` (3B) | Single UTF-8 string packet |
| `66 3A` | `GetBatteryVoltage` | `66 3A` (2B) | **4 bytes: `i32 BE`** (see Section 6.3) |
| `66 3B` | `SetCameraEffect` | `66 3B <effect:u8>` (3B) | None |
| `66 3C` | `SetCameraBrightness` | `66 3C <val:i8>` (3B): `0..=100` set; `-1` (`0xFF`) commit/save; `-2` (`0xFE`) query | When querying (`-2`): 1-byte `i8` current brightness (`0..=100`, `-1` on error) |
| `66 3D` | `StartAP` | `66 3D` (2B) | Ack / `0` or `-1` |
| `66 3E` | `Reboot` | `66 3E` (2B) | None (device reboots) |
| `66 3F` | `TriggerLed` | `66 3F <b1:u8> <b2:u8>` (4B): `(0, 1)` = camera LED ON; `(0, 0)` = LED OFF | None |
| `66 40` | `TriggerTweezers` | `66 40 <action:i8>` (3B): `1` = open, `2` = close, `-2` (`0xFE`) = query status | 1-byte `i8` status (`1` = open, `2` = closed, `-1` on error) |
| `66 41` | `TriggerReliability` | `66 41 <val:u8>` (3B) | 1-byte reply (`-1` on error) |
| `66 42` | `TriggerResetDefault` | `66 42` (2B) | Factory-resets board config |
| `66 45` | `SetMcuMotorSpeed` | `66 45 <speed:u8>` (3B, `0..=100`) | Ack / status |
| `66 46` | `TriggerEBrushData` | `66 46 <data_utf8> 00` | Sequence of UTF-8 packets until `SO_RCVTIMEO` |
| `66 55` | `openDisinf` | `66 55 <enable:0x00\|0x01>` (3B) | None (toggles UV disinfection LED) |
| `66 56` | `checkMagneto` | `66 56 <enable:0x00\|0x01>` (3B) | None (Hall/magnetometer check) |
| `66 72 AB` | `changeMachW30` (stop/alt) | `66 72 AB 00` (4B) | None (W30 electric device control) |
| `66 72 AA` | `changeModeW30` / `changeMachW30(0xAA, v)` | `66 72 AA <mode:u8>` (4B) | None (W30 mode select) |
| `66 72 A3` | `changePowerW30` | `66 72 A3 <power:u8>` (4B) | None (W30 power level) |
| `66 73 00` | `getW30DeviceInfo` | `66 73 00` (3B) | **16-byte** raw status array `[u8; 16]` |

> **Brightness Persistence Quirk (`66 3C`)**: During a slider drag, the reference app sends `66 3C <0..=100>` continuously for live preview, and sends **`66 3C FF` (`-1`)** on pointer release to commit the value. Sending `66 3C FE` (`-2`) queries the current brightness (returns 1 byte).

---

### 6.3 Battery Voltage & Percentage Decoding

`GetBatteryVoltage` (`66 3A`) returns a **big-endian signed 32-bit integer** (`raw: i32`):

```rust
let status = (raw >> 16) & 0xFFFF;
let value  = raw & 0xFFFF;
```

| `status` (`raw >> 16`) | Meaning |
|---|---|
| `0` or `1` | Normal / discharging |
| `2` or `3` | Charging |
| `4` | Disconnected / error / invalid |

#### Interpreting `value` (`raw & 0xFFFF`)
- **Direct percentage mode**: Newer HF firmware reports `0..=100` directly in `value`.
  - **Firmware `1.0.46` quirk**: If `board_info.firmware == "1.0.46"`, scale percentage by `(value as f32 / 0.85).min(100.0)`.
- **Millivolt mode** (values `> 100`, typically `3300..=4200` mV, also used by Family 1 ML `0x1017`):
  `DevicePowerEntity.getPowerByPressur(mv: i32) -> i32` uses linear curves by product ID (rounded down with `BigDecimal::ROUND_DOWN`, clamped to `0..=100`):
  - Product ID `"13"` (Note3): `(mv - 3700) as f32 / 3.0` (`3700 mV = 0%`, `4000 mV = 100%`)
  - Product ID `"11"` (R3): `(mv - 3600) as f32 / 3.0` (`3600 mV = 0%`, `3900 mV = 100%`)
  - Default (all other models): `(mv - 3400) as f32 / 6.0` (`3400 mV = 0%`, `4000 mV = 100%`)

#### HF Battery Smoothing Hysteresis (`ConnectAndScanEntity`)
When discharging, the reference app prevents UI jitter from transient voltage sags by smoothing downward drops (`delta = prev - current`, `giveUpTimesBB` hold counter):
- `delta <= 0`: ignored while discharging (only rises when charging).
- `1..=3%`: accepted immediately.
- `4..=5%`: accepted immediately, then next `5` polls are held/ignored.
- `6..=40%`: stepped down by `3%` (`prev - 3`), then next `4` polls are held/ignored.
- `> 40%`: ignored as a glitch/spike.

---

### 6.4 Video Streaming (UDP `58080`, TCP & HTTP MJPEG)

#### A. UDP Video Stream (Default — Port `58080`)

- **Socket options**:
  - `SO_RCVBUF = 524,288` bytes (`512 KiB`)
  - `SO_RCVTIMEO = 500 ms`
  - `IP_TOS = 0x10` (`IPTOS_LOWDELAY`)
  - Max single datagram: `4096` bytes (`CHUNK_MAX_LENGTH`)
  - Max reassembled JPEG frame: `524,288` bytes (`512 KiB`, `FRAME_MAX_LENGTH`)
- **Start Video**: Send `20 36` (2 bytes) to `<device_ip>:58080`.
- **Stop Video**: Send `20 37` (2 bytes) to `<device_ip>:58080`.

##### 4-Byte UDP Video Chunk Header

```
 0                   1                   2                   3
 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|  frame_id(u8) | end/angle_hi  |  pkt_idx(u8)  |  angle_lo(u8) |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                 Raw JPEG Chunk [pkt_len - 4 bytes]            |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
```

| Byte | Field | Description |
|---|---|---|
| `0` | `frame_id` | Wrapping 8-bit frame counter (`0..=255`). All packets of a frame share the same `frame_id`. |
| `1` | `end_or_angle_hi` | `0x00` = intermediate chunk; **`> 0x00` = final chunk of frame** (also carries high byte/flag of inline angle). |
| `2` | `pkt_idx` | **1-based** chunk index (`1, 2, 3, ...`). |
| `3` | `angle_lo` | Low byte of inline rotation angle (meaningful when `byte[1] > 0`). |
| `4..` | `chunk_data` | Raw JPEG bytes (no obfuscation). |

##### Reassembly Rules (`BebirdTube.Get1Frame`)
1. On receiving `pkt_idx == 1`:
   - Start a new frame with `current_frame_id = byte[0]` and `first_chunk_len = pkt_len - 4`.
   - Copy `chunk_data` to `frame_buf[0..first_chunk_len]` and mark bit `0` in `received_chunks`.
2. On subsequent packets where `byte[0] == current_frame_id` and `pkt_idx >= 1`:
   - Write offset is `offset = (pkt_idx as usize - 1) * first_chunk_len`.
   - Copy `chunk_data` (`chunk_len = pkt_len - 4`) to `frame_buf[offset .. offset + chunk_len]`.
   - Mark bit `pkt_idx - 1` in `received_chunks`.
3. When `byte[1] > 0` (final packet):
   - Record `total_packets = pkt_idx` and `frame_len = offset + chunk_len`.
   - **Truncated EOI Quirk**: If `chunk_len == first_chunk_len`, firmware occasionally drops the final `0xD9` byte of JPEG EOI; append `0xD9` at `frame_buf[frame_len]` and increment `frame_len += 1`.
   - Decode inline rotation angle (below).
4. **Completion & Validation**:
   - Frame is complete when `end_seen` is true **and** all bits `0 .. total_packets` are set in `received_chunks`.
   - Locate JPEG SOI `FF D8` and EOI `FF D9` within `frame_buf[0..frame_len]` and slice `frame_buf[soi..=eoi + 1]`.

##### Inline Rotation Angle Decoding (when `byte[1] > 0`)

Controlled by `board_info.float_angle` (boolean, default `false`):

```rust
pub fn decode_hf_inline_angle(end_or_angle_hi: u8, angle_lo: u8, float_angle: bool) -> f32 {
    if float_angle {
        // 0x0F is a sentinel indicating "end-of-frame with high byte == 0"
        let hi = if end_or_angle_hi != 0x0F {
            (end_or_angle_hi as u16) << 8
        } else {
            0
        };
        let raw = hi + (angle_lo as u16);
        (raw as f32) / 10.0 // degrees (tenths of a degree, 0.0..=359.9)
    } else {
        let base = angle_lo as f32;
        if end_or_angle_hi == 2 {
            base + 256.0 // degrees (0..=359)
        } else {
            base
        }
    }
}
```

#### B. Optional TCP & HTTP Raw MJPEG Streams
`BebirdTube` also accepts `tcp://<ip>:<port>` and `http://<ip>:<port>/<path>` URLs. In both modes it reads directly from the TCP/HTTP `InputStream` into the `512 KiB` frame buffer and scans for raw JPEG `FF D8` (SOI) through `FF D9` (EOI) boundaries without any 4-byte chunk header.

---

### 6.5 Standalone Sensor & Angle Channel (UDP `58098`)

Some HF models stream high-rate orientation and telemetry over a dedicated UDP port (`58098`):

- **Enable sensor stream**: Send `86 06 01` (3 bytes) to `<device_ip>:58098`.
- **Disable sensor stream**: Send `86 06 00` (3 bytes) to `<device_ip>:58098`.
- **Receive packets**:
  - Datagram length must be **`>= 32` bytes** (typically `34` bytes = 17 `i16` values).
  - Parse payload as an array of **big-endian signed 16-bit integers** (`s: [i16; N]`, `N >= 16`):

| Short Index | Byte Offset | Meaning |
|---|---|---|
| `s[9]` | `+0x12..+0x14` | Rotation angle in integer degrees (`0..=359`) |
| `s[13]` | `+0x1A..+0x1C` | Auxiliary telemetry field 0 (`eyeHandler.what`) |
| `s[14]` | `+0x1C..+0x1E` | Auxiliary telemetry field 1 (`eyeHandler.arg1`) |
| `s[15]` | `+0x1E..+0x20` | Auxiliary telemetry field 2 (`eyeHandler.arg2`) |
| `s[16]` | `+0x20..+0x22` | Optional auxiliary telemetry field 3 (present if `N >= 17`, else `-1`) |

- **Sensor Watchdog**: If **50 consecutive** reads fail or time out, restart the sensor stream:
  `ToggleAngle(0)` (`86 06 00`) → sleep `20 ms` → `ToggleAngle(1)` (`86 06 01`).

---

### 6.6 Hardware Quirks, Watchdogs & Firmware Workarounds

Reimplementing these workarounds is essential for reliable streaming across real hardware:

1. **Video Stream Watchdog (`StreamSelfLiu` / `StreamSelfLiu40`)**:
   - Before first frame received: if no complete frame arrives within **`2000 ms`**, restart stream.
   - After first frame received: if no complete frame arrives within **`5000 ms`**, restart stream.
   - Restart sequence: send `StopVideo` (`20 37`) → sleep **`100 ms`** → send `StartVideo` (`20 36`).

2. **BK7252N YUV Byte-Shift Bug Recovery (`StreamSelfLiu40`)**:
   - On devices where `board_info.soc == "BK7252N"`, the camera sensor DMA occasionally starts misaligned by 1 byte, producing severe green/magenta chroma artifacts.
   - On the **first 2 decoded frames** of a session, run `detect_yuv_byte_shift(rgb_image)`:
     - Sample the **central 50% crop** (`x ∈ [W/4, 3W/4)`, `y ∈ [H/4, 3H/4)`), optionally subsampled (e.g., stride 4–8 px for speed).
     - Convert each RGB pixel to BT.601 Y, U, V:
       - `Y =  0.299*R + 0.587*G + 0.114*B`
       - `U = -0.169*R - 0.331*G + 0.500*B + 128.0`
       - `V =  0.500*R - 0.419*G - 0.081*B + 128.0`
     - Compute `var_y`, `var_u`, `var_v`, and Pearson correlation `corr_uv = cov(U, V) / sqrt(var_u * var_v)`.
     - Byte-shift is detected if **all 4 conditions hold**:
       ```
       var_u > 600.0
       && var_v > 600.0
       && (var_u + var_v) > 1.2 * var_y
       && corr_uv > 0.75
       ```
     - If triggered (once per session): execute `StopVideo` (`20 37`) → sleep **`50 ms`** → `StartVideo` (`20 36`).

3. **Firmware `>= 4.0` LED & Delayed Lens Close Sequencing**:
   - On HF devices running `4.x` firmware, explicitly turn the camera LED on (`TriggerLed(0, 1)` = `66 3F 00 01`) after `StartVideo`, and turn it off (`TriggerLed(0, 0)` = `66 3F 00 00`) when closing preview.
   - The official app keeps the video stream alive for a **10-second** grace period (`CountDownTimer(10_000, 1_000)`) after exiting the preview UI to avoid cold-starting the camera sensor on quick re-entry.

4. **Firmware `4.0.24` TX Power Calibration**:
   - If `board_info.firmware.starts_with("4.0.24")` and `board_info.wifi_power != [17, 15, 14, 6]`, the reference app sends `UpdateBoardInfo("{\"wifi_power\":[17,15,14,6]}")` via `66 39 01 02`.

---

## 7. Board Info JSON Schema

Both protocol families store device metadata as a UTF-8 JSON object (ML via `0x1060`/`0x1061`, max 1024 B; HF via `66 39 01 01`/`66 39 01 02` and UDP `58099` / BLE `0xFE04`). All fields are optional and vary by model/firmware.

> **Critical Wire-Type Compatibility Note (Real Firmware vs. Strict JSON)**:
> Real Bebird HF firmware emits **JSON integers `0`/`1` for boolean flags** (`float_angle: 0`, `factory: 0`, `reliability: 0`, `wifi_5g: 1`, `has_ble: 1`, `has_http: 0`, `videot_hdq: 0`, `wifi_encrypt: 0`), an **integer (`0`) or string (`"929"`) for `cam_chipid`**, and either a **2-element array (`[255, 255]`) or single integer for `wifi_channel`**. Parsers **MUST** accept lenient types (the official Android app uses Alibaba FastJSON, which silently coerces `0`/`1` to `boolean`, ints to `String`, etc.).

### 7.1 Verbatim Real HF Board Info JSON (`BebirdTubeHelpter.safeParseBoardInfo`)

```json
{
  "activation_date": "2020-11-11 21:20:02",
  "bat_capacity": "300mAh",
  "bat_charge": 1,
  "bat_cycle": 77,
  "bat_discharge": 72,
  "bat_life": [865, 885, 960],
  "batch_no": [1976261652118638592, 251009323],
  "brand": "bebird",
  "calibrated": ["-53", "-61", 15, 0, 0, 0, 0, 0, 0, 0, 0, 0],
  "cam_brightness": 100,
  "cam_chipid": 0,
  "cam_devid": 0,
  "conn_cnt": 1,
  "country": "CN",
  "dbg_output": 0,
  "designed_by": "Heifeng Zhizao Technology Co., Ltd",
  "factory": 0,
  "firmware": "2.1.0.29",
  "float_angle": 0,
  "fw_date": "Nov 13 2025 17:46:13",
  "hardware": "3.5.0",
  "has_ble": 1,
  "has_http": 0,
  "hidden_ssid": 0,
  "imu_axis": 3,
  "imu_devid": 25,
  "last_conn_date": "2020-01-20 09:34:43",
  "macid": "FC89BFAD81C6",
  "macrd": "3efeef56e104",
  "manufacturer": "Foxconn Technology Group",
  "model": "bebird",
  "mp_test_cnt": 1,
  "mp_test_date": "2025-11-22 19:11:46",
  "nickname": "bebird",
  "ota_cnt": 1,
  "ota_url": "n",
  "parent": "BC",
  "powerup_cnt": 490,
  "production_date": "2020-08-18 17:56:18",
  "random_num": 832998,
  "random_pwd": 0,
  "reliability": 0,
  "rlb_time": 0,
  "rotate_angle": 0,
  "save_ap": 0,
  "show_fname": 1,
  "sn": "9sj50985TiE3EiAbReNptRcNLKkmD7QM",
  "soc": "xrc8m4",
  "soft_iron": [1, 0, 0, 0, 1, 0, 0, 0, 1],
  "ssid_prefix": "bebird",
  "stream_type": "mjpeg",
  "uuid": "1021F1BB5005EAD247D12E9B7DC1EE0C",
  "videot_hdq": 0,
  "videot_on": 0,
  "videotime": 77593,
  "web_home_size": 0,
  "wifi_5g": 1,
  "wifi_channel": [255, 255],
  "wifi_direct": 0,
  "wifi_encrypt": 0,
  "wifi_power": [19, 16, 15, 13]
}
```

### 7.2 Key Reference

| Key | JSON Type | Protocol Behavior / Notes |
|---|---|---|
| `soc` | `string` | Wi-Fi/MCU SoC identifier (`"BK7252"`, `"BK7252N"`, `"xrc8m4"`, `"HF616CL"`). `"BK7252N"` enables YUV byte-shift detection; `"HF616CL"` drives circular crop on `ES`/`ESP`/`Family-Pro18`; `"xrc8m4"` enables Wi-Fi 5 GHz band switching. |
| `firmware` | `string` | Firmware version string (e.g., `"1.0.25"`, `"1.0.46"`, `"2.1.0.29"`, `"4.0.24"`). Drives battery scaling (`1.0.46`), LED/brightness support (`>= 1.0.25` / R1 `>= 2.0.0`), Wi-Fi channel change (`2.1.82 <= fw < 3.0.0`), and `4.x` LED/stream lifecycle. |
| `fw_date` | `string` | Firmware build timestamp (e.g., `"Nov 13 2025 17:46:13"`). |
| `hardware` | `string` | Hardware board revision (e.g., `"3.5.0"`). |
| `model` | `string` | Hardware model name (e.g., `"Note3"`, `"Note5"`, `"R1"`, `"R3"`, `"W30"`, `"B31R"`, `"Pro18"`, `"UltraX"`, or generic `"bebird"`). |
| `nickname` | `string` | Marketing/product name (preferred over `model` in `BoardUtils.getModelNameByJson`). |
| `brand` / `parent` / `ssid_prefix` | `string` | OEM brand (`"bebird"`), board family (`"BC"`, `"HC"`), and AP SSID prefix (`"bebird"`). |
| `uuid` / `sn` / `macid` / `macrd` | `string` | Device UUID, serial number, STA/AP MAC (`"FC89BFAD81C6"`), and random MAC. |
| `cam_chipid` / `cam_devid` | `string \| int` | Camera sensor chip/device ID (e.g., `0` or `"929"` — `"929"` disables crop on `HF616CL`). |
| `cam_brightness` | `int` | Saved camera LED brightness (`0..=100`). |
| `cam_initex` | `array<u64>` | Optional sensor init register overrides. |
| `imu_axis` / `imu_devid` | `int` | IMU axis count (e.g., `3` or `6`) and sensor chip ID. |
| `float_angle` | `bool \| int` | **HF critical**: When truthy (`true` or `1`), UDP `58080` inline rotation angle uses 12-bit tenths-of-a-degree format (Section 6.4). |
| `rotate_angle` | `int` | Fixed mounting orientation offset in degrees (e.g., `0`, `-90`). |
| `stream_type` | `string` | Stream encoding (e.g., `"mjpeg"`). |
| `video_hdq` / `videot_hdq` | `bool \| int` | High-definition JPEG quality toggle (`videot_hdq` in `xrc8m4` firmware). |
| `wifi_5g` | `bool \| int` | 5 GHz Wi-Fi preference (`1`/`true` supported; written via BLE GATT `0xFE02` as `{"wifi_5g":false}`). |
| `wifi_mode` | `string \| int` | Current Wi-Fi operating mode (AP vs STA; `"1"`/`"1.0"`/`"2"`/`"2.0"`). |
| `wifi_channel` | `int \| array<int>` | AP Wi-Fi channel (`1..=12`, or `[ch_2g, ch_5g]` e.g. `[255, 255]` = auto). |
| `wifi_power` | `array<int>` | 4-element TX power table (e.g., `[19, 16, 15, 13]` or `[17, 15, 14, 6]`). |
| `wifi_encrypt` / `wifi_direct` / `hidden_ssid` / `random_pwd` | `bool \| int` | AP encryption and Wi-Fi Direct flags. |
| `has_ble` / `has_http` | `bool \| int` | Indicates BLE GATT provisioning (`0xFE01`) and HTTP server availability. |
| `bat_capacity` / `bat_charge` / `bat_cycle` / `bat_discharge` / `bat_life` | `string / int / array<int>` | Battery telemetry & health stats (`"300mAh"`, charge/cycle counters, life profile). |
| `factory` / `reliability` / `rlb_time` | `bool \| int` | Factory and reliability test flags. |
| `production_date` / `activation_date` / `last_conn_date` | `string` | `"yyyy-MM-dd HH:mm:ss"` lifecycle timestamps. |

---

## 8. Complete Bebird Model Catalog & Capability Matrix

Extracted from `BoardInfoConfig`, `MyBoardUtils` (`initData`, `getHfProductByModel`, `getMlProductIdByModel`, `setMlProductId`, `getProductType`), and `BoardUtils` in `Bebird_6.4.83_APKPure.xapk`.

### 8.1 Model Resolution Pipeline

1. **Board Info name extraction (`BoardUtils.getModelNameByJson`)**:
   Read `nickname` first; if empty/absent, fall back to `model`.
2. **Family 2 (HF) model lookup (`MyBoardUtils.getHfProductByModel`)**:
   Match `nickname`/`model` (case-insensitive, ignoring spaces where noted) against the alias column in Section 8.2 to obtain the canonical name & Product ID.
3. **Family 1 (ML) model lookup (`MyBoardUtils.setMlProductId`)**:
   First query `GetRemoteVersion` (`0x1002`), convert the returned integer to a decimal string, and match its numeric prefix:

| `GetRemoteVersion` (`0x1002`) Prefix | Product ID | Canonical Model |
|---|---|---|
| `718*` | `13` | `Note3` |
| `724*` | `10` | `R1` |
| `725*` | `11` | `R3` |
| `728*` | `14` | `Mate8` |
| `762*` (and default when version `<= 0`) | `18` | `T15` |
| `754*` | `21` | `P30` |
| `760*` | `16` | `D3` |
| `755*` | `20` | `E3` |
| `3083*` | `8` | `B1` |
| `73*` | `4` | `C3/T5` |
| `71*`, `72*`, `722*`, `723*`, `729*`, or fallback | via `getMlProductIdByModel(model)` | Resolved from Board Info `model` string (with special check: `model` containing `"note5"` → `27`) |

---

### 8.2 All 38 Registered Bebird Models (`BoardInfoConfig` & `MyBoardUtils`)

Sensor resolution tiers come from `BoardUtils.getImageWidth()` (`1414` ≈ 2MP, `1732` ≈ 3MP, `2236` ≈ 5MP, `2828` ≈ 8MP, `3162` ≈ 10MP, `4472` ≈ 20MP). Light type comes from `BoardInfoConfig.getLightType()` (`1` = standard 1-stage, `2` = default 2-stage, `3` = 3-stage).

| ID | Canonical Name | Accepted Aliases (case-insensitive) | Protocols | Sensor Tier | Light Type | Notable Capabilities / Flags |
|---:|---|---|---|---|---:|---|
| `1` | `M9` | `m9`, `m9 pro`, `m9pro` | ML, HF | 3MP (`1732`) | 1 | Classic flagship ear camera |
| `2` | `X7 Pro` | `x7 pro` | ML | 3MP (`1732`) | 1 | Ear camera |
| `3` | `X7/X17` | `x7`, `x17` | ML, HF | 3MP (`1732`) | 1 | Ear camera |
| `4` | `C3/T5` | `c3`, `t5` | ML (`73*`), HF | 10MP (`3162`) | 2 | Compact ear camera |
| `5` | `C3 Pro/T5 Pro` | `c3 pro`, `t5 pro` | ML | 3MP (`1732`) | 2 | Compact ear camera |
| `6` | `A2/B2` | `a2`, `b2`, `a2/b2` | ML | 5MP (`2236`) | 2 | Ear camera |
| `7` | `K10` | `k10` | ML | 3MP (`1732`) | 2 | Ear camera (`DEVICE_STATUS_K10`) |
| `8` | `B1` | `b1` | ML (`3083*`) | 2MP (`1414`) | 2 | Entry ear camera |
| `9` | `BB1` | `bb1` | ML | 10MP (default) | 2 | Entry ear camera |
| `10` | `R1` | `r1` | ML (`724*`), HF | 8MP (`2828`) | 2 | Brightness adj on ML or HF fw `>= 2.0.0`; asset OTA; video share |
| `11` | `R3` | `r3` | ML (`725*`), HF | 8MP (`2828`) | 2 | Custom mV battery curve `(mv - 3600) / 3.0`; brightness adj on HF |
| `12` | `R5` | `r5` | ML, HF | 10MP (default) | 2 | Ear camera |
| `13` | `Note3` | `n3`, `*note3*` | ML (`718*`), HF | 10MP (`3162`) | 2 | **Tweezers** (`productType="note"`); custom mV battery curve `(mv - 3700) / 3.0`; brightness adj |
| `14` | `Mate8` | `mate8` | ML (`728*`) | 10MP (default) | 2 | Ear camera |
| `15` | `S5` | `s5` | ML | 10MP (default) | 2 | Ear camera |
| `16` | `D3` | `d3`, `d3 pro`, `d3pro` | ML (`760*`), HF | 10MP (`3162`) | 3 | Ear camera (3-stage light) |
| `17` | `B3` | `b3` | ML | 10MP (default) | 2 | Ear camera |
| `18` | `T15` | `t15` | ML (`762*`), HF | 5MP (`2236`) | 1 | Acne/ear camera (ML default fallback) |
| `19` | `S7` | `s7` | ML | 10MP (default) | 2 | Ear camera |
| `20` | `E3` | `e3` | ML (`755*`), HF | 10MP (default) | 2 | Encrypted Wi-Fi SSID; brightness adj (HF requires fw `>= 4.0`) |
| `21` | `P30` | `p30` | ML (`754*`), HF | 5MP (`2236`) | 1 | Ear camera |
| `22` / `48` | `W3` | `w3` | ML, HF | 10MP (default) | 2 | Encrypted Wi-Fi SSID; brightness adj (HF requires fw `>= 4.0`) |
| `23` | `X3` | `x3` | ML, HF | 8MP (`2828`) | 2 | Ear camera |
| `27` | `Note5` | `*note5*` | ML, HF | 10MP (`3162`) | 1 | **Tweezers** (`productType="note"`); brightness adj; asset OTA; video share |
| `28` | `X0` | `x0` | ML, HF | 5MP (`2236`) | 1 | Specialized `productType="x0"` |
| `29` | `X1` | `x1` | ML, HF | 3MP (`1732`) | 2 | Ear camera |
| `30` | `TW100` | `tw100` | ML, HF | 10MP (default) | 2 | Tooth/oral cleaner (`productType="tw100"`, 4-channel LEDs / ultrasonic) |
| `31` | `Q3` | `q3` | HF | 10MP (default) | 2 | Ear camera |
| `32` | `Note7` | `note7` | HF | 10MP (default) | 2 | Note series (`tweezers`) |
| `33` | `Master3` | `master3` | ML, HF | 10MP (default) | 2 | `productType="master3"` |
| `34` | `Home 30S` | `home 30s`, `home30s`, `*Home 30S*` | HF | 10MP (`3162`) | 2 | Home multi-care kit; video share |
| `35` | `K3` | `k3` | ML, HF | 10MP (default) | 2 | Ear camera |
| `36` | `T3` | `t3` | HF | 10MP (default) | 2 | Ear camera |
| `37` | `W30` | `w30` | HF | 10MP (default) | 2 | **W30 electric device** (`66 72 AA/A3/AB`, `66 73 00` 16B status) |
| `38` | `D39R` | `d39r` | HF | 10MP (`3162`) | 2 | **YaDang** series; brightness adj (fw `>= 4.0`); video share |
| `39` | `I35R` | `i35r` | HF | 10MP (`3162`) | 2 | **YaDang** series; brightness adj (fw `>= 4.0`); video share |
| `40` | `R37R` | `r37r` | HF | 10MP (`3162`) | 2 | **YaDang** series; brightness adj (fw `>= 4.0`); video share |
| `41` | `B31R` | `b31r` | HF | 10MP (`3162`) | 2 | **YaDang** series; brightness adj (fw `>= 4.0`); video share |
| `42` | `E33R` | `e33r` | HF | 10MP (`3162`) | 2 | **YaDang** series; brightness adj (fw `>= 4.0`); video share |
| `43` | `ES` | `es` | HF | 10MP (`3162`) | 2 | **YaDang** series; brightness adj (fw `>= 4.0`); circular crop on `HF616CL` (`cam_chipid != "929"`); video share |
| `44` | `ESU` | `esu` | HF | **20MP (`4472`)** | 2 | **Ultra YaDang**; circular crop always enabled |
| `45` | `Elite14` | `elite14` (spaces stripped) | HF | 10MP (`3162`) | 2 | Encrypted Wi-Fi SSID; brightness adj (fw `>= 4.0`) |
| `46` | `UltraX` | `ultrax` | HF | **20MP (`4472`)** | 2 | **UltraX YaDang**; circular crop always enabled; brightness adj (fw `>= 4.0`) |
| `47` | `Max22` | `max22` | HF | 10MP (`3162`) | 2 | Encrypted Wi-Fi SSID; brightness adj (fw `>= 4.0`) |
| `49` | `Elite14W` | `elite14w` | HF | 10MP (default) | 2 | Encrypted Wi-Fi SSID; brightness adj (fw `>= 4.0`) |
| `50` | `ESP` | `esp` | HF | 10MP (`3162`) | 2 | Circular crop on `HF616CL` (`cam_chipid != "929"`) + extra `6dp` crop pad |
| `51` | `Family-Pro18` | `family-pro18`, `pro18` | HF | 10MP (`3162`) | 2 | Encrypted Wi-Fi SSID; circular crop on `HF616CL` (`cam_chipid != "929"`) + extra `6dp` crop pad |

### 8.3 Model Capability Predicates (`BoardUtils`)

- **Circular bitmap crop (`getIsCropBitmap`)**:
  - Always `true` for `ESU` and `UltraX`.
  - `true` for `ES`, `ESP`, and `Family-Pro18` when `soc == "HF616CL"` and `cam_chipid != "929"`.
  - Extra `6dp` crop padding (`getCropAddWidth`) for `ESP` and `Family-Pro18`.
- **Encrypted Wi-Fi SoftAP SSIDs (`getIsEncryptByWifiName`)**:
  - SSIDs containing `"Family-Pro18"`, or whose `-`/`_`-delimited model token matches `W3`, `E3`, `SE`, `Elite14`, `Elite14W`, or `Max22` use WPA2-encrypted APs rather than open APs.
- **Adjustable LED brightness (`getCanAdjustLightByProduct`)**:
  - **ML (`0x102`)**: `R1`, `W3`, `E3`, `Note3` (`n3`), `Note5`.
  - **HF (`0x104`)**: `R3`, `R1` (fw `>= 2.0.0`), `Note3` (`n3`), `Note5` (or fw `== "1.0.25"`), and on fw `>= 4.0.0`: `W3`, `E3`, `B31R`, `E33R`, `D39R`, `R37R`, `I35R`, `ES`, `Elite14`, `Elite14W`, `Max22`, `UltraX`.
- **Wi-Fi 5 GHz / channel switching**:
  - 5 GHz toggle shown (`getIsShowChangeWifi`) when `wifi_5g` is set or `soc == "xrc8m4"`.
  - Wi-Fi channel change allowed (`getCanChangeWifiChannel`) when `2.1.82 <= firmware < 3.0.0`.

---

## 9. Rust Reimplementation Guide (`bebird-rs`)

### 8.1 Recommended Crate / Module Layout

```text
bebird-rs/
├── Cargo.toml
└── src/
    ├── lib.rs              # Public facade: Device, Discovery, VideoFrame, Telemetry
    ├── error.rs            # ProtocolError (Io, Timeout, BadMagic, Checksum, InvalidFrame)
    ├── board_info.rs       # Serde BoardInfo struct (all fields Option<T> + extra map)
    ├── discovery.rs        # Passive (:52110, :58099) & active (:58090, :50000) probing
    ├── ble.rs              # Optional (behind `ble` feature via `btleplug`) GATT 0xFE01
    ├── ml/
    │   ├── mod.rs
    │   ├── control.rs      # UDP :50000 0x9999 client + SETCMD key polling
    │   ├── tcp_stream.rs   # TCP :7060 BoundaryS/BoundaryE reader
    │   ├── udp_stream.rs   # UDP :8030 keepalive + double-buffered reassembler
    │   ├── codec.rs        # Middle-byte / encode_index deobfuscation + JPEG trim
    │   └── gyro.rs         # BlackBeeCamera::getDegree state machine
    └── hf/
        ├── mod.rs
        ├── control.rs      # UDP :58090 0x66 commands + battery decoding
        ├── video.rs        # UDP :58080 4-byte chunk reassembler + watchdog + TCP/HTTP
        ├── sensor.rs       # UDP :58098 0x8606 [i16 BE] reader + watchdog
        └── yuv_shift.rs    # BK7252N YUV byte-shift detector
```

### 8.2 Core Wire Types & Parsing Helpers

```rust
use std::net::Ipv4Addr;

pub const ML_MAGIC: u16 = 0x9999;
pub const ML_CTRL_PORT: u16 = 50_000;
pub const ML_VIDEO_TCP_PORT: u16 = 7_060;
pub const ML_VIDEO_UDP_PORT: u16 = 8_030;
pub const ML_ANNOUNCE_PORT: u16 = 52_110;

pub const HF_VIDEO_UDP_PORT: u16 = 58_080;
pub const HF_CTRL_PORT: u16 = 58_090;
pub const HF_SENSOR_PORT: u16 = 58_098;
pub const HF_ANNOUNCE_PORT: u16 = 58_099;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolFamily {
    /// BlackBee / "ML" native SDK (little-endian)
    Ml,
    /// BebirdTube / "HF" / Beken (big-endian)
    Hf,
}

#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub seq: u32,
    pub codec: VideoCodec,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Orientation angle in degrees, if available
    pub angle_deg: Option<f32>,
    /// Clean, deobfuscated JPEG (or H.264 NAL) payload
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    Mjpeg,
    H264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryState {
    Discharging,
    Charging,
    Disconnected,
}

#[derive(Debug, Clone, Copy)]
pub struct BatteryStatus {
    pub state: BatteryState,
    pub percent: u8,
    pub voltage_mv: Option<u16>,
}
```

#### ML 24-Byte Control Header Serialization

```rust
#[derive(Debug, Clone, Copy)]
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

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        let magic = u16::from_le_bytes([buf[0], buf[1]]);
        if magic != ML_MAGIC {
            return None;
        }
        Some(Self {
            cmd: u16::from_le_bytes([buf[2], buf[3]]),
            seq: u32::from_le_bytes(buf[4..8].try_into().ok()?),
            param: u32::from_le_bytes(buf[8..12].try_into().ok()?),
            payload_len: u32::from_le_bytes(buf[12..16].try_into().ok()?),
            extra0: u32::from_le_bytes(buf[16..20].try_into().ok()?),
            extra1: u32::from_le_bytes(buf[20..24].try_into().ok()?),
        })
    }
}
```

#### ML Gyroscope Decoder State Machine

```rust
use std::f64::consts::PI;

#[derive(Debug, Default)]
pub struct MlGyroDecoder {
    last_angle_rad: f64,
}

impl MlGyroDecoder {
    /// Returns angle in radians (matching `BlackBeeCamera::getDegree`), or `None` if invalid.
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
                let x = (raw & 0x3FF) as i32;
                let y = ((raw >> 10) & 0x3FF) as i32;
                let z = ((raw >> 20) & 0x3FF) as i32;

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
}
```

### 8.3 Concurrency & Runtime Notes (Tokio)

- **Bounded frame channel**: Use `tokio::sync::watch` (latest-frame semantics for MJPEG preview) or a small bounded `mpsc` channel (capacity 2–4, dropping oldest MJPEG frames on backpressure; **never** drop `VideoCodec::H264` frames).
- **Control serialization**: Wrap the UDP control socket (`:50000` or `:58090`) in an `Arc<Mutex<...>>` (or single actor task) so concurrent callers (e.g., periodic battery poll + user brightness adjustment) never steal each other's UDP reply datagrams.
- **Keepalive & Watchdogs**:
  - ML UDP `8030`: Drive the `601 ms` `0x0001` keepalive using `tokio::time::interval(Duration::from_millis(600))` in `tokio::select!` alongside `socket.recv()`. Send `0x0002` cleanly on cancellation/drop.
  - HF UDP `58080`: Track `last_frame_at: Instant`; trigger `20 37` → `100 ms` → `20 36` on `2 s` (pre-first-frame) or `5 s` (steady-state) stall. Send `20 37` (and `66 3F 00 00` on `4.x` firmware) on shutdown.
- **Socket buffers**: Increase `SO_RCVBUF` via `socket2` (`512 KiB` for HF `:58080`, `100 KiB` for ML `:7060`) to prevent kernel UDP drops on high-bitrate MJPEG bursts.

### 8.4 Verification & Unit Test Checklist

When implementing `bebird-rs`, validate each layer against deterministic unit tests before testing on hardware:
1. **ML deobfuscation**: Verify `ml_udp_encode_index(seed, len)` for both even and odd `len`, ensuring `idx < len` and round-trip idempotency (`xor` twice restores original bytes).
2. **ML BoardInfo checksum**: Verify XOR-fold matches `resp.param & 0xFF` for arbitrary JSON lengths `1..=1024`.
3. **ML gyro math**: Test mode `0b11`, mode `0b10`, sentinels `0` / `0x10001`, all 4 quadrants (`x,y` `< 512` vs `>= 513`), deadzone `< 64`, and both jitter thresholds (`z_mag < 25` vs `>= 25`).
4. **HF UDP reassembler**: Test out-of-order chunks, dropped chunks (rejected), `float_angle = false` (`byte[1] == 1` vs `2`), `float_angle = true` (`byte[1] == 0x0F` vs non-`0x0F`), and the truncated-EOI quirk (`last_chunk_len == first_chunk_len` appending `0xD9`).
5. **HF battery & endianness**: Test `i32 BE` decoding across status `0..=4`, millivolt curves (`11`, `13`, default), and firmware `1.0.46` `/ 0.85` scaling.
6. **Mock camera integration test**: Spin up local `127.0.0.1` UDP/TCP mock servers speaking both ML and HF protocols to test discovery, control round-trips, frame reassembly, and watchdog recovery end-to-end.
