package io.github.andrewrabert.bebird;

import android.app.Activity;
import android.content.Context;
import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.RouteInfo;
import android.net.wifi.WifiNetworkSpecifier;
import android.os.PatternMatcher;
import android.view.Window;
import android.view.WindowManager;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.util.ArrayList;
import java.util.List;

/**
 * Android 10+ (API 29+) helper loaded via InMemoryDexClassLoader to request an app-scoped
 * peer-to-peer Wi-Fi connection to a Bebird camera AP using WifiNetworkSpecifier.
 *
 * On Dual-STA phones, the rest of Android stays on the user's main Wi-Fi while this app
 * alone routes over the camera AP. On single-STA phones, mobile data stays active for other
 * apps and the main Wi-Fi is automatically restored when released.
 */
public final class BebirdWifiHelper {
    public static final int STATE_IDLE = 0;
    public static final int STATE_REQUESTING = 1;
    public static final int STATE_CONNECTED = 2;
    public static final int STATE_UNAVAILABLE = 3;
    public static final int STATE_LOST = 4;
    public static final int STATE_ERROR = 5;

    private final ConnectivityManager cm;
    private ConnectivityManager.NetworkCallback activeCallback;
    private volatile int state = STATE_IDLE;
    private volatile String statusMessage = "Idle";
    private volatile String localIpsCsv = "";
    private volatile String gatewaysCsv = "";
    private volatile long availableAtMs = 0L;

    public BebirdWifiHelper(final Activity activity) {
        this.cm = (ConnectivityManager) activity.getSystemService(Context.CONNECTIVITY_SERVICE);
        // Keep the screen awake while the app is in the foreground (camera viewing).
        try {
            activity.runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    Window w = activity.getWindow();
                    if (w != null) {
                        w.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
                    }
                }
            });
        } catch (Throwable ignored) {
        }
    }

    public synchronized void requestCameraWifi(String ssid, boolean exactSsid, String passphrase) {
        releaseInternal();
        if (cm == null) {
            state = STATE_ERROR;
            statusMessage = "ConnectivityManager unavailable";
            return;
        }
        String pattern = (ssid == null || ssid.isEmpty()) ? "bebird" : ssid;
        try {
            WifiNetworkSpecifier.Builder spec = new WifiNetworkSpecifier.Builder();
            if (exactSsid) {
                spec.setSsid(pattern);
            } else {
                spec.setSsidPattern(new PatternMatcher(pattern, PatternMatcher.PATTERN_PREFIX));
            }
            if (passphrase != null && !passphrase.isEmpty()) {
                spec.setWpa2Passphrase(passphrase);
            }

            NetworkRequest request = new NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .setNetworkSpecifier(spec.build())
                .build();

            ConnectivityManager.NetworkCallback cb = new ConnectivityManager.NetworkCallback() {
                @Override
                public void onAvailable(Network network) {
                    boolean bound = cm.bindProcessToNetwork(network);
                    extractNetworkAddresses(network);
                    availableAtMs = System.currentTimeMillis();
                    if (!localIpsCsv.isEmpty()) {
                        state = STATE_CONNECTED;
                        statusMessage = "App-only Wi-Fi connected (bound=" + bound
                            + ", ip=" + localIpsCsv + ", gw=" + gatewaysCsv + ")";
                    } else {
                        // Wait briefly for onLinkPropertiesChanged to deliver DHCP IPv4
                        statusMessage = "App-only Wi-Fi linked (bound=" + bound
                            + "), waiting for DHCP IP...";
                    }
                }

                @Override
                public void onLinkPropertiesChanged(Network network, LinkProperties lp) {
                    extractFromLinkProperties(lp);
                    if (!localIpsCsv.isEmpty() && availableAtMs > 0L) {
                        state = STATE_CONNECTED;
                        statusMessage = "App-only Wi-Fi ready (ip=" + localIpsCsv
                            + ", gw=" + gatewaysCsv + ")";
                    }
                }

                @Override
                public void onUnavailable() {
                    availableAtMs = 0L;
                    state = STATE_UNAVAILABLE;
                    statusMessage = "Camera Wi-Fi unavailable or cancelled";
                }

                @Override
                public void onLost(Network network) {
                    cm.bindProcessToNetwork(null);
                    availableAtMs = 0L;
                    localIpsCsv = "";
                    gatewaysCsv = "";
                    state = STATE_LOST;
                    statusMessage = "Camera Wi-Fi link lost";
                }
            };

            activeCallback = cb;
            state = STATE_REQUESTING;
            statusMessage = "Waiting for Android Wi-Fi chooser (" + pattern + ")...";
            cm.requestNetwork(request, cb, 30000);
        } catch (Throwable t) {
            state = STATE_ERROR;
            statusMessage = "WifiNetworkSpecifier failed: " + t.getMessage();
        }
    }

    public synchronized void release() {
        releaseInternal();
        state = STATE_IDLE;
        statusMessage = "Released app-only camera Wi-Fi";
    }

    private void releaseInternal() {
        if (cm != null && activeCallback != null) {
            try {
                cm.unregisterNetworkCallback(activeCallback);
            } catch (Throwable ignored) {
            }
            activeCallback = null;
        }
        if (cm != null) {
            try {
                cm.bindProcessToNetwork(null);
            } catch (Throwable ignored) {
            }
        }
        availableAtMs = 0L;
        localIpsCsv = "";
        gatewaysCsv = "";
    }

    private void extractNetworkAddresses(Network network) {
        if (cm == null) {
            return;
        }
        try {
            extractFromLinkProperties(cm.getLinkProperties(network));
        } catch (Throwable ignored) {
        }
    }

    private void extractFromLinkProperties(LinkProperties lp) {
        if (lp == null) {
            return;
        }
        List<String> ips = new ArrayList<>();
        for (LinkAddress la : lp.getLinkAddresses()) {
            InetAddress addr = la.getAddress();
            if (addr instanceof Inet4Address && !addr.isLoopbackAddress()) {
                String host = addr.getHostAddress();
                if (host != null && !ips.contains(host)) {
                    ips.add(host);
                }
            }
        }
        List<String> gws = new ArrayList<>();
        for (RouteInfo ri : lp.getRoutes()) {
            InetAddress gw = ri.getGateway();
            if (gw instanceof Inet4Address && !gw.isLoopbackAddress() && !gw.isAnyLocalAddress()) {
                String host = gw.getHostAddress();
                if (host != null && !gws.contains(host)) {
                    gws.add(host);
                }
            }
        }
        localIpsCsv = joinCsv(ips);
        gatewaysCsv = joinCsv(gws);
    }

    private static String joinCsv(List<String> items) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < items.size(); i++) {
            if (i > 0) {
                sb.append(',');
            }
            sb.append(items.get(i));
        }
        return sb.toString();
    }

    public int getState() {
        // Fallback: if onAvailable fired >1.5s ago without an onLinkPropertiesChanged IPv4,
        // still mark connected so wildcard 0.0.0.0 sockets can probe over the bound network.
        if (state == STATE_REQUESTING
                && availableAtMs > 0L
                && (System.currentTimeMillis() - availableAtMs) >= 1500L) {
            state = STATE_CONNECTED;
            statusMessage = "App-only Wi-Fi connected (no DHCP IP reported; using bound network)";
        }
        return state;
    }

    public String getStatusMessage() {
        return statusMessage;
    }

    public String getLocalIpsCsv() {
        return localIpsCsv;
    }

    public String getGatewaysCsv() {
        return gatewaysCsv;
    }
}
