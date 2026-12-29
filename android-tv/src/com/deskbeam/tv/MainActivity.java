package com.deskbeam.tv;

import android.app.Activity;
import android.content.Context;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.StateListDrawable;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.os.Bundle;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;

/** The whole app: a surface for the picture of a Mac or a PC, and over it what to do when there is none. */
public final class MainActivity extends Activity implements Link.Listener, Pcs.Listener, Screen.Listener, Updater.Listener, SurfaceHolder.Callback {
    private static final int ACCENT = 0xFF2EDBB8, BACKGROUND = 0xFF0B1012, KEY = 0xFF1C2628, SECONDARY = 0xFF9FB0B3, FAILURE = 0xFFFF8C73;
    /** Protocol §2: no 0 O 1 I L U. */
    private static final String ALPHABET = "23456789ABCDEFGHJKMNPQRSTVWXYZ";
    private static final int CODE_LENGTH = 12;

    private FrameLayout root;
    private SurfaceView surface;
    private LinearLayout panel, keys, actions;
    private TextView title, hint, codeText, update, otherMac, addPc, numbers;
    private final StringBuilder code = new StringBuilder();
    private AudioFocusRequest focus;
    private Radio radio;
    private Updater updater;
    private final Screen screen = new Screen(this);
    private Link link;
    private Pcs pcs;
    private boolean streaming;
    /** The user asked to enter a code while paired: what the link reports meanwhile waits in the two below. */
    private boolean choosing;
    /** Likewise while the code for a PC is shown. */
    private boolean showingCode;
    private Link.State last = Link.State.SEARCHING;
    private String lastMac;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);
        surface = new SurfaceView(this);
        surface.getHolder().addCallback(this);
        root.addView(surface, new FrameLayout.LayoutParams(-1, -1, Gravity.CENTER));
        numbers = new TextView(this);
        numbers.setTextSize(14);
        numbers.setTextColor(Color.WHITE);
        numbers.setTypeface(Typeface.MONOSPACE);
        numbers.setPadding(dp(10), dp(4), dp(10), dp(4));
        numbers.setBackgroundColor(0xB0000000);
        numbers.setVisibility(View.GONE);
        root.addView(numbers, new FrameLayout.LayoutParams(-2, -2, Gravity.TOP | Gravity.START));
        root.addView(buildPanel(), new FrameLayout.LayoutParams(-1, -1));
        setContentView(root);
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN).build();
        radio = new Radio(this);
        updater = new Updater(this, this);
        updater.check(Link.version(this));
        if (!radio.mayListen()) requestPermissions(new String[] {android.Manifest.permission.NEARBY_WIFI_DEVICES}, 0);
    }

    @Override
    protected void onStart() {
        super.onStart();
        link = new Link(this, screen, this);
        pcs = new Pcs(this, screen, this);
        int height = getIntent().getIntExtra("height", 0);
        if (height == 1080 || height == 1440 || height == 2160) link.setHeight(height);
        if (surface.getHolder().getSurface().isValid()) screen.setSurface(surface.getHolder().getSurface());
        link.start();
        pcs.start();
    }

    @Override
    protected void onStop() {
        link.close();
        pcs.close();
        choosing = showingCode = false;
        showPanel();
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        updater.close();
        super.onDestroy();
    }

    // Updates

    @Override
    public void updateAvailable(String version) {
        update.setText(getString(R.string.update, version));
        update.setVisibility(View.VISIBLE);
    }

    @Override
    public void updateProgress(int percent) {
        update.setText(percent < 0 ? getString(R.string.update_failed) : getString(R.string.updating, percent));
    }

    // The surface

    @Override
    public void surfaceCreated(SurfaceHolder holder) {
        screen.setSurface(holder.getSurface());
    }

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {}

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        screen.setSurface(null);
        endShare();
    }

    /** The sender stops too. Off the main thread: a goodbye is network traffic. */
    private void endShare() {
        new Thread(() -> screen.end(null, true), "goodbye").start();
    }

    // The link, from its threads. A closed one still says goodbye: only the current one is heard.

    @Override
    public void state(Link.State state, String mac) {
        runOnUiThread(() -> {
            if (!isDestroyed()) show(state, mac);
        });
    }

    @Override
    public void paired(String pc) {
        runOnUiThread(() -> {
            showingCode = false;
            show(last, lastMac);
        });
    }

    @Override
    public void picture(int width, int height) {
        runOnUiThread(() -> {
            // The whole picture, never stretched; the rest stays black.
            float scale = Math.min(root.getWidth() / (float) width, root.getHeight() / (float) height);
            surface.setLayoutParams(new FrameLayout.LayoutParams(Math.round(width * scale), Math.round(height * scale), Gravity.CENTER));
            streaming = true;
            showingCode = false;
            panel.setVisibility(View.GONE);
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            getSystemService(AudioManager.class).requestAudioFocus(focus);
            radio.hold();
        });
    }

    @Override
    public void numbers(int fps, int height, double mbps, double decodeMs, double queueMs) {
        runOnUiThread(() -> {
            numbers.setVisibility(fps < 0 ? View.GONE : View.VISIBLE);
            if (fps >= 0) numbers.setText(getString(R.string.numbers, fps, height, mbps, decodeMs, queueMs));
        });
    }

    @Override
    public void streamEnded() {
        runOnUiThread(this::showPanel);
    }

    private void showPanel() {
        streaming = false;
        numbers.setVisibility(View.GONE);
        panel.setVisibility(View.VISIBLE);
        getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        getSystemService(AudioManager.class).abandonAudioFocusRequest(focus);
        radio.release();
    }

    // The panel

    private void show(Link.State state, String mac) {
        last = state;
        lastMac = mac;
        if (choosing || showingCode) return;
        String pc = pcs == null ? null : pcs.known();
        boolean entry = false, failed = false;
        switch (state) {
            case SEARCHING:
                if (pc != null) text(getString(R.string.ready), getString(R.string.ready_pc, pc));
                else text(getString(R.string.searching), getString(R.string.searching_hint));
                break;
            case CONNECTING:
                if (pc != null) text(getString(R.string.ready), getString(R.string.ready_pc, pc));
                else text(getString(R.string.connecting, mac), "");
                break;
            case READY:
                text(getString(R.string.ready), getString(R.string.ready_hint, mac) + (pc == null ? "" : "\n" + getString(R.string.ready_pc, pc)));
                break;
            case PAIRING:
                text(getString(R.string.pairing), "");
                break;
            case OLD_MAC:
                text(getString(R.string.old_mac), "");
                break;
            default:
                entry = true;
                failed = state != Link.State.UNPAIRED;
                text(getString(R.string.pair_title), getString(state == Link.State.PAIR_FAILED ? R.string.pair_failed
                    : state == Link.State.PAIR_INACTIVE ? R.string.pair_inactive
                    : state == Link.State.FORGOTTEN ? R.string.forgotten : R.string.pair_hint));
        }
        hint.setTextColor(failed ? FAILURE : SECONDARY);
        actions.setVisibility(View.VISIBLE);
        otherMac.setVisibility(!entry && mac != null ? View.VISIBLE : View.GONE);
        boolean appears = entry && keys.getVisibility() != View.VISIBLE;
        keys.setVisibility(entry ? View.VISIBLE : View.GONE);
        codeText.setVisibility(entry ? View.VISIBLE : View.GONE);
        if (appears) {
            code.setLength(0);
            showCode();
            ((LinearLayout) keys.getChildAt(0)).getChildAt(0).requestFocus();
        }
    }

    private void text(String big, String small) {
        title.setText(big);
        hint.setText(small);
    }

    private View buildPanel() {
        panel = new LinearLayout(this);
        panel.setOrientation(LinearLayout.VERTICAL);
        panel.setGravity(Gravity.CENTER);
        panel.setBackgroundColor(BACKGROUND);
        ImageView icon = new ImageView(this);
        icon.setImageResource(R.drawable.icon);
        panel.addView(icon, new LinearLayout.LayoutParams(dp(72), dp(72)));
        title = label(30, Color.WHITE, dp(20));
        title.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        hint = label(17, SECONDARY, dp(8));
        codeText = label(30, ACCENT, dp(20));
        codeText.setTypeface(Typeface.MONOSPACE);
        keys = new LinearLayout(this);
        keys.setOrientation(LinearLayout.VERTICAL);
        keys.setGravity(Gravity.CENTER_HORIZONTAL);
        keys.setPadding(0, dp(18), 0, 0);
        keys.setVisibility(View.GONE);
        for (int r = 0; r < 3; r++) {
            LinearLayout row = new LinearLayout(this);
            for (int c = 0; c < 10; c++) {
                char letter = ALPHABET.charAt(r * 10 + c);
                row.addView(key(String.valueOf(letter), dp(48), v -> type(letter)));
            }
            keys.addView(row, new LinearLayout.LayoutParams(-2, -2));
        }
        keys.addView(key(getString(R.string.erase), dp(160), v -> erase()));
        panel.addView(keys);
        actions = new LinearLayout(this);
        actions.setGravity(Gravity.CENTER);
        actions.setPadding(0, dp(24), 0, 0);
        update = key("", -2, v -> updater.install());
        update.setVisibility(View.GONE);
        otherMac = key(getString(R.string.other_mac), -2, v -> chooseMac());
        otherMac.setVisibility(View.GONE);
        addPc = key(getString(R.string.add_pc), -2, v -> showPcCode());
        for (TextView button : new TextView[] {update, otherMac, addPc}) {
            button.setTextSize(16);
            button.setPadding(dp(20), 0, dp(20), 0);
            actions.addView(button);
        }
        panel.addView(actions);
        text(getString(R.string.searching), "");
        return panel;
    }

    private TextView label(int sp, int color, int top) {
        TextView view = new TextView(this);
        view.setTextSize(sp);
        view.setTextColor(color);
        view.setGravity(Gravity.CENTER);
        view.setPadding(dp(48), top, dp(48), 0);
        panel.addView(view);
        return view;
    }

    private TextView key(String text, int width, View.OnClickListener action) {
        TextView view = new TextView(this);
        view.setText(text);
        view.setTextSize(20);
        view.setGravity(Gravity.CENTER);
        view.setFocusable(true);
        view.setClickable(true);
        view.setOnClickListener(action);
        StateListDrawable background = new StateListDrawable();
        background.addState(new int[] {android.R.attr.state_focused}, rounded(ACCENT));
        background.addState(new int[0], rounded(KEY));
        view.setBackground(background);
        view.setTextColor(new android.content.res.ColorStateList(
            new int[][] {{android.R.attr.state_focused}, {}}, new int[] {Color.BLACK, Color.WHITE}));
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(width, dp(48));
        params.setMargins(dp(4), dp(4), dp(4), dp(4));
        view.setLayoutParams(params);
        return view;
    }

    private GradientDrawable rounded(int color) {
        GradientDrawable shape = new GradientDrawable();
        shape.setColor(color);
        shape.setCornerRadius(dp(10));
        return shape;
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }

    // The code

    private void chooseMac() {
        Link.State state = last;
        String mac = lastMac;
        show(Link.State.UNPAIRED, null);
        last = state;
        lastMac = mac;
        choosing = true;
    }

    /** The other way round than with the Mac: the TV shows the code, a keyboard is at the PC. */
    private void showPcCode() {
        choosing = false;
        showingCode = true;
        String pcCode = pcs.newCode();
        text(getString(R.string.pc_title), getString(R.string.pc_hint));
        hint.setTextColor(SECONDARY);
        codeText.setText(pcCode.substring(0, 4) + "-" + pcCode.substring(4, 8) + "-" + pcCode.substring(8));
        codeText.setVisibility(View.VISIBLE);
        keys.setVisibility(View.GONE);
        actions.setVisibility(View.GONE);
    }

    private void type(char letter) {
        if (code.length() >= CODE_LENGTH) return;
        code.append(letter);
        showCode();
        if (code.length() == CODE_LENGTH) {
            choosing = false;
            link.pair(code.toString());
            code.setLength(0);
        }
    }

    private void erase() {
        if (code.length() > 0) code.setLength(code.length() - 1);
        showCode();
    }

    /** {@code K7QM-2X__-____} */
    private void showCode() {
        StringBuilder s = new StringBuilder();
        for (int i = 0; i < CODE_LENGTH; i++) {
            if (i > 0 && i % 4 == 0) s.append('-');
            s.append(i < code.length() ? code.charAt(i) : '_');
        }
        codeText.setText(s);
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        if (event.getAction() == KeyEvent.ACTION_DOWN) {
            if (event.getKeyCode() == KeyEvent.KEYCODE_BACK && streaming) {
                endShare();
                return true;
            }
            if (showingCode && event.getKeyCode() == KeyEvent.KEYCODE_BACK) {
                showingCode = false;
                pcs.dropCode();
                show(last, lastMac);
                return true;
            }
            if (choosing && event.getKeyCode() == KeyEvent.KEYCODE_BACK) {
                choosing = false;
                show(last, lastMac);
                return true;
            }
            // A keyboard types the code too.
            if (keys.getVisibility() == View.VISIBLE && !streaming) {
                char letter = Character.toUpperCase((char) event.getUnicodeChar());
                if (letter != 0 && ALPHABET.indexOf(letter) >= 0) {
                    type(letter);
                    return true;
                }
                if (event.getKeyCode() == KeyEvent.KEYCODE_DEL) {
                    erase();
                    return true;
                }
            }
        }
        return super.dispatchKeyEvent(event);
    }
}
