//! Device discovery and auto-detection for both Bebird protocol families:
//!
//! - HF active broadcast scan (`66 39 01 01` -> UDP `58090`, up to 5 chunks until `}`)
//! - HF direct AP probe (`66 39 01 01` and `66 3a` -> gateway / `<subnet>.1` / `192.168.5.1` / `192.168.10.1`)
//! - HF passive broadcast listener (UDP `58099`)
//! - ML active battery/board-info probe (`0x1017` / `0x1060` -> `<subnet>.123` / `192.168.10.123` / gateway)
//! - ML passive IP announcement listener (UDP `52110`)

use crate::protocol::hf::{self, HF_ANNOUNCE_PORT, HF_CTRL_PORT, HfControlClient};
use crate::protocol::ml::{ML_ANNOUNCE_PORT, MlControlClient};
use crate::protocol::{BoardInfo, HF_ALT_IP, HF_DEFAULT_IP, ML_DEFAULT_IP, ProtocolFamily};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A discovered Bebird camera on the local network.
#[derive(Debug, Clone)]
pub struct DiscoveredDevice {
    pub ip: Ipv4Addr,
    pub family: ProtocolFamily,
    pub board_info: Option<BoardInfo>,
    pub source: &'static str,
    pub last_seen: Instant,
}

/// Result of an active scan, including diagnostic details for troubleshooting.
#[derive(Debug, Clone)]
pub struct ScanReport {
    pub devices: Vec<DiscoveredDevice>,
    pub diagnostics: Vec<String>,
}

/// Returns `true` if `ip` is on one of the recognized camera SoftAP subnets:
/// `192.168.{4, 5, 10, 188}.x`.
#[must_use]
pub const fn is_camera_ap_subnet(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 192 && b == 168 && matches!(c, 4 | 5 | 10 | 188)
}

/// Returns `true` if `a` and `b` share the same `/24` IPv4 prefix.
#[must_use]
pub const fn same_subnet_24(a: Ipv4Addr, b: Ipv4Addr) -> bool {
    let oa = a.octets();
    let ob = b.octets();
    oa[0] == ob[0] && oa[1] == ob[1] && oa[2] == ob[2]
}

/// Best-effort probe of the local IPv4 address used to reach `target`, returning it ONLY if it
/// is on the same `/24` subnet (so cellular default routes are never mistaken for camera Wi-Fi).
#[must_use]
pub fn local_ipv4_for_same_subnet(
    target: Ipv4Addr,
    known_wifi_ips: &[Ipv4Addr],
) -> Option<Ipv4Addr> {
    if let Some(&ip) = known_wifi_ips
        .iter()
        .find(|&&ip| same_subnet_24(ip, target))
    {
        return Some(ip);
    }
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect(SocketAddrV4::new(target, 58090)).ok()?;
    match sock.local_addr().ok()? {
        SocketAddr::V4(v4) if same_subnet_24(*v4.ip(), target) => Some(*v4.ip()),
        _ => None,
    }
}

/// Computes the `/24` broadcast address for a local IPv4 address.
#[must_use]
pub const fn subnet_broadcast_24(ip: Ipv4Addr) -> Ipv4Addr {
    let [a, b, c, _] = ip.octets();
    Ipv4Addr::new(a, b, c, 255)
}

/// Computes `<a.b.c.host>` on the same `/24` subnet as `ip`.
#[must_use]
pub const fn subnet_host_24(ip: Ipv4Addr, host: u8) -> Ipv4Addr {
    let [a, b, c, _] = ip.octets();
    Ipv4Addr::new(a, b, c, host)
}

/// Performs an active scan for both HF and ML cameras across all provided local Wi-Fi IPs,
/// gateways, and default camera AP subnets, returning devices and step-by-step diagnostics.
#[must_use]
pub fn active_scan(
    wifi_local_ips: &[Ipv4Addr],
    gateways: &[Ipv4Addr],
    timeout: Duration,
) -> ScanReport {
    let mut found: BTreeMap<(Ipv4Addr, u8), DiscoveredDevice> = BTreeMap::new();
    let mut diagnostics = Vec::new();

    // Collect local bind IPs: prefer explicit Wi-Fi IPs, always include 0.0.0.0 fallback.
    let mut bind_ips: Vec<Option<Ipv4Addr>> = wifi_local_ips.iter().copied().map(Some).collect();
    if bind_ips.is_empty() {
        for probe in [HF_DEFAULT_IP, ML_DEFAULT_IP] {
            if let Some(local) = local_ipv4_for_same_subnet(probe, &[])
                && !bind_ips.contains(&Some(local))
            {
                bind_ips.push(Some(local));
            }
        }
    }
    bind_ips.push(None);

    // Helper to insert/merge without ever overwriting a valid BoardInfo with None.
    let merge_found = |map: &mut BTreeMap<(Ipv4Addr, u8), DiscoveredDevice>,
                       key: (Ipv4Addr, u8),
                       dev: DiscoveredDevice| {
        match map.get_mut(&key) {
            Some(existing) => {
                existing.last_seen = dev.last_seen;
                if dev.board_info.is_some() {
                    existing.board_info = dev.board_info;
                    existing.source = dev.source;
                }
            }
            None => {
                map.insert(key, dev);
            }
        }
    };

    // 1. HF broadcast scans on UDP 58090 in parallel across all bind/broadcast pairs,
    // stopping early as soon as any socket receives a valid BoardInfo.
    let mut bcast_pairs: Vec<(Option<Ipv4Addr>, Ipv4Addr)> = Vec::new();
    for &local in &bind_ips {
        if let Some(lip) = local {
            bcast_pairs.push((Some(lip), subnet_broadcast_24(lip)));
            bcast_pairs.push((Some(lip), Ipv4Addr::BROADCAST));
        } else {
            bcast_pairs.push((None, Ipv4Addr::BROADCAST));
        }
    }

    let bcast_done = AtomicBool::new(false);
    let bcast_results: Vec<_> = std::thread::scope(|s| {
        let handles: Vec<_> = bcast_pairs
            .into_iter()
            .map(|(local, bcast)| {
                let done = &bcast_done;
                s.spawn(move || {
                    let res = scan_hf_broadcast_cancellable(local, bcast, timeout, Some(done));
                    if let Ok((ref devs, _)) = res
                        && devs.iter().any(|d| d.board_info.is_some())
                    {
                        done.store(true, Ordering::Relaxed);
                    }
                    (local, bcast, res)
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });

    for (local, bcast, res) in bcast_results {
        match res {
            Ok((devs, bcast_diags)) => {
                diagnostics.extend(bcast_diags);
                if !devs.is_empty() {
                    diagnostics.push(format!(
                        "HF bcast {bcast} (from {local:?}): {} hit(s)",
                        devs.len()
                    ));
                }
                for dev in devs {
                    merge_found(&mut found, (dev.ip, 2), dev);
                }
            }
            Err(err) => {
                diagnostics.push(format!("HF bcast {bcast} (from {local:?}) err: {err}"));
            }
        }
    }

    // If broadcast scan already found an HF camera with valid BoardInfo (typical on a
    // camera SoftAP where only one camera exists), return immediately instead of spending
    // time probing fallback 192.168.10.1 / ML candidates.
    if found
        .values()
        .any(|d| d.family == ProtocolFamily::Hf && d.board_info.is_some())
    {
        return ScanReport {
            devices: found.into_values().collect(),
            diagnostics,
        };
    }

    // Build candidate unicast camera IPs from gateways + local Wi-Fi subnets + defaults
    let mut hf_candidates: Vec<Ipv4Addr> = Vec::new();
    let mut ml_candidates: Vec<Ipv4Addr> = Vec::new();
    let push_unique = |vec: &mut Vec<Ipv4Addr>, ip: Ipv4Addr| {
        if !ip.is_unspecified() && !ip.is_loopback() && !vec.contains(&ip) {
            vec.push(ip);
        }
    };

    for &gw in gateways {
        push_unique(&mut hf_candidates, gw);
        push_unique(&mut ml_candidates, gw);
    }
    for &lip in wifi_local_ips {
        push_unique(&mut hf_candidates, subnet_host_24(lip, 1));
        push_unique(&mut ml_candidates, subnet_host_24(lip, 123));
        push_unique(&mut ml_candidates, subnet_host_24(lip, 1));
    }
    push_unique(&mut hf_candidates, HF_DEFAULT_IP);
    push_unique(&mut hf_candidates, HF_ALT_IP);
    push_unique(&mut ml_candidates, ML_DEFAULT_IP);
    push_unique(&mut ml_candidates, HF_ALT_IP);

    diagnostics.push(format!(
        "Probing HF={hf_candidates:?}, ML={ml_candidates:?} in parallel via wifi_ips={wifi_local_ips:?}"
    ));

    // 2 & 3. Direct HF and ML unicast probes run concurrently so unresponsive IPs don't
    // serialize multi-second timeouts.
    let hf_to_probe: Vec<Ipv4Addr> = hf_candidates
        .into_iter()
        .filter(|ap_ip| {
            found
                .get(&(*ap_ip, 2))
                .is_none_or(|d| d.board_info.is_none())
        })
        .collect();

    let (hf_probe_results, ml_probe_results) = std::thread::scope(|s| {
        let hf_handles: Vec<_> = hf_to_probe
            .into_iter()
            .map(|ap_ip| {
                s.spawn(move || {
                    let mut diags = Vec::new();
                    let local = local_ipv4_for_same_subnet(ap_ip, wifi_local_ips);
                    let client = HfControlClient::new(ap_ip, local);
                    let dev = match client.get_board_info() {
                        Ok(info) => {
                            diags.push(format!(
                                "HF BoardInfo OK at {ap_ip}: model={}, soc={:?}, fw={:?}",
                                info.display_model(),
                                info.soc,
                                info.firmware
                            ));
                            Some(DiscoveredDevice {
                                ip: ap_ip,
                                family: ProtocolFamily::Hf,
                                board_info: Some(info),
                                source: "HF unicast 58090",
                                last_seen: Instant::now(),
                            })
                        }
                        Err(board_err) => {
                            diags.push(format!(
                                "HF unicast BoardInfo {ap_ip} (local={local:?}) err: {board_err}"
                            ));
                            if let Ok(batt) = client.get_battery(None) {
                                diags.push(format!(
                                    "HF battery probe OK at {ap_ip} ({}%)",
                                    batt.percent
                                ));
                                Some(DiscoveredDevice {
                                    ip: ap_ip,
                                    family: ProtocolFamily::Hf,
                                    board_info: None,
                                    source: "HF battery probe",
                                    last_seen: Instant::now(),
                                })
                            } else {
                                None
                            }
                        }
                    };
                    (ap_ip, dev, diags)
                })
            })
            .collect();

        let ml_handles: Vec<_> = ml_candidates
            .into_iter()
            .map(|ml_ip| {
                s.spawn(move || {
                    let mut diags = Vec::new();
                    let local = local_ipv4_for_same_subnet(ml_ip, wifi_local_ips);
                    let mut client = MlControlClient::new(ml_ip, local);
                    let dev = if let Ok(batt) = client.get_battery(None) {
                        diags.push(format!(
                            "ML battery probe OK at {ml_ip} ({}%)",
                            batt.percent
                        ));
                        let board_info = client.get_board_info().ok();
                        Some(DiscoveredDevice {
                            ip: ml_ip,
                            family: ProtocolFamily::Ml,
                            board_info,
                            source: "ML probe 50000",
                            last_seen: Instant::now(),
                        })
                    } else {
                        None
                    };
                    (ml_ip, dev, diags)
                })
            })
            .collect();

        let hf_res: Vec<_> = hf_handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect();
        let ml_res: Vec<_> = ml_handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect();
        (hf_res, ml_res)
    });

    for (ap_ip, dev, diags) in hf_probe_results {
        diagnostics.extend(diags);
        if let Some(d) = dev {
            merge_found(&mut found, (ap_ip, 2), d);
        }
    }
    for (ml_ip, dev, diags) in ml_probe_results {
        diagnostics.extend(diags);
        if let Some(d) = dev {
            found.insert((ml_ip, 1), d);
        }
    }

    ScanReport {
        devices: found.into_values().collect(),
        diagnostics,
    }
}

/// Sends `66 39 01 01` to `dest_ip:58090` (unconnected UDP) and collects Board Info JSON replies,
/// stopping per-IP accumulation as soon as a `'}'`-terminated payload arrives (matching
/// `BebirdTube.StartScan`). Returns discovered devices plus diagnostic lines.
pub fn scan_hf_broadcast(
    local_ip: Option<Ipv4Addr>,
    dest_ip: Ipv4Addr,
    timeout: Duration,
) -> std::io::Result<(Vec<DiscoveredDevice>, Vec<String>)> {
    scan_hf_broadcast_cancellable(local_ip, dest_ip, timeout, None)
}

fn scan_hf_broadcast_cancellable(
    local_ip: Option<Ipv4Addr>,
    dest_ip: Ipv4Addr,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> std::io::Result<(Vec<DiscoveredDevice>, Vec<String>)> {
    let bind_ip = local_ip.unwrap_or(Ipv4Addr::UNSPECIFIED);
    let sock = UdpSocket::bind(SocketAddrV4::new(bind_ip, 0))?;
    sock.set_broadcast(true)?;
    sock.set_read_timeout(Some(Duration::from_millis(100)))?;
    sock.send_to(
        &hf::cmd::START_CONF,
        SocketAddrV4::new(dest_ip, HF_CTRL_PORT),
    )?;

    let deadline = Instant::now() + timeout;
    // Maps responder IP -> (accumulated bytes, finished_on_close_brace)
    let mut chunks_by_ip: BTreeMap<Ipv4Addr, (Vec<u8>, bool)> = BTreeMap::new();
    let mut buf = [0u8; 4096];

    while Instant::now() < deadline && !cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        match sock.recv_from(&mut buf) {
            Ok((n, SocketAddr::V4(src))) if n > 0 => {
                let chunk = &buf[..n];
                let last_non_ws = chunk
                    .iter()
                    .rposition(|&b| b != 0 && !b.is_ascii_whitespace())
                    .map(|i| chunk[i]);
                // Match BebirdTube.StartScan / GetBoardInfo: ignore spurious short non-'}' packets
                if n < 5 && last_non_ws != Some(b'}') {
                    continue;
                }
                let entry = chunks_by_ip.entry(*src.ip()).or_default();
                if entry.1 {
                    // Already received a complete '}'-terminated JSON from this IP; ignore duplicates
                    continue;
                }
                entry.0.extend_from_slice(chunk);
                let end_byte = entry
                    .0
                    .iter()
                    .rposition(|&b| b != 0 && !b.is_ascii_whitespace())
                    .map(|i| entry.0[i]);
                if end_byte == Some(b'}') {
                    entry.1 = true;
                    // On camera SoftAPs there is only 1 camera; exit promptly once JSON completes.
                    break;
                }
            }
            _ => {}
        }
    }

    let mut results = Vec::new();
    let mut diagnostics = Vec::new();
    for (ip, (raw_bytes, _)) in chunks_by_ip {
        let raw_str = String::from_utf8_lossy(&raw_bytes);
        let board_info = match BoardInfo::parse_lenient(&raw_str) {
            Ok(info) => {
                diagnostics.push(format!(
                    "HF bcast {ip}: parsed {}B -> model={}, soc={:?}, fw={:?}",
                    raw_bytes.len(),
                    info.display_model(),
                    info.soc,
                    info.firmware
                ));
                Some(info)
            }
            Err(err) => {
                let preview: String = raw_str.chars().take(120).collect();
                let hex: Vec<String> = raw_bytes
                    .iter()
                    .take(12)
                    .map(|b| format!("{b:02X}"))
                    .collect();
                let msg = format!(
                    "HF bcast {ip}: parse err ({err}); {}B hex=[{}] txt={preview:?}",
                    raw_bytes.len(),
                    hex.join(" ")
                );
                log::warn!("{msg}");
                diagnostics.push(msg);
                None
            }
        };
        results.push(DiscoveredDevice {
            ip,
            family: ProtocolFamily::Hf,
            board_info,
            source: "HF broadcast 58090",
            last_seen: Instant::now(),
        });
    }
    Ok((results, diagnostics))
}

/// Spawns passive UDP listeners on port `58099` (`UdpListenerService` `{"ipaddr":...}` / HF
/// announcements) and port `52110` (ML IP announcements).
pub fn spawn_passive_listeners(
    stop: Arc<AtomicBool>,
    on_device: impl Fn(DiscoveredDevice) + Send + Sync + 'static,
) {
    let cb = Arc::new(on_device);

    // HF passive UDP 58099 listener (CommonPowerActivity40$8 / UdpListenerService)
    {
        let stop = Arc::clone(&stop);
        let cb = Arc::clone(&cb);
        let _ = std::thread::Builder::new()
            .name("hf-announce-58099".into())
            .spawn(move || {
                let Ok(sock) = bind_reuse_udp(HF_ANNOUNCE_PORT, Duration::from_millis(500)) else {
                    return;
                };
                let mut buf = [0u8; 4096];
                while !stop.load(Ordering::Relaxed) {
                    if let Ok((n, SocketAddr::V4(src))) = sock.recv_from(&mut buf)
                        && n > 0
                    {
                        let raw = String::from_utf8_lossy(&buf[..n]);
                        let parsed = BoardInfo::parse_lenient(&raw).ok();
                        // UdpListenerService packets carry {"ipaddr":"192.168.x.y"} rather than full BoardInfo
                        let announced_ip = parsed
                            .as_ref()
                            .and_then(|b| b.extra.get("ipaddr"))
                            .and_then(serde_json::Value::as_str)
                            .and_then(|s| s.trim().parse::<Ipv4Addr>().ok())
                            .unwrap_or_else(|| *src.ip());
                        let has_identity = parsed.as_ref().is_some_and(|b| {
                            b.model.is_some()
                                || b.nickname.is_some()
                                || b.soc.is_some()
                                || b.firmware.is_some()
                        });
                        let board_info = if has_identity {
                            parsed
                        } else {
                            // Follow up with unicast 58090 BoardInfo query so model is populated
                            HfControlClient::new(announced_ip, None)
                                .get_board_info()
                                .ok()
                        };
                        cb(DiscoveredDevice {
                            ip: announced_ip,
                            family: ProtocolFamily::Hf,
                            board_info,
                            source: "HF passive 58099",
                            last_seen: Instant::now(),
                        });
                    }
                }
            });
    }

    // ML passive UDP 52110 listener
    {
        let _ = std::thread::Builder::new()
            .name("ml-announce-52110".into())
            .spawn(move || {
                let Ok(sock) = bind_reuse_udp(ML_ANNOUNCE_PORT, Duration::from_millis(500)) else {
                    return;
                };
                let mut buf = [0u8; 512];
                while !stop.load(Ordering::Relaxed) {
                    if let Ok((n, SocketAddr::V4(src))) = sock.recv_from(&mut buf)
                        && n > 0
                    {
                        cb(DiscoveredDevice {
                            ip: *src.ip(),
                            family: ProtocolFamily::Ml,
                            board_info: None,
                            source: "ML passive 52110",
                            last_seen: Instant::now(),
                        });
                    }
                }
            });
    }
}

fn bind_reuse_udp(port: u16, timeout: Duration) -> std::io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    sock.set_read_timeout(Some(timeout))?;
    sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())?;
    Ok(UdpSocket::from(sock))
}
