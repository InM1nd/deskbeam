package com.deskbeam.tv;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageInstaller;
import android.net.Uri;
import android.provider.Settings;
import android.util.Log;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Updates from GitHub Releases, when the user presses the button. Whether the file is ours is for Android to say: it
 * installs over this app only what the same key signed.
 */
final class Updater {
    private static final String TAG = "DeskBeam", ASSET = "DeskBeam-tv.apk", ACTION = "com.deskbeam.tv.INSTALL";
    private static final String LATEST = "https://api.github.com/repos/InM1nd/deskbeam/releases/latest";
    private static final int MAX_APK = 64 << 20;

    interface Listener {
        /** On the main thread. */
        void updateAvailable(String version);

        /** {@code percent}, or -1: it did not work. */
        void updateProgress(int percent);
    }

    private final Activity activity;
    private final Listener listener;
    private final BroadcastReceiver result = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
            if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                activity.startActivity(intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class));
            } else if (status != PackageInstaller.STATUS_SUCCESS) {
                Log.w(TAG, "update refused: " + status + " " + intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE));
                listener.updateProgress(-1);
            }
        }
    };
    private volatile String url;
    private volatile boolean busy;

    Updater(Activity activity, Listener listener) {
        this.activity = activity;
        this.listener = listener;
        activity.registerReceiver(result, new IntentFilter(ACTION), Context.RECEIVER_NOT_EXPORTED);
    }

    void close() {
        activity.unregisterReceiver(result);
    }

    void check(String current) {
        new Thread(() -> {
            try {
                HttpURLConnection http = open(LATEST);
                http.setRequestProperty("Accept", "application/vnd.github+json");
                ByteArrayOutputStream body = new ByteArrayOutputStream();
                try (InputStream in = http.getInputStream()) {
                    copy(in, body, 2 << 20, 0);
                }
                JSONObject release = new JSONObject(new String(body.toByteArray(), StandardCharsets.UTF_8));
                String version = release.getString("tag_name").replaceFirst("^v", "");
                if (!newer(version, current)) return;
                JSONArray assets = release.getJSONArray("assets");
                for (int i = 0; i < assets.length(); i++) {
                    JSONObject asset = assets.getJSONObject(i);
                    if (!ASSET.equals(asset.getString("name"))) continue;
                    url = asset.getString("browser_download_url");
                    activity.runOnUiThread(() -> listener.updateAvailable(version));
                }
            } catch (IOException | JSONException e) {
                Log.i(TAG, "no update check: " + e);
            }
        }, "update-check").start();
    }

    void install() {
        if (busy || url == null) return;
        if (!activity.getPackageManager().canRequestPackageInstalls()) {
            // Android wants to hear it from the user once; the button waits for them to come back.
            try {
                activity.startActivity(new Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:" + activity.getPackageName())));
            } catch (android.content.ActivityNotFoundException e) {
                listener.updateProgress(-1);
            }
            return;
        }
        busy = true;
        new Thread(() -> {
            PackageInstaller installer = activity.getPackageManager().getPackageInstaller();
            int id = -1;
            try {
                HttpURLConnection http = open(url);
                PackageInstaller.SessionParams params = new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
                params.setAppPackageName(activity.getPackageName());
                params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
                id = installer.createSession(params);
                try (PackageInstaller.Session session = installer.openSession(id)) {
                    try (InputStream in = http.getInputStream(); OutputStream out = session.openWrite("apk", 0, -1)) {
                        copy(in, out, MAX_APK, http.getContentLength());
                        session.fsync(out);
                    }
                    // Mutable: the installer writes its answer into it.
                    session.commit(PendingIntent.getBroadcast(activity, id, new Intent(ACTION).setPackage(activity.getPackageName()),
                        PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_MUTABLE).getIntentSender());
                }
            } catch (IOException | RuntimeException e) {
                Log.w(TAG, "update failed", e);
                if (id >= 0) installer.abandonSession(id);
                activity.runOnUiThread(() -> listener.updateProgress(-1));
            } finally {
                busy = false;
            }
        }, "update").start();
    }

    private static HttpURLConnection open(String url) throws IOException {
        HttpURLConnection http = (HttpURLConnection) new URL(url).openConnection();
        http.setConnectTimeout(10_000);
        http.setReadTimeout(20_000);
        http.setRequestProperty("User-Agent", "DeskBeam-TV");
        if (http.getResponseCode() != 200) throw new IOException("HTTP " + http.getResponseCode());
        return http;
    }

    private void copy(InputStream in, OutputStream out, int limit, int expected) throws IOException {
        byte[] buffer = new byte[64 * 1024];
        int total = 0;
        for (int n; (n = in.read(buffer)) > 0; ) {
            if ((total += n) > limit) throw new IOException("too large");
            out.write(buffer, 0, n);
            if (expected > 0) {
                int percent = (int) (total * 100L / expected);
                activity.runOnUiThread(() -> listener.updateProgress(percent));
            }
        }
    }

    /** Releases only: anything that is not three plain numbers is not offered. */
    static boolean newer(String offered, String current) {
        String plain = "\\d{1,5}\\.\\d{1,5}\\.\\d{1,5}";
        if (!offered.matches(plain) || !current.matches(plain)) return false;
        String[] a = offered.split("\\."), b = current.split("\\.");
        for (int i = 0; i < 3; i++) {
            int d = Integer.parseInt(a[i]) - Integer.parseInt(b[i]);
            if (d != 0) return d > 0;
        }
        return false;
    }
}
