//! Android platform integration via JNI (`jni 0.22` + `winit` `AndroidApp`):
//! - System bar & display cutout safe-area insets (`WindowInsets`)
//! - `WifiManager.MulticastLock` & `WifiManager.WifiLock` (low-latency UDP streaming)
//! - `ConnectivityManager.bindProcessToNetwork()` + `LinkProperties` IPv4/gateway inspection
//! - `java.net.NetworkInterface` IPv4 fallback enumeration
//! - Runtime permission request helper for Wi-Fi / BLE discovery

#![cfg(target_os = "android")]

use eframe::egui::epaint::MarginF32;
use jni::objects::{JClass, JObject, JObjectArray, JString, JValue, JValueOwned};
use jni::refs::Global;
use jni::{JavaVM, jni_sig, jni_str};
use std::net::Ipv4Addr;
use winit::platform::android::activity::AndroidApp;

/// Embedded DEX compiled from `android/BebirdWifiHelper.java` by `build.rs`.
const WIFI_HELPER_DEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/bebird_wifi_helper.dex"));

/// State of an app-scoped `WifiNetworkSpecifier` connection request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiRequestState {
    Idle,
    Requesting,
    Connected,
    Unavailable,
    Lost,
    Error,
}

impl WifiRequestState {
    const fn from_java(code: i32) -> Self {
        match code {
            1 => Self::Requesting,
            2 => Self::Connected,
            3 => Self::Unavailable,
            4 => Self::Lost,
            5 => Self::Error,
            _ => Self::Idle,
        }
    }
}

/// Live status snapshot of the app-scoped `WifiNetworkSpecifier` link.
#[derive(Debug, Clone)]
pub struct WifiRequestStatus {
    pub state: WifiRequestState,
    pub message: String,
    pub local_ips: Vec<Ipv4Addr>,
    pub gateways: Vec<Ipv4Addr>,
}

/// Snapshot of Android Wi-Fi network binding and discovered IPv4 addresses/gateways.
#[derive(Debug, Clone, Default)]
pub struct AndroidWifiInfo {
    pub bound: bool,
    pub local_ips: Vec<Ipv4Addr>,
    pub gateways: Vec<Ipv4Addr>,
    pub summary: String,
}

/// Safe-area inset reader, Wi-Fi locks, and app-scoped camera Wi-Fi manager for Android.
pub struct AndroidPlatform {
    app: AndroidApp,
    _wifi_locks: Option<WifiLocks>,
    wifi_helper: Option<WifiHelperHandle>,
}

impl AndroidPlatform {
    #[must_use]
    pub fn new(app: AndroidApp) -> Self {
        let wifi_locks = WifiLocks::acquire(&app).ok();
        let wifi_helper = match WifiHelperHandle::load(&app) {
            Ok(h) => Some(h),
            Err(err) => {
                log::error!("Failed to load BebirdWifiHelper DEX: {err}");
                None
            }
        };
        if let Err(err) = bind_wifi_network(&app) {
            log::warn!("Initial Wi-Fi network bind skipped: {err}");
        }
        Self {
            app,
            _wifi_locks: wifi_locks,
            wifi_helper,
        }
    }

    #[must_use]
    pub fn app(&self) -> &AndroidApp {
        &self.app
    }

    /// Launches the Android 10+ `WifiNetworkSpecifier` system chooser for an app-only camera Wi-Fi link.
    pub fn request_camera_wifi(
        &self,
        ssid: &str,
        exact_ssid: bool,
        passphrase: &str,
    ) -> Result<(), jni::errors::Error> {
        let helper = self
            .wifi_helper
            .as_ref()
            .ok_or(jni::errors::Error::NullPtr("BebirdWifiHelper not loaded"))?;
        helper.request(&self.app, ssid, exact_ssid, passphrase)
    }

    /// Releases the app-only camera Wi-Fi link so Android restores normal Wi-Fi routing.
    pub fn release_camera_wifi(&self) -> Result<(), jni::errors::Error> {
        if let Some(helper) = &self.wifi_helper {
            helper.release(&self.app)?;
        }
        clear_wifi_binding(&self.app)
    }

    /// Polls the current state, status message, IPv4 addresses, and gateways of the app-only Wi-Fi link.
    #[must_use]
    pub fn poll_camera_wifi(&self) -> Option<WifiRequestStatus> {
        let helper = self.wifi_helper.as_ref()?;
        helper.poll(&self.app).ok()
    }

    /// Re-binds the Android process to an active Wi-Fi network (preferring a camera SoftAP
    /// in `192.168.{4,5,10,188}.x` or without internet validation) and returns its IPv4 info.
    pub fn bind_camera_wifi(&self) -> Result<AndroidWifiInfo, jni::errors::Error> {
        bind_wifi_network(&self.app)
    }

    /// Clears explicit process network binding back to system default.
    pub fn clear_network_binding(&self) -> Result<(), jni::errors::Error> {
        clear_wifi_binding(&self.app)
    }

    /// Requests Android runtime permissions needed for Wi-Fi/BLE camera discovery.
    pub fn request_discovery_permissions(&self) -> Result<(), jni::errors::Error> {
        // SAFETY: VM pointer outlives the NativeActivity.
        let vm = unsafe { JavaVM::from_raw(self.app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| {
            // SAFETY: Activity pointer is valid for the lifetime of the app.
            let activity = unsafe { JObject::from_raw(env, self.app.activity_as_ptr().cast()) };
            let perms = [
                "android.permission.ACCESS_FINE_LOCATION",
                "android.permission.BLUETOOTH_SCAN",
                "android.permission.BLUETOOTH_CONNECT",
            ];
            let first = JString::from_str(env, perms[0])?;
            let arr = JObjectArray::<JString>::new(env, perms.len(), &first)?;
            for (i, p) in perms.iter().enumerate().skip(1) {
                let s = JString::from_str(env, p)?;
                arr.set_element(env, i, &s)?;
            }
            let _ = env.call_method(
                &activity,
                jni_str!("requestPermissions"),
                jni_sig!("([Ljava/lang/String;I)V"),
                &[JValue::Object(&arr), JValue::Int(1001)],
            );
            Ok(())
        })
    }

    /// Returns system bar & cutout insets in physical pixels.
    pub fn safe_area_pixels(&self) -> Result<MarginF32, jni::errors::Error> {
        // SAFETY: VM pointer outlives the NativeActivity.
        let vm = unsafe { JavaVM::from_raw(self.app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| {
            // SAFETY: Activity pointer is valid for the lifetime of the app.
            let activity = unsafe { JObject::from_raw(env, self.app.activity_as_ptr().cast()) };
            let window = env
                .call_method(
                    &activity,
                    jni_str!("getWindow"),
                    jni_sig!("()Landroid/view/Window;"),
                    &[],
                )?
                .l()?;
            let view = env
                .call_method(
                    &window,
                    jni_str!("getDecorView"),
                    jni_sig!("()Landroid/view/View;"),
                    &[],
                )?
                .l()?;
            let insets = env
                .call_method(
                    &view,
                    jni_str!("getRootWindowInsets"),
                    jni_sig!("()Landroid/view/WindowInsets;"),
                    &[],
                )?
                .l()?;
            if insets.is_null() {
                return Ok(MarginF32::default());
            }
            let left = env
                .call_method(
                    &insets,
                    jni_str!("getSystemWindowInsetLeft"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?;
            let right = env
                .call_method(
                    &insets,
                    jni_str!("getSystemWindowInsetRight"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?;
            let top = env
                .call_method(
                    &insets,
                    jni_str!("getSystemWindowInsetTop"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?;
            let bottom = env
                .call_method(
                    &insets,
                    jni_str!("getSystemWindowInsetBottom"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?;
            #[allow(clippy::cast_precision_loss)]
            Ok(MarginF32 {
                left: left as f32,
                right: right as f32,
                top: top as f32,
                bottom: bottom as f32,
            })
        })
    }
}

/// Holds Android `MulticastLock` and low-latency `WifiLock` while the app is open.
struct WifiLocks {
    multicast: Option<Global<JObject<'static>>>,
    wifi: Option<Global<JObject<'static>>>,
}

impl WifiLocks {
    fn acquire(app: &AndroidApp) -> Result<Self, jni::errors::Error> {
        // SAFETY: VM pointer outlives the NativeActivity.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| {
            // SAFETY: Activity pointer is valid for the lifetime of the app.
            let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };
            let svc = env.new_string("wifi")?;
            let manager = env
                .call_method(
                    &activity,
                    jni_str!("getSystemService"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                    &[JValue::Object(&svc)],
                )?
                .l()?;
            if manager.is_null() {
                return Ok(Self {
                    multicast: None,
                    wifi: None,
                });
            }

            let tag = env.new_string("bebird-rs")?;
            let mlock = env
                .call_method(
                    &manager,
                    jni_str!("createMulticastLock"),
                    jni_sig!("(Ljava/lang/String;)Landroid/net/wifi/WifiManager$MulticastLock;"),
                    &[JValue::Object(&tag)],
                )
                .and_then(JValueOwned::l)
                .ok()
                .and_then(|lock| {
                    let _ = env.call_method(
                        &lock,
                        jni_str!("setReferenceCounted"),
                        jni_sig!("(Z)V"),
                        &[JValue::Bool(false)],
                    );
                    env.call_method(&lock, jni_str!("acquire"), jni_sig!("()V"), &[])
                        .ok()?;
                    env.new_global_ref(lock).ok()
                });

            // WIFI_MODE_FULL_LOW_LATENCY = 4 (Android 10+ / minSdk 29)
            let wlock = env
                .call_method(
                    &manager,
                    jni_str!("createWifiLock"),
                    jni_sig!("(ILjava/lang/String;)Landroid/net/wifi/WifiManager$WifiLock;"),
                    &[JValue::Int(4), JValue::Object(&tag)],
                )
                .and_then(JValueOwned::l)
                .ok()
                .and_then(|lock| {
                    env.call_method(&lock, jni_str!("acquire"), jni_sig!("()V"), &[])
                        .ok()?;
                    env.new_global_ref(lock).ok()
                });

            Ok(Self {
                multicast: mlock,
                wifi: wlock,
            })
        })
    }
}

impl Drop for WifiLocks {
    fn drop(&mut self) {
        if let Ok(vm) = JavaVM::singleton() {
            let _ = vm.attach_current_thread(|env| -> Result<(), jni::errors::Error> {
                if let Some(lock) = &self.multicast {
                    let _ =
                        env.call_method(lock.as_ref(), jni_str!("release"), jni_sig!("()V"), &[]);
                }
                if let Some(lock) = &self.wifi {
                    let _ =
                        env.call_method(lock.as_ref(), jni_str!("release"), jni_sig!("()V"), &[]);
                }
                Ok(())
            });
        }
    }
}

fn parse_inet_ipv4(env: &mut jni::Env<'_>, addr_obj: &JObject<'_>) -> Option<Ipv4Addr> {
    if addr_obj.is_null() {
        return None;
    }
    let host = env
        .call_method(
            addr_obj,
            jni_str!("getHostAddress"),
            jni_sig!("()Ljava/lang/String;"),
            &[],
        )
        .ok()?
        .l()
        .ok()?;
    if host.is_null() {
        return None;
    }
    // SAFETY: `getHostAddress()` returns `java.lang.String`.
    let jstr = unsafe { JString::from_raw(env, host.into_raw()) };
    let s = jstr.to_string();
    let ip: Ipv4Addr = s.parse().ok()?;
    if ip.is_loopback() || ip.is_unspecified() {
        return None;
    }
    Some(ip)
}

fn extract_link_ips_and_gateways(
    env: &mut jni::Env<'_>,
    cm: &JObject<'_>,
    net: &JObject<'_>,
) -> (Vec<Ipv4Addr>, Vec<Ipv4Addr>) {
    let mut ips = Vec::new();
    let mut gws = Vec::new();

    let Ok(lp_val) = env.call_method(
        cm,
        jni_str!("getLinkProperties"),
        jni_sig!("(Landroid/net/Network;)Landroid/net/LinkProperties;"),
        &[JValue::Object(net)],
    ) else {
        return (ips, gws);
    };
    let Ok(lp) = lp_val.l() else {
        return (ips, gws);
    };
    if lp.is_null() {
        return (ips, gws);
    }

    // LinkProperties.getLinkAddresses()
    if let Ok(list) = env
        .call_method(
            &lp,
            jni_str!("getLinkAddresses"),
            jni_sig!("()Ljava/util/List;"),
            &[],
        )
        .and_then(JValueOwned::l)
        && !list.is_null()
        && let Ok(size) = env
            .call_method(&list, jni_str!("size"), jni_sig!("()I"), &[])
            .and_then(JValueOwned::i)
    {
        for i in 0..size {
            if let Ok(la) = env
                .call_method(
                    &list,
                    jni_str!("get"),
                    jni_sig!("(I)Ljava/lang/Object;"),
                    &[JValue::Int(i)],
                )
                .and_then(JValueOwned::l)
                && !la.is_null()
                && let Ok(addr) = env
                    .call_method(
                        &la,
                        jni_str!("getAddress"),
                        jni_sig!("()Ljava/net/InetAddress;"),
                        &[],
                    )
                    .and_then(JValueOwned::l)
                && let Some(ip) = parse_inet_ipv4(env, &addr)
                && !ips.contains(&ip)
            {
                ips.push(ip);
            }
        }
    }

    // LinkProperties.getRoutes() -> RouteInfo.getGateway()
    if let Ok(routes) = env
        .call_method(
            &lp,
            jni_str!("getRoutes"),
            jni_sig!("()Ljava/util/List;"),
            &[],
        )
        .and_then(JValueOwned::l)
        && !routes.is_null()
        && let Ok(size) = env
            .call_method(&routes, jni_str!("size"), jni_sig!("()I"), &[])
            .and_then(JValueOwned::i)
    {
        for i in 0..size {
            if let Ok(ri) = env
                .call_method(
                    &routes,
                    jni_str!("get"),
                    jni_sig!("(I)Ljava/lang/Object;"),
                    &[JValue::Int(i)],
                )
                .and_then(JValueOwned::l)
                && !ri.is_null()
                && let Ok(gw) = env
                    .call_method(
                        &ri,
                        jni_str!("getGateway"),
                        jni_sig!("()Ljava/net/InetAddress;"),
                        &[],
                    )
                    .and_then(JValueOwned::l)
                && let Some(ip) = parse_inet_ipv4(env, &gw)
                && !gws.contains(&ip)
            {
                gws.push(ip);
            }
        }
    }

    (ips, gws)
}

/// Finds a Wi-Fi `android.net.Network` (preferring an unvalidated camera SoftAP or recognized
/// camera subnet), binds the process to it, and returns its IPv4 addresses and gateways.
fn bind_wifi_network(app: &AndroidApp) -> Result<AndroidWifiInfo, jni::errors::Error> {
    // SAFETY: VM pointer outlives the NativeActivity.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    vm.attach_current_thread(|env| {
        // SAFETY: Activity pointer is valid for the lifetime of the app.
        let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };
        let svc = env.new_string("connectivity")?;
        let cm = env
            .call_method(
                &activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[JValue::Object(&svc)],
            )?
            .l()?;
        if cm.is_null() {
            return Ok(AndroidWifiInfo {
                summary: "ConnectivityManager unavailable".into(),
                ..Default::default()
            });
        }
        let networks_obj = env
            .call_method(
                &cm,
                jni_str!("getAllNetworks"),
                jni_sig!("()[Landroid/net/Network;"),
                &[],
            )?
            .l()?;
        if networks_obj.is_null() {
            return Ok(AndroidWifiInfo {
                summary: "getAllNetworks returned null".into(),
                ..Default::default()
            });
        }
        // SAFETY: `getAllNetworks()` returns an `android.net.Network[]` (Object array).
        let networks =
            unsafe { JObjectArray::<JObject<'_>>::from_raw(env, networks_obj.into_raw()) };
        let len = networks.len(env)?;

        // Score candidates: 3 = Wi-Fi in camera AP subnet, 2 = Wi-Fi unvalidated, 1 = any Wi-Fi
        let mut best_score = 0u8;
        let mut best_net: Option<JObject<'_>> = None;
        let mut best_ips = Vec::new();
        let mut best_gws = Vec::new();
        let mut all_wifi_ips = Vec::new();

        for i in 0..len {
            let net = networks.get_element(env, i)?;
            if net.is_null() {
                continue;
            }
            let caps = env
                .call_method(
                    &cm,
                    jni_str!("getNetworkCapabilities"),
                    jni_sig!("(Landroid/net/Network;)Landroid/net/NetworkCapabilities;"),
                    &[JValue::Object(&net)],
                )?
                .l()?;
            if caps.is_null() {
                continue;
            }
            // NetworkCapabilities.TRANSPORT_WIFI == 1
            let is_wifi = env
                .call_method(
                    &caps,
                    jni_str!("hasTransport"),
                    jni_sig!("(I)Z"),
                    &[JValue::Int(1)],
                )?
                .z()?;
            if !is_wifi {
                continue;
            }
            // NetworkCapabilities.NET_CAPABILITY_VALIDATED == 16
            let validated = env
                .call_method(
                    &caps,
                    jni_str!("hasCapability"),
                    jni_sig!("(I)Z"),
                    &[JValue::Int(16)],
                )?
                .z()?;

            let (ips, gws) = extract_link_ips_and_gateways(env, &cm, &net);
            for &ip in &ips {
                if !all_wifi_ips.contains(&ip) {
                    all_wifi_ips.push(ip);
                }
            }
            let in_cam_subnet = ips
                .iter()
                .any(|&ip| crate::protocol::discovery::is_camera_ap_subnet(ip));
            let score = if in_cam_subnet {
                3
            } else if !validated {
                2
            } else {
                1
            };
            if score > best_score {
                best_score = score;
                best_net = Some(net);
                best_ips = ips;
                best_gws = gws;
            }
        }

        if let Some(target) = best_net {
            let bound = env
                .call_method(
                    &cm,
                    jni_str!("bindProcessToNetwork"),
                    jni_sig!("(Landroid/net/Network;)Z"),
                    &[JValue::Object(&target)],
                )?
                .z()?;
            let summary = format!(
                "Wi-Fi bound={bound}, ip={best_ips:?}, gw={best_gws:?} (all_wifi={all_wifi_ips:?})"
            );
            Ok(AndroidWifiInfo {
                bound,
                local_ips: if best_ips.is_empty() {
                    all_wifi_ips
                } else {
                    best_ips
                },
                gateways: best_gws,
                summary,
            })
        } else {
            Ok(AndroidWifiInfo {
                bound: false,
                local_ips: all_wifi_ips,
                gateways: Vec::new(),
                summary: format!("No Wi-Fi network found (scanned {len} Android networks)"),
            })
        }
    })
}

fn clear_wifi_binding(app: &AndroidApp) -> Result<(), jni::errors::Error> {
    // SAFETY: VM pointer outlives the NativeActivity.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    vm.attach_current_thread(|env| {
        // SAFETY: Activity pointer is valid for the lifetime of the app.
        let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };
        let svc = env.new_string("connectivity")?;
        let cm = env
            .call_method(
                &activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[JValue::Object(&svc)],
            )?
            .l()?;
        if !cm.is_null() {
            let _ = env.call_method(
                &cm,
                jni_str!("bindProcessToNetwork"),
                jni_sig!("(Landroid/net/Network;)Z"),
                &[JValue::Object(&JObject::null())],
            );
        }
        Ok(())
    })
}

/// Global JNI reference to our `BebirdWifiHelper` instance loaded via `InMemoryDexClassLoader`.
struct WifiHelperHandle {
    instance: Global<JObject<'static>>,
}

impl WifiHelperHandle {
    fn load(app: &AndroidApp) -> Result<Self, jni::errors::Error> {
        // SAFETY: VM pointer outlives the NativeActivity.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| {
            // SAFETY: Activity pointer is valid for the lifetime of the app.
            let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };

            let dex_arr = env.byte_array_from_slice(WIFI_HELPER_DEX)?;
            let bb_cls = env.find_class(jni_str!("java/nio/ByteBuffer"))?;
            let byte_buf = env
                .call_static_method(
                    &bb_cls,
                    jni_str!("wrap"),
                    jni_sig!("([B)Ljava/nio/ByteBuffer;"),
                    &[JValue::Object(&dex_arr)],
                )?
                .l()?;

            let parent_loader = env
                .call_method(
                    &activity,
                    jni_str!("getClassLoader"),
                    jni_sig!("()Ljava/lang/ClassLoader;"),
                    &[],
                )?
                .l()?;

            let dex_loader_cls =
                env.find_class(jni_str!("dalvik/system/InMemoryDexClassLoader"))?;
            let dex_loader = env.new_object(
                &dex_loader_cls,
                jni_sig!("(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V"),
                &[JValue::Object(&byte_buf), JValue::Object(&parent_loader)],
            )?;

            let cls_name = env.new_string("io.github.andrewrabert.bebird.BebirdWifiHelper")?;
            let loaded_obj = env
                .call_method(
                    &dex_loader,
                    jni_str!("loadClass"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
                    &[JValue::Object(&cls_name)],
                )?
                .l()?;
            // SAFETY: `loadClass()` returns `java.lang.Class`.
            let helper_cls = unsafe { JClass::from_raw(env, loaded_obj.into_raw()) };

            let instance = env.new_object(
                &helper_cls,
                jni_sig!("(Landroid/app/Activity;)V"),
                &[JValue::Object(&activity)],
            )?;
            Ok(Self {
                instance: env.new_global_ref(instance)?,
            })
        })
    }

    fn request(
        &self,
        app: &AndroidApp,
        ssid: &str,
        exact_ssid: bool,
        passphrase: &str,
    ) -> Result<(), jni::errors::Error> {
        // SAFETY: VM pointer outlives the NativeActivity.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| {
            let j_ssid = env.new_string(ssid)?;
            let j_pass = env.new_string(passphrase)?;
            env.call_method(
                self.instance.as_ref(),
                jni_str!("requestCameraWifi"),
                jni_sig!("(Ljava/lang/String;ZLjava/lang/String;)V"),
                &[
                    JValue::Object(&j_ssid),
                    JValue::Bool(exact_ssid),
                    JValue::Object(&j_pass),
                ],
            )?;
            Ok(())
        })
    }

    fn release(&self, app: &AndroidApp) -> Result<(), jni::errors::Error> {
        // SAFETY: VM pointer outlives the NativeActivity.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| {
            env.call_method(
                self.instance.as_ref(),
                jni_str!("release"),
                jni_sig!("()V"),
                &[],
            )?;
            Ok(())
        })
    }

    fn poll(&self, app: &AndroidApp) -> Result<WifiRequestStatus, jni::errors::Error> {
        // SAFETY: VM pointer outlives the NativeActivity.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
        vm.attach_current_thread(|env| {
            let code = env
                .call_method(
                    self.instance.as_ref(),
                    jni_str!("getState"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?;
            let msg_obj = env
                .call_method(
                    self.instance.as_ref(),
                    jni_str!("getStatusMessage"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            let ips_obj = env
                .call_method(
                    self.instance.as_ref(),
                    jni_str!("getLocalIpsCsv"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;
            let gws_obj = env
                .call_method(
                    self.instance.as_ref(),
                    jni_str!("getGatewaysCsv"),
                    jni_sig!("()Ljava/lang/String;"),
                    &[],
                )?
                .l()?;

            let to_rust_string = |env: &mut jni::Env<'_>, obj: JObject<'_>| -> String {
                if obj.is_null() {
                    return String::new();
                }
                // SAFETY: caller ensures `obj` is a `java.lang.String`.
                let js = unsafe { JString::from_raw(env, obj.into_raw()) };
                js.to_string()
            };

            let message = to_rust_string(env, msg_obj);
            let ips_csv = to_rust_string(env, ips_obj);
            let gws_csv = to_rust_string(env, gws_obj);

            let parse_csv = |csv: &str| -> Vec<Ipv4Addr> {
                csv.split(',')
                    .filter_map(|s| s.trim().parse::<Ipv4Addr>().ok())
                    .collect()
            };

            Ok(WifiRequestStatus {
                state: WifiRequestState::from_java(code),
                message,
                local_ips: parse_csv(&ips_csv),
                gateways: parse_csv(&gws_csv),
            })
        })
    }
}

impl Drop for WifiHelperHandle {
    fn drop(&mut self) {
        if let Ok(vm) = JavaVM::singleton() {
            let _ = vm.attach_current_thread(|env| -> Result<(), jni::errors::Error> {
                let _ = env.call_method(
                    self.instance.as_ref(),
                    jni_str!("release"),
                    jni_sig!("()V"),
                    &[],
                );
                Ok(())
            });
        }
    }
}
