# Bebird Android App (`6.4.83`) — Comprehensive Device Interaction Lifecycle

This document traces the **exact, bytecode-verified end-to-end sequence** by which the official Bebird Android app (`com.molink.john.hummingbird`, v6.4.83, `Bebird_6.4.83_APKPure.xapk`) discovers, binds to, authenticates/initializes, polls, streams video from, and tears down a Bebird wireless camera.

Every class, method, socket option, timeout, retry delay, and wire packet below was verified directly from `classes*.dex` and `lib/arm64-v8a/libBBCameraLibs.so`.

---

## 1. Architecture Overview (All Device-Facing Components)

The app contains **only two** wireless camera protocol stacks (plus optional BLE GATT Wi-Fi provisioning and Wi-Fi Direct P2P IP discovery):

| Layer | Class / Binary | Role |
|---|---|---|
| **Android Wi-Fi / BLE / P2P Connect** | `WifiConnectTool`, `WifiScanBroadcastReceiver`, `BluetoothScanCallback`, `BluetoothConnector`, `P2pConnectTool`, `DirectP2pBroadcastReceiver`, `DiscoveryDeviceController` | Scans Wi-Fi & BLE advertisements, switches 5 GHz cameras to 2.4 GHz over BLE GATT (`0xFE01`), connects to camera SoftAP via `WifiNetworkSpecifier` (Android 10+) or `WifiManager` (Android ≤ 9). |
| **Passive P2P/STA IP Listener** | `UdpListenerService` + `CommonPowerActivity40$8` | Listens on **UDP `58099`** for `{"ipaddr":"..."}` announcements from cameras in Wi-Fi Direct / STA mode. |
| **Connection & Heartbeat State Machine** | `ConnectAndScanEntity` (`$1` Network Handler, `$2` 1-second Poll Runnable) | Runs on a background thread every `1000 ms`: probes ML first (`libBBCameraLibs.so`), then HF (`BebirdTube.StartScan` → `probeBatteryAtDeviceAp`), initializes `BebirdTube`, fetches & parses Board Info, polls battery, applies firmware quirks, and detects disconnects. |
| **Protocol Family 1 (ML / BlackBee)** | `NativeLibs` → `libBBCameraLibs.so` | Little-endian `0x9999` UDP control (`50000`), TCP (`7060`) + UDP (`8030`) obfuscated MJPEG/H.264 streams, passive UDP (`52110`) IP announce. |
| **Protocol Family 2 (HF / BebirdTube)** | `BebirdTube`, `BebirdTubeHelpter`, `JSONHelper` | Big-endian `0x66` UDP control (`58090`), `0x20` UDP MJPEG stream (`58080`, plus optional `tcp://`/`http://`), `0x86` UDP IMU sensor stream (`58098`), `ConnectivityManager` network binding & AP probe. |
| **Live Video & Sensor Pipeline** | `WorkParentActivity`, `WorkActivity40`, `StreamSelfLiu40`, `IotWifiHighPerfLock` | Starts/stops video (`20 36`/`20 37`), runs `2s`/`5s` stall watchdog, runs `BK7252N` YUV byte-shift recovery, polls IMU (`58098`), manages `fw >= 4.0` LED & 10s delayed lens close, acquires `WIFI_MODE_FULL_LOW_LATENCY` lock on `AIC8800M40B`. |
| **Model & Capability Resolution** | `BoardInfoConfig`, `MyBoardUtils`, `BoardUtils`, `DeviceConnectInfo` | Maps Board Info `nickname`/`model` and ML `GetRemoteVersion` (`0x1002`) into 38 registered product IDs (`1..=51`) and hardware capability flags. |

```mermaid
sequenceDiagram
    participant App as Android App (UI / WifiConnectTool)
    participant OS as Android ConnectivityManager
    participant Poll as ConnectAndScanEntity ($2 Loop, 1s)
    participant Cam as Bebird Camera (HF: 192.168.5.1 / ML: 192.168.10.123)

    App->>OS: requestNetwork(TRANSPORT_WIFI, !INTERNET, WifiNetworkSpecifier)
    OS-->>App: onAvailable(network)
    App->>Poll: setAvoidTime(4 for HF / 7 for ML) + bindProcessToNetwork(network)
    Note over Poll: Poll loop runs every 1000 ms (no video/sensor traffic yet!)
    Poll->>Cam: [1] ML probe: UDP :50000 0x1017 GetRemoteBattery2
    alt ML replies
        Poll->>Cam: UDP :50000 0x1060 GetBoardInfo + 0x1002 GetRemoteVersion
    else No ML reply -> HF path
        Poll->>Cam: [2a] StartScan: UDP bcast :58090 66 39 01 01 (500ms, stop on '}')
        opt Broadcast empty
            Poll->>Cam: [2b] StartScan unicast: a.b.c.1:58090 66 39 01 01 (500ms, stop on '}')
        end
        opt StartScan empty
            Poll->>Cam: [3] probeBatteryAtDeviceAp: 192.168.5.1:58090 66 3A (1500ms)
        end
        Poll->>Poll: BebirdTube.getInstance("udp://<ip>:58080") -> Init(58090)
        Note over Poll: Opens 3 DatagramSocket() on 0.0.0.0:0 -> connect(:58080, :58090, :58098)
        opt BoardInfo string still empty
            Note over Poll: sleep 500ms -> GetBoardInfo() (retry once after 500ms)
            Poll->>Cam: UDP :58090 66 39 01 01 (stop on '}', skip <5B non-'}')
        end
        Poll->>Poll: safeParseBoardInfo() -> initBoardInfoData() -> setHfProductId()
        loop Every 1000 ms
            Poll->>Cam: UDP :58090 66 3A GetBatteryVoltage (retry once after 500ms/1000ms)
            Cam-->>Poll: 4B i32 BE (status<<16 | value)
        end
    end
    Note over App,Cam: ONLY when user opens WorkActivity40 does video/sensor start!
    App->>Cam: UDP :58090 66 3C FE (query brightness)
    App->>Cam: UDP :58080 20 36 (StartVideo)
    opt fw >= 4.0.0
        App->>Cam: UDP :58090 66 3F 00 01 (LED ON)
    end
    opt Dual-channel IMU
        App->>Cam: UDP :58098 86 06 01 (ToggleAngle ON)
    end
    Cam-->>App: UDP :58080 4B-header JPEG chunks + inline angle
```

---

## 2. Phase 1 — Radio Discovery & Wi-Fi Connection (`WifiConnectTool`, `BluetoothConnector`, `UdpListenerService`)

### 2.1 Discovery Rotation (`DiscoveryDeviceController`)
`AutoConnectActivity40` rotates between three discovery sources (`getType` / `getType2`):
1. **Wi-Fi Scan** (`WifiScanBroadcastReceiver`) — scans SoftAP SSIDs matching Bebird prefixes (`bebird-*`, `Bebird-*`, `xlife-*`, etc.).
2. **BLE Scan** (`BluetoothScanCallback`) — scans BLE peripherals advertising Bebird names.
3. **Wi-Fi Direct P2P** (`P2pConnectTool` + `DirectP2pBroadcastReceiver`) — discovers P2P peers (`WifiP2pManager.discoverPeers`).

### 2.2 BLE 5 GHz → 2.4 GHz Fallback (`BluetoothConnector`)
When a phone does not support 5 GHz Wi-Fi (`WiFiBandDetector.is5GHzBandSupported() == false`) or BLE provisioning is triggered:
1. Connects GATT to service `0000FE01-0000-1000-8000-00805F9B34FB`.
2. Enables notifications on `0000FE04-0000-1000-8000-00805F9B34FB` (CCCD `00002902-...`).
3. Writes `66 39 01 02 {"wifi_5g":false}\0` to `0000FE02-0000-1000-8000-00805F9B34FB`.
4. Reassembles incoming `0xFE04` notification chunks into a `4100`-byte buffer until trailing byte `}` (`0x7D`), parses JSON, and checks `wifi_5g == false` (`"改成2.4g了"`) before stopping notifications and proceeding to Wi-Fi connect.

### 2.3 Connecting to the Camera SoftAP (`WifiConnectTool`)
- **Open SoftAP (`connectWifiWithoutPassword`)** — Android 10+ (API 29+):
  1. Unregisters any previous `NetworkCallback`.
  2. Adds a `WifiNetworkSuggestion` (`setSsid(ssid)`, `setIsAppInteractionRequired(true)`).
  3. Builds a `WifiNetworkSpecifier` with `setSsid(ssid)` and `setBssid(MacAddress.fromString(bssid))` (deriving BSSID from BLE MAC via `MacAddressUtil.translateAddressToString` when discovered via BLE).
  4. Requests the network via:
     ```java
     new NetworkRequest.Builder()
         .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)   // 1
         .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) // 12
         .setNetworkSpecifier(specifier)
         .build();
     connectivityManager.requestNetwork(request, networkCallback);
     ```
- **Encrypted SoftAP (`connectWifiWpaPassword`)** — for `W3`, `E3`, `SE`, `Elite14`, `Elite14W`, `Max22`, `Family-Pro18` (`BoardUtils.getIsEncryptByWifiName`):
  - Uses hardcoded default passphrase **`"12345678"`** with `setWpa2Passphrase("12345678")` or `setWpa3Passphrase("12345678")` depending on scan `capabilities`.
- **Android ≤ 9 fallback**: Creates/enables a `WifiConfiguration` via `WifiManager.addNetwork` + `enableNetwork(netId, true)` + `reconnect()`.

### 2.4 Critical Post-Connect Actions (`WifiConnectTool$1.onAvailable`)
When Android delivers `onAvailable(Network network)`:
1. Debounces duplicate `onAvailable` callbacks within `1000 ms`.
2. Classifies the SSID using regex **`".*-\\d{4}$"`**:
   - **Matches 4 trailing digits** (e.g., `bebird-R1-1234`) → treated as **ML device** (`"onAvailable连接了模联设备"`): calls **`wifiNetInterface.setAvoidTime(7)`**.
   - **Otherwise** (e.g., hex suffix like `bebird-Note5-A1B2` or `bebird-XXXX`) → treated as **HF device** (`"onAvailable连接是黑蜂设备"`): calls **`wifiNetInterface.setAvoidTime(4)`**.
   - `avoidScanBBTimes` (`4` or `7` poll ticks = 4–7 seconds) tells `ConnectAndScanEntity$2` to pass **`bindNetwork = false`** into `BebirdTube.StartScan()` so `StartScan` does **not** clobber the newly bound `WifiNetworkSpecifier` process binding while the link settles!
3. Forwards `network` via `wifiNetInterface.networkCallback(network)` → `ConnectAndScanEntity$1` Handler, which executes **`cm.bindProcessToNetwork(network)`**.

### 2.5 Passive UDP `58099` Listener (`UdpListenerService` + `CommonPowerActivity40$8`)
- `UdpListenerService` binds `new DatagramSocket(58099)` (`4096 B` receive buffer) and forwards every received datagram as a UTF-8 string (`what = 103`, bundle key `"boardInfo"`).
- **Important**: `CommonPowerActivity40$8.resultCallback()` does **NOT** treat UDP `58099` as full Board Info! It parses JSON and looks ONLY for key **`"ipaddr"`**, then passes that IP to `connectAndScanEntity.setIpFromP2p(ipaddr)`.

---

## 3. Phase 2 — Android Process Network Binding & Socket Strategy (`BebirdTube`)

Modern Android phones keep mobile data (or a primary Dual-STA Wi-Fi) active while connected to a camera SoftAP that has no internet. The real app uses **four** mechanisms in `BebirdTube` to ensure UDP packets actually leave on the camera interface:

1. **Global `NetworkCallback` Registry (`BebirdTube$1`)**:
   - On first `StartScan`, registers a `ConnectivityManager.NetworkCallback` requesting capabilities `14` (`NOT_VPN`), `15` (`NOT_RESTRICTED` / `TRUSTED`), `13` (`NOT_RESTRICTED`), storing every available `Network` in static `BebirdTube.networks`.
2. **Camera Subnet Classifier (`BebirdTube.isDeviceLocalIp`)**:
   - Recognizes an IPv4 address as a camera SoftAP local IP iff it is in **`192.168.{4, 5, 10, 188}.x`** (and `StartScan` specifically checks `192.168.5.x` and `192.168.188.x` when matching `255.255.255.255`).
3. **Explicit Binding in `StartScan` vs Wildcard Binding in `Init`**:
   - During **`StartScan()`**: iterates `getBroadcastIP()` (`NetworkInterface.getNetworkInterfaces()` returning `local_ip -> broadcast_ip`). If `allowBindNetwork == true` (`avoidScanBBTimes <= 0`), matches `local_ip` against `BebirdTube.networks` and calls `cm.bindProcessToNetwork(net)` before creating `new DatagramSocket(0, local_ip)`. When a camera replies, caches `mConnectedNetworks.put(cameraIp, cm.getBoundNetworkForProcess())`.
   - During **`BebirdTube.Init(58090)`**: looks up `mConnectedNetworks.get(cameraIp)` and calls `cm.bindProcessToNetwork(net)` if found. Then creates **three `new DatagramSocket()` bound to `0.0.0.0:0`** (NOT an explicit local IP!), relying on `bindProcessToNetwork(net)` to route them cleanly, and connects them:
     - `mSocketImgUDP`: `SO_RCVTIMEO = 500 ms`, `IP_TOS = 0x10`, `SO_RCVBUF = 524,288 B`, `.connect(host, 58080)`
     - `mSocketCmdUDP`: `SO_RCVTIMEO = 500 ms`, `.connect(host, 58090)`
     - `mSocketSnsUDP`: `SO_RCVTIMEO = 500 ms`, `.connect(host, 58098)`
4. **Internet Switch-Back (`InternetUtils.haveBindToInternet` / `BebirdTube.bindNoneNetwork`)**:
   - When the app temporarily binds to cellular/internet for cloud API calls, it sets `InternetUtils.haveBindToInternet = true`. Before the next `StartScan`, `ConnectAndScanEntity` calls `BebirdTube.bindNoneNetwork()` (`cm.bindProcessToNetwork(null)`).

---

## 4. Phase 3 — The 1-Second Connection & Polling Loop (`ConnectAndScanEntity$2.run()`)

`ConnectAndScanEntity` runs `backgroundRunnable` on a dedicated `HandlerThread`, rescheduling itself via `scheduleConnectPoll()` every **`1000 ms`** (or **`100 ms`** when `useFullDevice == 260 (HF)`, `mBebirdTube == null`, and `hostAddressEntity` is already cached).

Each tick executes in this **exact order**:

### Step 1: Decrement `avoidScanBBTimes`
- `allowBindNetwork = (avoidScanBBTimes <= 0)` (decrements by 1 each second after Wi-Fi `onAvailable`).

### Step 2: Always Probe Family 1 (ML) First (`connectML()`)
1. Calls `NativeLibs.libBBCmdGetRemoteBattery2()` (`0x1017` on `192.168.10.123:50000`).
2. If it returns a valid 2-element `int[]`:
   - Calls `readMlBoardInfoLocal()` (`libBBCmdGetBoardInfo()` `0x1060` → NUL-terminated JSON → `MyBoardUtils.setMlProductId()` using `libBBCmdGetRemoteVersion()` `0x1002` + `model`).
   - Sets `useFullDevice = 258 (0x102 = ML)`.
   - Decodes charging bit `(word0 >> 16) & 1`, direct percentage `word1` (if `!= -1`), or mV `word0 & 0xFFFF` with downward jitter smoothing (`13..=23 mV` filter) → `getPowerByPressur(mv)`.
   - **Returns `true`**, skipping all HF discovery/polling for this tick!

### Step 3: If Not ML and `mBebirdTube == null` → Discover HF Camera
1. **Fast reconnect from cached address**: If `hostAddressEntity` and `wifiInfoJsonEntity` are already populated, calls `initBoardInfoBB(hostAddressEntity, cachedJson, false)` directly.
2. **Active HF Scan**: Calls `BebirdTube.StartScan(58090, stopConf = false, appContext, allowBindNetwork)`:
   - **Sub-step 2a (Broadcast)**: For each interface `(local_ip, bcast_ip)`:
     - Sets `SO_RCVTIMEO = 500 ms`, `setBroadcast(true)`.
     - Sends **`66 39 01 01`** (`BK_START_CONF`, 4 bytes) to `bcast_ip:58090`.
     - Reads up to **5** packets (`4096 B` buffer):
       - Skips any packet with `0 < len < 5` whose last byte is **not** `'}'` (`0x7D`).
       - Appends valid chunks to `acc`.
       - **Immediately breaks the receive loop as soon as `acc[total - 1] == '}'` (`0x7D`)!**
     - Inserts `(pkt.getAddress(), new String(acc, 0, total, "UTF-8"))` into the result map.
   - **Sub-step 2b (Unicast `.1` Fallback)**: If broadcast yielded nothing on that interface:
     - Copies `local_ip`, replaces the 4th octet with **`1`** (`a.b.c.1`, e.g., `192.168.5.1`).
     - Calls `setBroadcast(false)` and sends **`66 39 01 01`** directly to `a.b.c.1:58090`.
     - Uses the exact same 5-packet / `<5 B` filter / break-on-`'}'` loop!
   - **Note on `STOP_CONF` (`66 39 01 00`)**: Only sent if the `stopConf` boolean parameter is `true`. `ConnectAndScanEntity` passes **`false`**, so `66 39 01 00` is **NOT** sent during normal discovery/connection.
   - If `StartScan` returned an entry `(ip, jsonStr)`:
     - Sets `hostAddressEntity = "udp://<ip>:58080"`, `hostAdd = "<ip>"`.
     - Calls `initBoardInfoBB(hostAddressEntity, jsonStr, true)`.
3. **Direct AP Battery Fallback (`probeBatteryAtDeviceAp()`)**:
   - If `mBebirdTube` is still `null` after `StartScan`:
   - Calls `BebirdTube.probeBatteryAtDeviceAp()`:
     - Resolves local IP via `sDeviceLocalIp` or `findPhoneIpOnDeviceNet()` (`192.168.{4,5,10,188}.x`).
     - Opens/reuses static `sProbeSocket` with **`SO_RCVTIMEO = 1500 ms`**.
     - Sends **`66 3A`** (`BK_GET_BAT_VOLTAGE`, 2 bytes) directly to **`192.168.5.1:58090`**.
     - Receives 16-byte buffer; if `len > 3`, calls `rememberDeviceApNetwork()` and returns `i32 BE`.
   - If result `>= 0`:
     - Closes `sProbeSocket`, sets `hostAdd = "192.168.5.1"`, `hostAddressEntity = "udp://192.168.5.1:58080"`.
     - Calls `initBoardInfoBB("udp://192.168.5.1:58080", "", true)` (note the empty JSON string!).

### Step 4: Initialize `BebirdTube` & Board Info (`initBoardInfoBB` → `initBoardInfoData`)
1. Cancels any prior `mBebirdTube` (`cancelForNoBattery()`).
2. Calls `BebirdTube.getInstance("udp://<ip>:58080")` → `Init(58090)` (opens `mSocketImgUDP`, `mSocketCmdUDP`, `mSocketSnsUDP` on `0.0.0.0:0`).
3. If `boardInfoStr` is empty (e.g., after `probeBatteryAtDeviceAp()`):
   - **`Thread.sleep(500)`** → calls `mBebirdTube.GetBoardInfo()` (`66 39 01 01` on `mSocketCmdUDP`, up to 5 chunks, skips `<5 B` non-`}` packets, breaks on `}` — does **not** send `66 39 01 00`).
   - If STILL empty: **`Thread.sleep(500)`** → calls `mBebirdTube.GetBoardInfo()` a second time!
4. Calls `initBoardInfoData(hostUrl, boardInfoStr, isFirst)`:
   - Parses with `BebirdTubeHelpter.safeParseBoardInfo(boardInfoStr)` (Alibaba FastJSON; falls back to hardcoded `xrc8m4` default JSON if empty or unparseable).
   - Normalizes `nickname == "Pro18"` → `"Family-Pro18"`.
   - Sets `isHfGreater400 = (compareVersion("4.0.0", firmware) != -1)` and `isDelayCloseLens = isHfGreater400`.
   - If `!isHfGreater400`: calls `JSONHelper.updateFactory(json, mBebirdTube)` (if `factory == true`, sends `UpdateBoardInfo({"factory":false, ...})` via `66 39 01 02`).
   - Resolves product via `MyBoardUtils.setHfProductId(json)`.

### Step 5: Battery Heartbeat, Retries & Post-Connect Calibration
1. Calls `mBebirdTube.GetBatteryVoltage()` (`66 3A` on `mSocketCmdUDP`, returns `i32 BE`, or `-100` on timeout, `-200` on `<4 B`, `-500` on other exception).
2. **Retry on failure**: If result `< 0` and `connectBBFailedTimes < 3`:
   - Sleeps **`1000 ms`** (if `useFullDevice == -10`, i.e., initial connect) or **`500 ms`** (otherwise), then calls `GetBatteryVoltage()` a second time (`"休眠后再次获取1"`).
3. **If still `< 0`**: calls `connectBbFialed()`, incrementing `connectBBFailedTimes`. Once `connectBBFailedTimes >= 9`, tears down (`clearBbInfo()`) and broadcasts disconnected (`-3`).
4. **If `>= 0`**:
   - Resets `connectBBFailedTimes = 0`.
   - Splits `status = (short)(val >> 16)` and `low = val & 0xFFFF`:
     - `status == 4`: immediate disconnect (`connectBBFailedTimes = 9`, `connectBbFialed()`).
     - `status == 2 || 3`: charging (resets `lastBatteryBB = -1`, `giveUpTimesBB = 0`).
     - `status == 0 || 1`: discharging → applies firmware `1.0.46` `/ 0.85` scaling, sets `useFullDevice = 260 (0x104 = HF)`, applies downward hysteresis (`giveUpTimesBB`: 1–3% immediate, 4–5% + 5-poll hold, 6–40% step `-3%` + 4-poll hold, >40% ignored).
   - Increments `connectedBBTimes` (up to 7):
     - **`connectedBBTimes == 0`**: emits "connected" message (`-6`).
     - **`connectedBBTimes == 3`**: calls `BoardUtils.updateSendPower()` (if `firmware.startsWith("4.0.24")` and `wifi_power != [17,15,14,6]`, sends `66 39 01 02 {"wifi_power":[17,15,14,6]}\0`).
     - **`connectedBBTimes == 5`**: sleeps `1000 ms`, calls `mBebirdTube.activateProduct()` (writes `activation_date` if `"inactive"`/`"inactiove"`), then if `isHfGreater400`, sleeps `500 ms` and calls `BoardUtils.updateLastConnData()` (writes `last_conn_date`).

---

## 5. Phase 4 — Live Streaming & Sensor Loop (`WorkActivity40` + `StreamSelfLiu40`)

**Crucial Ordering Rule**: In the official app, **`StartVideo()` (`20 36`) and `ToggleAngle(1)` (`86 06 01`) are NEVER sent during discovery or initial connection!** They only start after `ConnectAndScanEntity` has already completed `StartScan`/`GetBoardInfo` and at least one successful `GetBatteryVoltage`, when the user enters the live preview screen (`WorkActivity40`).

1. **Brightness Read (`StreamSelfLiu40$1`)**: Sends `SetCameraBrightness(-2)` (`66 3C FE`), falls back to default `70` if reply is `-1` or `0`.
2. **Low-Latency Wi-Fi Lock (`IotWifiHighPerfLock`)**: If `soc == "AIC8800M40B"`, acquires `WifiManager.WIFI_MODE_FULL_LOW_LATENCY` (`4` on API 29+, `3` on API < 29) tagged `"bebird_iot_stream"`.
3. **Video Thread (`StreamSelfLiu40$4` → `doExecuteMJPEG()`)**:
   - Calls `mBebirdTube.StartVideo()` (`20 36` on `mSocketImgUDP` port `58080`).
   - Tight loop calling `mBebirdTube.Get1Frame(angleOut, errOut)`:
     - On `null` frame: sleeps `5 ms`. If no frame has arrived for **`2000 ms`** (before first frame) or **`5000 ms`** (after first frame): `StopVideo()` (`20 37`) → sleep `100 ms` → `StartVideo()` (`20 36`).
     - On `soc == "BK7252N"`, runs `detectYuvByteShift()` on the first 2 frames; if frame 2 triggers, restarts once (`StopVideo()` → `50 ms` → `StartVideo()`).
     - Applies inline rotation angle (unless `isTwoChannel == true`) with a `3.0°` deadband on `fw < 4.0.0` (no deadband when `greater400 == true`).
   - On exit: calls `mBebirdTube.StopVideo()` (`20 37`) and releases `IotWifiHighPerfLock`.
4. **Standalone Sensor Thread (`StreamSelfLiu40$3`, when `isTwoChannel == true`)**:
   - Sends `ToggleAngle(1)` (`86 06 01` on `mSocketSnsUDP` port `58098`).
   - Polls `GetAngle()` (`>= 32 B` `[i16 BE]`); after 50 consecutive failures, restarts (`86 06 00` → `20 ms` → `86 06 01`).
   - Sleeps `7 ms` (`WAITE_TIME`) between reads; on exit sends `ToggleAngle(0)` (`86 06 00`).
5. **Firmware `>= 4.0.0` LED & Delayed Lens Close**:
   - Explicitly sends `TriggerLed(0, 1)` (`66 3F 00 01`) when starting preview and `TriggerLed(0, 0)` (`66 3F 00 00`) when closing.
   - Uses a `10,000 ms` countdown timer before stopping the video stream after exiting preview to allow fast re-entry.

---

## 6. Complete Timeouts, Sleeps, Intervals & Watchdogs Reference

Every timing constant below was extracted directly from the Dalvik bytecode (`classes*.dex`) and AArch64 native disassembly (`libBBCameraLibs.so`) of `Bebird_6.4.83_APKPure.xapk`.

### 6.1 Wi-Fi / BLE / P2P Auto-Connect (`AutoConnectActivity40`, `WifiConnectTool`, `DiscoveryDeviceController`, `BluetoothConnector`)

| Component / Method | Constant / Timeout | Behavior |
|---|---|---|
| `WifiConnectTool.connectWifiWithoutPassword` / `connectWifiWpaPassword` | OS default (no timeout arg) | Calls `ConnectivityManager.requestNetwork(request, callback)` (2-arg overload; Android OS manages the system chooser timeout). |
| `WifiConnectTool$1.onAvailable` debounce | **`1,000 ms`** | Ignores duplicate `onAvailable` callbacks occurring within `1 s` of the previous one. |
| `AutoConnectActivity40.connectingByWifiBean` (`connecttingCountDownTimer`) | **`17 s`** (API ≥ 31 / Android 12+)<br>**`25 s`** (API 29–30 / Android 10–11)<br>**`40 s`** (API < 29) | Tick `1,000 ms`. Overall UI connect timeout waiting for Wi-Fi association + camera handshake before showing the connect-fail dialog. |
| `AutoConnectActivity40.discoveryDevices` (`countDownTimer`) | **`6,000 ms`** (tick `1,000 ms`) | Discovery countdown window before updating UI status. |
| `AutoConnectActivity40.showDiscoveryingTip` | Initial **`1,000 ms`**, period **`5,000 ms`** | RxJava `Observable.interval` rotating discovery status tips. |
| `AutoConnectActivity40.initActivity` | **`2 s`** | RxJava `Observable.interval(2, SECONDS)` driving periodic discovery-state checks. |
| `DiscoveryDeviceController.getType` / `getType2` / `getTypeForHarmomyOS` | **`6 s`** / **`12 s`** / **`18 s`** (HarmonyOS) / **`20 s`** / **`30 s`** | Rotation thresholds switching between Wi-Fi scan, BLE scan, and Wi-Fi Direct P2P scan when no camera is found (`6 s` Wi-Fi re-scan, `12 s` BLE→Wi-Fi fallback, `20 s`/`30 s` initial-scan throttle; `18 s`/`6 s` on HarmonyOS). |
| `BluetoothConnector.onMtuChanged` | **`2,000 ms`** | `Handler.postDelayed` before enabling GATT notifications on the BLE characteristic after MTU negotiation. |

### 6.2 Connection & Heartbeat State Machine (`ConnectAndScanEntity`)

| Component / Method | Constant / Timeout | Behavior |
|---|---|---|
| `scheduleConnectPoll()` normal interval | **`1,000 ms`** | `Handler.postDelayed` between polls on `connect-poll-thread`. |
| `scheduleConnectPoll()` HF fast-reconnect interval | **`100 ms`** | Used when `useFullDevice == 260 (HF)`, `mBebirdTube == null`, and `hostAddressEntity` is already known. |
| `avoidScanBBTimes` after `WifiConnectTool$1.onAvailable` | **`4` ticks (~4 s)** for HF<br>**`7` ticks (~7 s)** for ML (`.*-\d{4}$`) | Suppresses active broadcast scanning immediately after Wi-Fi connects to let DHCP & camera boot settle. |
| `initBoardInfoBB()` empty `BoardInfo` retries | **`500 ms`** sleep → retry #1<br>**`500 ms`** sleep → retry #2 | When `boardInfoStr` is empty (e.g., after `probeBatteryAtDeviceAp()`), sleeps `500 ms` and calls `GetBoardInfo()` up to twice. |
| `GetBatteryVoltage()` failure retry (`"休眠后再次获取1"`) | **`1,000 ms`** (initial connect, `useFullDevice == -10`)<br>**`500 ms`** (already connected, `connectBBFailedTimes < 3`) | Sleeps then immediately retries `GetBatteryVoltage()` once inside the same poll tick. |
| Disconnect threshold (`connectBBFailedTimes`) | **`9` consecutive failed ticks** (~9–14 s) | Resets state (`clearBbInfo()`) and broadcasts disconnected (`-3`). |
| `updateActiveDate()` (on 5th connected poll) | **`1,000 ms`** before `activateProduct()`<br>**`500 ms`** before `updateLastConnData()` (`fw >= 4.0.0`) | Post-connect EEPROM metadata writes. |

### 6.3 HF Sockets & Streaming (`BebirdTube`, `StreamSelfLiu40`, `WorkActivity40`)

| Component / Method | Constant / Timeout | Behavior |
|---|---|---|
| `BebirdTube.StartScan()` (`DatagramSocket.setSoTimeout`) | **`500 ms`** per `receive()` | Up to 5 broadcast packets + 5 `.1` unicast fallback packets; breaks immediately when received JSON contains `}`. |
| `BebirdTube.GetBoardInfo2()` (`DatagramSocket.setSoTimeout`) | **`500 ms`** | Single 5-byte `66 39 01 01 00` unicast UDP probe. |
| `BebirdTube.probeBatteryAtDeviceAp()` (`sProbeSocket.setSoTimeout`) | **`1,500 ms`** | Direct `66 3A` probe to `192.168.5.1:58090` when `StartScan` fails. |
| `BebirdTube.Init(58090)` (`mSocketImgTCP`, `mSocketImgUDP`, `mSocketCmdUDP`, `mSocketSnsUDP`) | **`500 ms`** each (`SO_RCVTIMEO`) | Applies `setSoTimeout(500)` to all 4 sockets (TCP img, UDP `58080`, UDP `58090`, UDP `58098`). |
| `StreamSelfLiu40.doExecuteMJPEG()` empty-frame poll sleep | **`5 ms`** | Sleeps `5 ms` whenever `Get1Frame()` returns `null`. |
| `StreamSelfLiu40.doExecuteMJPEG()` video stall watchdog | **`2,000 ms`** (before first frame)<br>**`5,000 ms`** (after first frame) | On stall: sends `StopVideo()` (`20 37`) → sleeps **`100 ms`** → sends `StartVideo()` (`20 36`). |
| `StreamSelfLiu40.doExecuteMJPEG()` `BK7252N` YUV-shift recovery | **`50 ms`** | On frame-2 YUV byte-shift detection: `StopVideo()` → sleeps **`50 ms`** → `StartVideo()`. |
| `StreamSelfLiu40` standalone sensor loop (`UDP 58098`) | **`7 ms`** (`WAITE_TIME`) sleep<br>**50** failures → **`20 ms`** restart | Sleeps `7 ms` between `GetAngle()` reads; after 50 consecutive errors sends `ToggleAngle(0)` → sleeps **`20 ms`** → `ToggleAngle(1)`. |
| `StreamSelfLiu40` / `StreamSelf` `ThreadPoolExecutor` keep-alive | **`10 s`** | Worker thread pool keep-alive timeout. |
| `WorkActivity40` delayed lens close (`fw >= 4.0.0`, `CountDownTimer`) | **`10,000 ms`** (tick `1,000 ms`) | Keeps camera stream warm for `10 s` after leaving live preview for fast re-entry. |

### 6.4 ML Native SDK (`libBBCameraLibs.so`)

| Function / Socket | Constant / Timeout | Behavior |
|---|---|---|
| `udp_open_socket` (UDP `50000` control & UDP `8030` video) | **`200 ms`** `SO_RCVTIMEO` (`200,000 µs`)<br>**`100 ms`** `SO_SNDTIMEO` (`100,000 µs`) | Default socket timeouts for every standard ML UDP command (`sendGetBattery`, `sendGetBattery2`, `GetBoardInfo`, `SetBoardInfo`, `SetCameraPwm`, `sendGetRemoteKey`, etc.) and `read_udp_stream()` on port `8030`. |
| `udp_open_socket_timeout` in `app_send_bk_update` (ML OTA) | **`800 ms`** `SO_RCVTIMEO`<br>**`100 ms`** `SO_SNDTIMEO`<br>Up to **`10` retries**, **`500 ms`** `usleep` | Longer receive timeout and `500,000 µs` retry backoff during firmware update commands. |
| `open_tcp_socket(ip, 7060, 3)` (ML TCP video) | **`3 s`** `select()` connect timeout<br>**`3 s`** `SO_RCVTIMEO` | Non-blocking `connect()` waited via `select({tv_sec=3, tv_usec=0})`, then sets `SO_RCVTIMEO = 3 s`. |
| `BlackBeeCamera::do_read_buffer()` (ML TCP `7060` loop) | **`100 ms`** sleep after connect<br>**`500 ms`** sleep after failed connect<br>**`1 ms`** sleep on `EINTR` | Reconnect and error backoff sleeps (`usleep(100000)`, `usleep(500000)`, `usleep(1000)`). |
| `BlackBeeCamera::read_udp_stream()` (ML UDP `8030` loop) | **`100 ms`** sleep (`usleep(100000)`) | Backoff sleep on UDP stream packet error / re-sync. |

---

## 7. Key Failure Modes & Implementation Checklist

When implementing an independent client (`bebird-rs`), violating any of these behaviors causes real-device failures:

1. **Never keep reading after `}` in `StartScan`**: Reading until a wall-clock timeout concatenates retransmitted JSON payloads (`{...}{...}`), breaking strict JSON parsers and producing `Unknown Model`.
2. **Never use strict-typed JSON deserialization for `BoardInfo`**: Real firmware sends `0`/`1` ints for booleans, ints or strings for numeric/ID fields, arrays for `wifi_channel`, and FastJSON-tolerant formatting. Always parse the first balanced `{...}` object into a generic `serde_json::Value` and extract fields leniently.
3. **Never overwrite a valid `BoardInfo` with `None` across multiple scan passes**, and **do not treat UDP `58099` (`{"ipaddr":"..."}`) as a Board Info packet**.
4. **Complete initial control handshake (`GetBoardInfo` + `GetBatteryVoltage`) BEFORE starting UDP `58080` video and UDP `58098` sensor floods** — matching `ConnectAndScanEntity` → `WorkActivity40`.
5. **Wait for Android `WifiNetworkSpecifier` link properties / DHCP settle** after `onAvailable` before scanning, and **bind sockets to `0.0.0.0:0`** (letting `bindProcessToNetwork(network)` route packets, just like `BebirdTube.Init(58090)`), with explicit local-IP fallback only when not process-bound.
6. **Do not send `STOP_CONF` (`66 39 01 00`)** during normal `StartScan` or `GetBoardInfo`.
7. **Always try `GetBoardInfo2` (`66 39 01 01 00`) and `probeBatteryAtDeviceAp` (`66 3A` with `1500 ms` timeout + `500 ms` retry)** when broadcast `StartScan` fails.
