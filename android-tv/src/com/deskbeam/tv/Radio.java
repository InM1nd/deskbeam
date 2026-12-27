package com.deskbeam.tv;

import android.Manifest;
import android.content.Context;
import android.content.pm.PackageManager;
import android.net.wifi.WifiManager;
import android.net.wifi.p2p.WifiP2pManager;
import android.util.Log;

/**
 * Keeps the TV's Wi-Fi on the Mac's channel during a share.
 *
 * A TV that can receive Miracast listens for Wi-Fi Direct all day, and for that its only radio leaves the channel
 * every second: 80 ms without a packet, measured on a TCL Google TV (G08), or five frames that then arrive at once. Android
 * lets any app stop the listening. It is started again after the share, or the TV would stay invisible to Miracast
 * until its next standby.
 */
final class Radio {
    private final Context context;
    private final WifiManager.WifiLock lock;
    private final WifiP2pManager p2p;
    private final WifiP2pManager.Channel channel;
    private boolean held;

    Radio(Context context) {
        this.context = context;
        lock = context.getSystemService(WifiManager.class).createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "DeskBeam");
        lock.setReferenceCounted(false);
        p2p = context.getSystemService(WifiP2pManager.class);
        channel = p2p == null ? null : p2p.initialize(context, context.getMainLooper(), null);
    }

    void hold() {
        if (held) return;
        held = true;
        lock.acquire();
        // Only what can be put back.
        if (channel != null && mayListen()) p2p.stopListening(channel, new Result("stop"));
    }

    void release() {
        if (!held) return;
        held = false;
        lock.release();
        if (channel != null && mayListen()) p2p.startListening(channel, new Result("start"));
    }

    boolean mayListen() {
        return context.checkSelfPermission(Manifest.permission.NEARBY_WIFI_DEVICES) == PackageManager.PERMISSION_GRANTED;
    }

    private static final class Result implements WifiP2pManager.ActionListener {
        private final String what;

        Result(String what) {
            this.what = what;
        }

        @Override
        public void onSuccess() {
            Log.i("DeskBeam", "Wi-Fi Direct listening: " + what);
        }

        @Override
        public void onFailure(int reason) {
            Log.w("DeskBeam", "Wi-Fi Direct listening: " + what + " failed, " + reason);
        }
    }
}
