//! Hardware video pipeline on one dedicated thread:
//! Annex B access unit → Media Foundation decoder MFT (DXVA on the GPU via `IMFDXGIDeviceManager`)
//! → NV12 (8-bit) or P010 (HEVC Main 10) D3D11 texture → `ID3D11VideoProcessor` (BT.709 limited YCbCr →
//! full-range BGRA, high-quality scaling to the true output size, Fit/Fill) → flip-model swap chain back buffer →
//! `Present`. No pixel ever touches the CPU on the hardware path.
//!
//! Every ~150 ms (or 10 decoded frames) the last decoded frame `seq` is acknowledged to the Mac (`frame_ack`,
//! Protocol §5.2), which lets it recover from drops with a Long-Term Reference instead of a full keyframe.
//!
//! Latency / smoothness: a frame-latency waitable swap chain with a maximum latency of 1 (DWM never queues
//! frames behind), tearing-allowed presents where supported, and no per-frame COM allocations: video
//! processor input views are cached per decoder surface, the output view per back buffer.
//!
//! Bursts (frames queued after a Wi-Fi hiccup) are caught up in one go: every frame is decoded in order, so the
//! reference chain stays intact without asking for a keyframe, but only the newest picture is presented: one
//! swap-chain wait instead of one per queued frame, so no lag tail lingers after the stall.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use deskbeam_core::frames::{QueueDelay, HEADER_LEN};
use deskbeam_core::layout;
use deskbeam_core::protocol::{self, Codec};
use tokio::sync::mpsc::UnboundedSender;
use windows::core::{Interface, Result, GUID};
use windows::Win32::Foundation::{CloseHandle, BOOL, E_FAIL, HANDLE, HMODULE, HWND, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::WaitForSingleObjectEx;
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::storage::log;

pub enum DecoderMsg {
    Config { codec: Codec, width: u32, height: u32, fps: f64 },
    /// Whole binary message (13-byte header + Annex B access unit). `arrival_us`: local monotonic receive time.
    Frame { key: bool, ts_us: u64, seq: u32, arrival_us: u64, data: Vec<u8> },
    /// The viewer window was resized.
    Resize,
    SetFill(bool),
    Stop,
}

/// Live numbers for the viewer title bar and HUD, published once per second by the video thread.
#[derive(Default)]
pub struct Stats {
    pub fps: AtomicU32,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub hardware: AtomicBool,
    /// Average decode time per access unit, microseconds.
    pub decode_us: AtomicU32,
    /// Received video bitrate, kbit/s.
    pub kbps: AtomicU32,
    /// Worst one-way network queueing delay in the last second, microseconds: how much later than the fastest
    /// frame of the last 10 s a frame arrived (`(arrival − Mac timestamp) − sliding 10 s minimum`).
    pub queue_us: AtomicU32,
}

/// More queued frames than this means decoding fell behind: if a keyframe is already queued, resume there.
/// Without one every frame is decoded and only the newest shown: no keyframe request for a network burst.
const MAX_BACKLOG: usize = 3;
/// Safety valve for a decoder that can't keep up at all (software / WARP fallback): half a second queued with no
/// keyframe in sight → drop it and ask for a keyframe, instead of falling ever further behind.
const MAX_BACKLOG_NO_KEY: usize = 30;
/// Sliding window of the queueing-delay baseline.
const QUEUE_WINDOW_US: u64 = 10_000_000;
/// Queueing delays at least this large are written to deskbeam.log (at most once per second).
const QUEUE_LOG_US: u32 = 50_000;
/// frame_ack cadence (Protocol §5.2): whichever comes first, and only when the decoded seq moved.
const ACK_INTERVAL: Duration = Duration::from_millis(150);
const ACK_FRAMES: u32 = 10;

/// `mac_tx`: JSON for the Mac on the video WebSocket (keyframe requests, frame acks).
pub fn spawn(hwnd: HWND, fill: bool, mac_tx: UnboundedSender<String>, stats: Arc<Stats>) -> (Sender<DecoderMsg>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let raw = hwnd.0 as isize;
    let handle = std::thread::Builder::new()
        .name("deskbeam-video".into())
        .spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            run(HWND(raw as *mut c_void), fill, rx, mac_tx, stats);
            CoUninitialize();
        })
        .expect("spawn video thread");
    (tx, handle)
}

/// frame_ack bookkeeping: the last successfully decoded seq (not the max: a new stream or socket may restart
/// numbering) and the last one acked.
#[derive(Default)]
struct Acks {
    decoded: Option<u32>,
    acked: Option<u32>,
    since: u32,
    last: Option<Instant>,
}

impl Acks {
    fn decoded(&mut self, seq: u32) {
        self.decoded = Some(seq);
        self.since += 1;
    }

    /// The seq to acknowledge now, if it moved and 150 ms / 10 frames passed since the last ack.
    fn due(&mut self) -> Option<u32> {
        let seq = self.decoded.filter(|s| Some(*s) != self.acked)?;
        if self.since < ACK_FRAMES && self.last.is_some_and(|t| t.elapsed() < ACK_INTERVAL) {
            return None;
        }
        (self.acked, self.since, self.last) = (Some(seq), 0, Some(Instant::now()));
        Some(seq)
    }
}

struct StreamConfig {
    codec: Codec,
    width: u32,
    height: u32,
    fps: f64,
}

unsafe fn run(hwnd: HWND, fill: bool, rx: Receiver<DecoderMsg>, mac_tx: UnboundedSender<String>, stats: Arc<Stats>) {
    let mut renderer = match Renderer::new(hwnd, fill) {
        Ok(r) => Some(r),
        Err(e) => {
            log(&format!("video: Direct3D 11 init failed: {e}"));
            None
        }
    };
    let mut decoder: Option<Decoder> = None;
    let mut config = StreamConfig { codec: Codec::H264, width: 0, height: 0, fps: 60.0 };
    let mut need_key = true;
    let mut last_key_request = Instant::now() - Duration::from_secs(10);
    let mut frames = 0u32;
    let mut second = Instant::now();
    let (mut bytes, mut decoded, mut decode_time) = (0u64, 0u32, Duration::ZERO);
    let mut queue = QueueDelay::new(QUEUE_WINDOW_US);
    let mut queue_max = 0u64;
    let mut acks = Acks::default();

    let mut request_keyframe = |force: bool| {
        if force || last_key_request.elapsed() > Duration::from_millis(500) {
            last_key_request = Instant::now();
            let _ = mac_tx.send(protocol::request_keyframe());
        }
    };

    'outer: loop {
        let first = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(m) => m,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Static screen: the last decoded frame still gets acked.
                if let Some(seq) = (!need_key).then(|| acks.due()).flatten() {
                    let _ = mac_tx.send(protocol::frame_ack(seq));
                }
                stats.fps.store(0, Ordering::Relaxed);
                stats.kbps.store(0, Ordering::Relaxed);
                stats.queue_us.store(0, Ordering::Relaxed);
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let mut batch = vec![first];
        while let Ok(m) = rx.try_recv() {
            batch.push(m);
        }

        // Fell behind (slow GPU, burst after a network stall) with a keyframe already queued: nothing before it
        // can matter, start there. Their arrival times still feed the queueing-delay stats.
        let queued = batch.iter().filter(|m| matches!(m, DecoderMsg::Frame { .. })).count();
        if queued > MAX_BACKLOG {
            if let Some(k) = batch.iter().rposition(|m| matches!(m, DecoderMsg::Frame { key: true, .. })) {
                let mut i = 0;
                batch.retain(|m| {
                    let keep = match m {
                        DecoderMsg::Frame { ts_us, arrival_us, data, .. } if i < k => {
                            queue_max = queue_max.max(queue.push(*arrival_us, *ts_us));
                            bytes += data.len() as u64;
                            false
                        }
                        _ => true,
                    };
                    i += 1;
                    keep
                });
                if let Some(d) = decoder.as_mut() {
                    d.flush();
                }
            } else if queued > MAX_BACKLOG_NO_KEY {
                batch.retain(|m| !matches!(m, DecoderMsg::Frame { .. }));
                if let Some(d) = decoder.as_mut() {
                    d.flush();
                }
                need_key = true;
                request_keyframe(true);
            }
        }

        // Newest decoded picture of this batch, presented once the batch is decoded (or before anything that could
        // invalidate it). Replacing it releases the older sample and its decoder surface right away.
        let mut latest: Option<IMFSample> = None;
        for msg in batch {
            if !matches!(msg, DecoderMsg::Frame { .. } | DecoderMsg::Stop) {
                if let Some(sample) = latest.take() {
                    if !show(sample, hwnd, &mut renderer, &mut decoder, &mut frames) {
                        // Pipeline recreated: still handle this message; later frames wait for a keyframe.
                        need_key = true;
                        request_keyframe(true);
                    }
                }
            }
            match msg {
                DecoderMsg::Stop => break 'outer,
                DecoderMsg::Resize => {
                    if let Some(r) = renderer.as_mut() {
                        r.resize();
                    }
                }
                DecoderMsg::SetFill(f) => {
                    if let Some(r) = renderer.as_mut() {
                        r.fill = f;
                        r.present_last();
                    }
                }
                DecoderMsg::Config { codec, width, height, fps } => {
                    if codec != config.codec {
                        decoder = None;
                    }
                    config = StreamConfig { codec, width, height, fps };
                    queue.reset(); // a new stream may restart the Mac's clock
                    acks = Acks::default();
                    if let Some(r) = renderer.as_mut() {
                        r.content = (width, height);
                        r.reset_inputs();
                    }
                    need_key = true;
                }
                DecoderMsg::Frame { key, ts_us, seq, arrival_us, data } => {
                    bytes += data.len() as u64;
                    queue_max = queue_max.max(queue.push(arrival_us, ts_us));
                    if need_key && !key {
                        request_keyframe(false);
                        continue;
                    }
                    let Some(r) = renderer.as_mut() else { continue };
                    if decoder.is_none() {
                        match Decoder::new(config.codec, Some(&r.manager), config.width, config.height, config.fps) {
                            Ok(d) => {
                                log(&format!("video: {} decoder ready (GPU: {})", config.codec.as_str(), d.hardware));
                                stats.hardware.store(d.hardware, Ordering::Relaxed);
                                r.reset_inputs();
                                decoder = Some(d);
                            }
                            Err(e) => {
                                log(&format!("video: no {} decoder: {e}", config.codec.as_str()));
                                continue;
                            }
                        }
                    }
                    need_key = false;
                    let d = decoder.as_mut().unwrap();
                    let started = Instant::now();
                    let result = d.decode(&data[HEADER_LEN..], ts_us, key);
                    decode_time += started.elapsed();
                    decoded += 1;
                    match result {
                        Ok(outputs) => {
                            acks.decoded(seq);
                            if let Some(sample) = outputs.into_iter().last() {
                                latest = Some(sample);
                            }
                        }
                        Err(e) => {
                            log(&format!("video: decode failed: {e}"));
                            latest = None; // belongs to the decoder being dropped
                            decoder = None;
                            need_key = true;
                            request_keyframe(true);
                        }
                    }
                }
            }
        }
        // Never while waiting for a keyframe: the decoder state behind that seq is gone (error, flush, device lost).
        if !need_key {
            if let Some(seq) = acks.due() {
                let _ = mac_tx.send(protocol::frame_ack(seq));
            }
        }
        if let Some(sample) = latest.take() {
            if !show(sample, hwnd, &mut renderer, &mut decoder, &mut frames) {
                need_key = true;
                request_keyframe(true);
                continue;
            }
        }

        if second.elapsed() >= Duration::from_secs(1) {
            let secs = second.elapsed().as_secs_f64();
            stats.fps.store((frames as f64 / secs).round() as u32, Ordering::Relaxed);
            stats.kbps.store((bytes as f64 * 8.0 / 1000.0 / secs).round() as u32, Ordering::Relaxed);
            let avg_us = if decoded > 0 { decode_time.as_micros() as u32 / decoded } else { 0 };
            stats.decode_us.store(avg_us, Ordering::Relaxed);
            let queue_us = queue_max.min(u32::MAX as u64) as u32;
            stats.queue_us.store(queue_us, Ordering::Relaxed);
            if queue_us >= QUEUE_LOG_US {
                log(&format!("video: network queueing spike +{} ms ({decoded} decoded, {frames} shown)", queue_us / 1000));
            }
            queue_max = 0;
            if let Some(r) = renderer.as_ref() {
                stats.width.store(r.video_size.0, Ordering::Relaxed);
                stats.height.store(r.video_size.1, Ordering::Relaxed);
            }
            frames = 0;
            (bytes, decoded, decode_time) = (0, 0, Duration::ZERO);
            second = Instant::now();
        }
    }
}

/// Presents one decoded picture. False when the GPU device was lost: the pipeline was recreated and the caller
/// must wait for a keyframe.
unsafe fn show(sample: IMFSample, hwnd: HWND, renderer: &mut Option<Renderer>, decoder: &mut Option<Decoder>, frames: &mut u32) -> bool {
    let (Some(r), Some(d)) = (renderer.as_mut(), decoder.as_ref()) else { return true };
    match r.render_sample(&sample, d) {
        Ok(()) => *frames += 1,
        Err(e) if is_device_lost(&e) => {
            log(&format!("video: device lost ({e}), recreating"));
            let (fill, content) = (r.fill, r.content);
            drop(sample);
            *decoder = None;
            *renderer = Renderer::new(hwnd, fill).ok().map(|mut n| {
                n.content = content;
                n
            });
            return false;
        }
        Err(e) => log(&format!("video: render failed: {e}")),
    }
    true
}

fn is_device_lost(e: &windows::core::Error) -> bool {
    e.code() == DXGI_ERROR_DEVICE_REMOVED || e.code() == DXGI_ERROR_DEVICE_RESET
}

// ------------------------------------------------------------------ Direct3D 11 device

pub struct Device {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
}

unsafe fn create_device_of(driver: D3D_DRIVER_TYPE) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];
    let mut device = None;
    let mut context = None;
    D3D11CreateDevice(
        None,
        driver,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        Some(&levels),
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut context),
    )?;
    Ok((device.ok_or_else(|| windows::core::Error::from(E_FAIL))?, context.ok_or_else(|| windows::core::Error::from(E_FAIL))?))
}

/// GPU device (WARP software rasterizer as a last resort, e.g. VMs without a GPU) shared with Media Foundation.
pub unsafe fn create_device() -> Result<Device> {
    let (device, context) = create_device_of(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| create_device_of(D3D_DRIVER_TYPE_WARP))?;
    // The decoder MFT uses the immediate context from its own threads.
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    let mut token = 0u32;
    let mut manager = None;
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager: IMFDXGIDeviceManager = manager.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    manager.ResetDevice(&device, token)?;
    Ok(Device { device, context, manager })
}

// ------------------------------------------------------------------ renderer

struct Processor {
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    in_w: u32,
    in_h: u32,
    /// Output (swap chain) size the processor was created for: the driver picks its scaler for this target.
    out_w: u32,
    out_h: u32,
}

/// CPU → GPU upload textures for decoders that output system-memory NV12 / P010.
struct Upload {
    staging: ID3D11Texture2D,
    gpu: ID3D11Texture2D,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
}

/// Input views kept per (decoder texture, array slice); decoders cycle through a small surface pool.
const MAX_INPUT_VIEWS: usize = 64;

struct Renderer {
    hwnd: HWND,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vdevice: ID3D11VideoDevice,
    vcontext: ID3D11VideoContext,
    manager: IMFDXGIDeviceManager,
    swapchain: IDXGISwapChain1,
    /// Creation flags; ResizeBuffers must pass the same ones.
    swap_flags: u32,
    /// Frame-latency waitable object (signalled when the swap chain can accept the next frame).
    waitable: Option<HANDLE>,
    /// Timed-out waits whose signal is still owed: absorbed later so the present queue returns to one frame.
    wait_debt: u32,
    tearing: bool,
    out_w: u32,
    out_h: u32,
    vp: Option<Processor>,
    /// Output view on the back buffer, keyed by its interface pointer (recreated on resize / processor change).
    output_view: Option<(usize, ID3D11VideoProcessorOutputView)>,
    /// Input views keyed by (texture pointer, array slice); each view holds a texture reference, so a key can't be reused.
    input_views: HashMap<(usize, u32), ID3D11VideoProcessorInputView>,
    /// Decoder surface generation the input views belong to (bumps on MF_E_TRANSFORM_STREAM_CHANGE).
    surface_gen: u32,
    upload: Option<Upload>,
    /// Last rendered frame (texture, array slice) and the sample owning it, for re-presenting on resize / Fit-Fill toggle.
    last: Option<(ID3D11Texture2D, u32, IMFSample)>,
    /// Visible picture size from video_config (decoder surfaces may be padded, e.g. 1088 rows).
    content: (u32, u32),
    video_size: (u32, u32),
    fill: bool,
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    (((rc.right - rc.left).max(1)) as u32, ((rc.bottom - rc.top).max(1)) as u32)
}

impl Renderer {
    unsafe fn new(hwnd: HWND, fill: bool) -> Result<Renderer> {
        let Device { device, context, manager } = create_device()?;
        let vdevice: ID3D11VideoDevice = device.cast()?;
        let vcontext: ID3D11VideoContext = context.cast()?;

        let dxgi_device: IDXGIDevice = device.cast()?;
        if let Ok(d1) = dxgi_device.cast::<IDXGIDevice1>() {
            let _ = d1.SetMaximumFrameLatency(1);
        }
        let factory: IDXGIFactory2 = dxgi_device.GetAdapter()?.GetParent()?;
        let mut tearing = BOOL(0);
        if let Ok(f5) = factory.cast::<IDXGIFactory5>() {
            if f5
                .CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, &mut tearing as *mut BOOL as *mut c_void, std::mem::size_of::<BOOL>() as u32)
                .is_err()
            {
                tearing = BOOL(0);
            }
        }
        let tearing = tearing.as_bool();

        let (out_w, out_h) = client_size(hwnd);
        let mut desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: out_w,
            Height: out_h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32 | if tearing { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32 } else { 0 },
        };
        let swapchain = match factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None::<&IDXGIOutput>) {
            Ok(sc) => sc,
            Err(e) => {
                log(&format!("video: waitable swap chain unavailable ({e}), using a plain one"));
                desc.Flags &= !(DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32);
                factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None::<&IDXGIOutput>)?
            }
        };
        let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
        let mut waitable = None;
        if desc.Flags & DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32 != 0 {
            if let Ok(sc2) = swapchain.cast::<IDXGISwapChain2>() {
                // One frame in flight: Present never queues behind DWM (the device-level latency is ignored here).
                let _ = sc2.SetMaximumFrameLatency(1);
                let h = sc2.GetFrameLatencyWaitableObject();
                if !h.is_invalid() {
                    waitable = Some(h);
                }
            }
        }

        let mut r = Renderer {
            hwnd,
            device,
            context,
            vdevice,
            vcontext,
            manager,
            swapchain,
            swap_flags: desc.Flags,
            waitable,
            wait_debt: 0,
            tearing,
            out_w,
            out_h,
            vp: None,
            output_view: None,
            input_views: HashMap::new(),
            surface_gen: 0,
            upload: None,
            last: None,
            content: (0, 0),
            video_size: (0, 0),
            fill,
        };
        r.clear();
        Ok(r)
    }

    /// Blocks until the swap chain can take another frame (at most ~one refresh), so the frame rendered next is
    /// shown at the next vblank instead of waiting behind queued ones. A timed-out wait (slow refresh, < 60 Hz)
    /// leaves one signal unconsumed; it is absorbed on later calls, otherwise the queue would settle two deep.
    unsafe fn wait_for_slot(&mut self) {
        let Some(h) = self.waitable else { return };
        while self.wait_debt > 0 && WaitForSingleObjectEx(h, 0, true) == WAIT_OBJECT_0 {
            self.wait_debt -= 1;
        }
        if WaitForSingleObjectEx(h, 16, true) == WAIT_TIMEOUT {
            self.wait_debt = (self.wait_debt + 1).min(4);
        }
    }

    /// Forget cached input views (new decoder, new surfaces, new processor).
    fn reset_inputs(&mut self) {
        self.input_views.clear();
    }

    unsafe fn present(&self) -> Result<()> {
        let (interval, flags) = if self.tearing { (0, DXGI_PRESENT_ALLOW_TEARING) } else { (0, DXGI_PRESENT(0)) };
        self.swapchain.Present(interval, flags).ok()
    }

    /// Black frame (before the first picture arrives).
    unsafe fn clear(&mut self) {
        let Ok(back) = self.swapchain.GetBuffer::<ID3D11Texture2D>(0) else { return };
        self.wait_for_slot();
        let mut rtv = None;
        if self.device.CreateRenderTargetView(&back, None, Some(&mut rtv)).is_ok() {
            if let Some(rtv) = rtv {
                self.context.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]);
            }
        }
        let _ = self.present();
    }

    unsafe fn resize(&mut self) {
        let (w, h) = client_size(self.hwnd);
        if (w, h) == (self.out_w, self.out_h) {
            return;
        }
        self.output_view = None; // every back-buffer reference must go before ResizeBuffers
        self.context.ClearState();
        self.context.Flush();
        if let Err(e) = self.swapchain.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(self.swap_flags as i32)) {
            log(&format!("video: ResizeBuffers failed: {e}"));
            return;
        }
        self.out_w = w;
        self.out_h = h;
        self.present_last();
    }

    unsafe fn present_last(&mut self) {
        match self.last.clone() {
            Some((tex, index, _)) => {
                let _ = self.blit(&tex, index);
            }
            None => self.clear(),
        }
    }

    unsafe fn ensure_processor(&mut self, w: u32, h: u32) -> Result<()> {
        let (out_w, out_h) = (self.out_w.max(1), self.out_h.max(1));
        if self.vp.as_ref().is_some_and(|p| (p.in_w, p.in_h, p.out_w, p.out_h) == (w, h, out_w, out_h)) {
            return Ok(());
        }
        self.vp = None;
        self.output_view = None;
        self.input_views.clear(); // views belong to the enumerator
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: w,
            InputHeight: h,
            OutputFrameRate: rate,
            OutputWidth: out_w,
            OutputHeight: out_h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
        };
        let enumerator = self.vdevice.CreateVideoProcessorEnumerator(&desc)?;
        let processor = self.vdevice.CreateVideoProcessor(&enumerator, 0)?;

        // Mac encoders produce BT.709 limited-range YCbCr (yCbCrMatrix_ITU_R_709_2); the swap chain is full-range
        // BT.709/sRGB BGRA: exact studio → full expansion, deep blacks, no washed-out greys.
        if let Ok(vc1) = self.vcontext.cast::<ID3D11VideoContext1>() {
            vc1.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            vc1.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
        } else {
            // Usage=0, RGB_Range=0 (full), YCbCr_Matrix=1 (BT.709), xvYCC=0, Nominal_Range=1 (16-235)
            let stream = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            let output = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            self.vcontext.VideoProcessorSetStreamColorSpace(&processor, 0, &stream);
            self.vcontext.VideoProcessorSetOutputColorSpace(&processor, &output);
        }
        self.vcontext.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        self.vcontext.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
        let black = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
        self.vcontext.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);

        self.vp = Some(Processor { enumerator, processor, in_w: w, in_h: h, out_w, out_h });
        Ok(())
    }

    /// NV12 / P010 texture slice → back buffer with Fit/Fill placement → Present.
    unsafe fn blit(&mut self, tex: &ID3D11Texture2D, index: u32) -> Result<()> {
        let mut td = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut td);
        self.ensure_processor(td.Width, td.Height)?;
        let enumerator = self.vp.as_ref().unwrap().enumerator.clone();

        // Buffer 0 is always the current back buffer of a D3D11 flip-model swap chain; the view is rebuilt only
        // if the runtime hands out a different interface (or after ResizeBuffers / a new processor).
        let back: ID3D11Texture2D = self.swapchain.GetBuffer(0)?;
        let back_key = back.as_raw() as usize;
        if !self.output_view.as_ref().is_some_and(|(k, _)| *k == back_key) {
            self.output_view = None;
            let od = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut ov = None;
            self.vdevice.CreateVideoProcessorOutputView(&back, &enumerator, &od, Some(&mut ov))?;
            self.output_view = ov.map(|v| (back_key, v));
        }
        drop(back);
        let output_view = self.output_view.as_ref().map(|(_, v)| v.clone()).ok_or_else(|| windows::core::Error::from(E_FAIL))?;

        let key = (tex.as_raw() as usize, index);
        let input_view = match self.input_views.get(&key) {
            Some(v) => v.clone(),
            None => {
                if self.input_views.len() >= MAX_INPUT_VIEWS {
                    self.input_views.clear();
                }
                let iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: index } },
                };
                let mut iv = None;
                self.vdevice.CreateVideoProcessorInputView(tex, &enumerator, &iv_desc, Some(&mut iv))?;
                let iv = iv.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
                self.input_views.insert(key, iv.clone());
                iv
            }
        };
        let (cw, ch) = self.content;
        let vw = if cw > 0 && cw <= td.Width { cw } else { td.Width };
        let vh = if ch > 0 && ch <= td.Height { ch } else { td.Height };
        self.video_size = (vw, vh);
        let Some(l) = layout::compute(vw, vh, self.out_w, self.out_h, self.fill) else { return Ok(()) };
        self.wait_for_slot();
        let vp = self.vp.as_ref().unwrap();
        let src = RECT { left: l.src.left, top: l.src.top, right: l.src.right, bottom: l.src.bottom };
        let dst = RECT { left: l.dst.left, top: l.dst.top, right: l.dst.right, bottom: l.dst.bottom };
        let target = RECT { left: 0, top: 0, right: self.out_w as i32, bottom: self.out_h as i32 };
        self.vcontext.VideoProcessorSetStreamSourceRect(&vp.processor, 0, true, Some(&src));
        self.vcontext.VideoProcessorSetStreamDestRect(&vp.processor, 0, true, Some(&dst));
        self.vcontext.VideoProcessorSetOutputTargetRect(&vp.processor, true, Some(&target));

        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: BOOL(1),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(Some(input_view)),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };
        let mut streams = [stream];
        let blt = self.vcontext.VideoProcessorBlt(&vp.processor, &output_view, 0, &streams);
        ManuallyDrop::drop(&mut streams[0].pInputSurface);
        blt?;
        self.present()
    }

    unsafe fn render_sample(&mut self, sample: &IMFSample, dec: &Decoder) -> Result<()> {
        if dec.generation != self.surface_gen {
            self.surface_gen = dec.generation;
            self.input_views.clear(); // the decoder reallocated its surfaces
        }
        let buffer = sample.GetBufferByIndex(0)?;
        let (tex, index) = match buffer.cast::<IMFDXGIBuffer>() {
            Ok(dxgi) => {
                let mut raw: *mut c_void = std::ptr::null_mut();
                dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
                (ID3D11Texture2D::from_raw(raw), dxgi.GetSubresourceIndex()?)
            }
            Err(_) => (self.upload_cpu(&buffer, dec)?, 0),
        };
        let r = self.blit(&tex, index);
        self.last = Some((tex, index, sample.clone()));
        r
    }

    /// System-memory NV12 / P010 (software decoder without D3D11 support) → staging → GPU texture.
    unsafe fn upload_cpu(&mut self, buffer: &IMFMediaBuffer, dec: &Decoder) -> Result<ID3D11Texture2D> {
        let (w, h) = (dec.frame_w & !1, dec.frame_h & !1);
        if w == 0 || h == 0 {
            return Err(E_FAIL.into());
        }
        let format = if dec.p010 { DXGI_FORMAT_P010 } else { DXGI_FORMAT_NV12 };
        if !self.upload.as_ref().is_some_and(|u| u.w == w && u.h == h && u.format == format) {
            let mut desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut staging))?;
            desc.Usage = D3D11_USAGE_DEFAULT;
            desc.CPUAccessFlags = 0;
            desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
            let mut gpu = None;
            if self.device.CreateTexture2D(&desc, None, Some(&mut gpu)).is_err() {
                desc.BindFlags = 0;
                self.device.CreateTexture2D(&desc, None, Some(&mut gpu))?;
            }
            self.input_views.clear();
            match (staging, gpu) {
                (Some(staging), Some(gpu)) => self.upload = Some(Upload { staging, gpu, w, h, format }),
                _ => return Err(E_FAIL.into()),
            }
        }
        let up = self.upload.as_ref().unwrap();

        // Source planes: Y rows then interleaved UV rows, `pitch` bytes apart; UV starts at pitch * frame height.
        let (src, pitch, locked2d) = match buffer.cast::<IMF2DBuffer>() {
            Ok(b2) => {
                let mut p: *mut u8 = std::ptr::null_mut();
                let mut pitch = 0i32;
                b2.Lock2D(&mut p, &mut pitch)?;
                (p, pitch as isize, Some(b2))
            }
            Err(_) => {
                let mut p: *mut u8 = std::ptr::null_mut();
                buffer.Lock(&mut p, None, None)?;
                (p, dec.stride as isize, None)
            }
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let map = self.context.Map(&up.staging, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped));
        if map.is_ok() {
            let dst = mapped.pData as *mut u8;
            let dpitch = mapped.RowPitch as isize;
            let row = w as usize * dec.bytes_per_sample(); // P010: 16-bit samples in both planes
            let uv_src = src.offset(pitch.abs() * dec.frame_h as isize);
            let uv_dst = dst.offset(dpitch * h as isize);
            for y in 0..h as isize {
                std::ptr::copy_nonoverlapping(src.offset(y * pitch), dst.offset(y * dpitch), row);
            }
            for y in 0..(h / 2) as isize {
                std::ptr::copy_nonoverlapping(uv_src.offset(y * pitch), uv_dst.offset(y * dpitch), row);
            }
            self.context.Unmap(&up.staging, 0);
        }
        match locked2d {
            Some(b2) => {
                let _ = b2.Unlock2D();
            }
            None => {
                let _ = buffer.Unlock();
            }
        }
        map?;
        self.context.CopyResource(&up.gpu, &up.staging);
        Ok(up.gpu.clone())
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if let Some(h) = self.waitable.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
}

// ------------------------------------------------------------------ Media Foundation decoder

fn subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc | Codec::Hevc10 => MFVideoFormat_HEVC,
    }
}

/// Synchronous decoder MFTs only. Microsoft's H.264 and HEVC decoders are synchronous and decode on the
/// GPU through DXVA once they get the D3D11 device manager; asynchronous vendor MFTs need an
/// event-driven loop and are deliberately not used (they also wouldn't be advertised by the probe).
/// `output`: only MFTs registered for that output subtype.
unsafe fn create_mfts(codec: Codec, output: Option<GUID>) -> Vec<IMFTransform> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
    let output = output.map(|o| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: o });
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER;
    if MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, Some(&input), output.as_ref().map(|o| o as *const _), &mut list, &mut count).is_err()
        || list.is_null()
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    for slot in std::slice::from_raw_parts_mut(list, count as usize) {
        if let Some(activate) = slot.take() {
            if let Ok(t) = activate.ActivateObject::<IMFTransform>() {
                out.push(t);
            }
        }
    }
    CoTaskMemFree(Some(list as *const c_void));
    out
}

pub struct Decoder {
    mft: IMFTransform,
    codec: Codec,
    /// Output is P010 (10-bit) rather than NV12.
    p010: bool,
    /// Bumped whenever the output type is (re)negotiated: the decoder's surfaces may have been reallocated.
    generation: u32,
    provides_samples: bool,
    out_size: u32,
    frame_w: u32,
    frame_h: u32,
    stride: u32,
    pub hardware: bool,
}

impl Decoder {
    /// First decoder MFT that accepts the stream, on the GPU when possible, else in software.
    pub unsafe fn new(codec: Codec, manager: Option<&IMFDXGIDeviceManager>, width: u32, height: u32, fps: f64) -> Result<Decoder> {
        let mut last_err: windows::core::Error = E_FAIL.into();
        for gpu in [true, false] {
            if gpu && manager.is_none() {
                continue;
            }
            for mft in create_mfts(codec, None) {
                match Decoder::setup(mft, codec, if gpu { manager } else { None }, width, height, fps) {
                    Ok(d) => return Ok(d),
                    Err(e) => last_err = e,
                }
            }
        }
        Err(last_err)
    }

    unsafe fn setup(mft: IMFTransform, codec: Codec, manager: Option<&IMFDXGIDeviceManager>, width: u32, height: u32, fps: f64) -> Result<Decoder> {
        let mut hardware = false;
        if let Ok(attrs) = mft.GetAttributes() {
            // No frame reordering delay: output each frame as soon as it is decoded.
            let _ = attrs.SetUINT32(&CODECAPI_AVLowLatencyMode, 1);
            if let Some(m) = manager {
                if attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                    return Err(E_FAIL.into());
                }
                mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, m.as_raw() as usize)?;
                hardware = true;
            }
        }
        if manager.is_some() && !hardware {
            return Err(E_FAIL.into());
        }

        let (w, h) = if width > 0 && height > 0 { (width, height) } else { (1920, 1080) };
        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, &subtype(codec))?;
        input.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
        let fps_num = if fps.is_finite() && fps >= 1.0 { fps.round() as u64 } else { 60 };
        input.SetUINT64(&MF_MT_FRAME_RATE, (fps_num << 32) | 1)?;
        input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        if codec == Codec::Hevc10 {
            // Main 10 hint: lets the decoder offer P010 before the first SPS arrives.
            let _ = input.SetUINT32(&MF_MT_VIDEO_PROFILE, eAVEncH265VProfile_Main_420_10.0 as u32);
        }
        mft.SetInputType(0, &input, 0)?;

        let mut d = Decoder { mft, codec, p010: false, generation: 0, provides_samples: false, out_size: 0, frame_w: w, frame_h: h, stride: w, hardware };
        d.select_output()?;
        d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(d)
    }

    fn bytes_per_sample(&self) -> usize {
        if self.p010 {
            2
        } else {
            1
        }
    }

    /// NV12 or P010 output, P010 first for HEVC Main 10 (NV12 first otherwise). Also called on
    /// MF_E_TRANSFORM_STREAM_CHANGE (new resolution / surface layout, or P010 once a Main 10 SPS arrives).
    unsafe fn select_output(&mut self) -> Result<()> {
        let prefer = if self.codec == Codec::Hevc10 { [MFVideoFormat_P010, MFVideoFormat_NV12] } else { [MFVideoFormat_NV12, MFVideoFormat_P010] };
        let mut offered = Vec::new();
        for i in 0u32.. {
            match self.mft.GetOutputAvailableType(0, i) {
                Ok(t) => offered.push(t),
                Err(e) if e.code() == MF_E_NO_MORE_TYPES => break,
                Err(e) => return Err(e),
            }
        }
        let pick = prefer.iter().find_map(|f| offered.iter().find(|t| t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(*f)).map(|t| (t, *f)));
        let Some((t, format)) = pick else { return Err(MF_E_NO_MORE_TYPES.into()) };
        self.mft.SetOutputType(0, t, 0)?;
        self.p010 = format == MFVideoFormat_P010;
        self.generation = self.generation.wrapping_add(1);
        if let Ok(size) = t.GetUINT64(&MF_MT_FRAME_SIZE) {
            self.frame_w = (size >> 32) as u32;
            self.frame_h = size as u32;
        }
        let row_bytes = self.frame_w * self.bytes_per_sample() as u32;
        self.stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| (s as i32).unsigned_abs()).unwrap_or(row_bytes);
        let info = self.mft.GetOutputStreamInfo(0)?;
        let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        self.provides_samples = info.dwFlags & provides != 0;
        self.out_size = info.cbSize;
        Ok(())
    }

    unsafe fn input_sample(au: &[u8], ts_us: u64, key: bool) -> Result<IMFSample> {
        let buffer = MFCreateMemoryBuffer(au.len() as u32)?;
        let mut p: *mut u8 = std::ptr::null_mut();
        buffer.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(au.as_ptr(), p, au.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(au.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime((ts_us as i64).saturating_mul(10))?;
        sample.SetSampleDuration(166_667)?;
        if key {
            sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        }
        Ok(sample)
    }

    /// Feeds one access unit and returns every frame the decoder produced.
    pub unsafe fn decode(&mut self, au: &[u8], ts_us: u64, key: bool) -> Result<Vec<IMFSample>> {
        let mut out = Vec::new();
        if au.is_empty() {
            return Ok(out);
        }
        let sample = Decoder::input_sample(au, ts_us, key)?;
        let mut tries = 0;
        loop {
            match self.mft.ProcessInput(0, &sample, 0) {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING && tries < 3 => {
                    tries += 1;
                    self.drain(&mut out)?;
                }
                Err(e) => return Err(e),
            }
        }
        self.drain(&mut out)?;
        Ok(out)
    }

    unsafe fn drain(&mut self, out: &mut Vec<IMFSample>) -> Result<()> {
        loop {
            let provided = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size.max(self.stride * self.frame_h * 3 / 2))?)?;
                Some(s)
            };
            let mut buf = MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(provided), dwStatus: 0, pEvents: ManuallyDrop::new(None) };
            let mut status = 0u32;
            let hr = self.mft.ProcessOutput(0, std::slice::from_mut(&mut buf), &mut status);
            let sample = ManuallyDrop::take(&mut buf.pSample);
            ManuallyDrop::drop(&mut buf.pEvents);
            match hr {
                Ok(()) => {
                    if let Some(s) = sample {
                        out.push(s);
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.select_output()?,
                Err(e) => return Err(e),
            }
        }
    }

    /// Drop queued input (skipping to a newer keyframe).
    pub fn flush(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

/// The GPU decodes HEVC Main 10 into P010 surfaces and its video processor takes P010 input.
unsafe fn gpu_supports_p010(device: &ID3D11Device) -> bool {
    let Ok(vdevice) = device.cast::<ID3D11VideoDevice>() else { return false };
    let decode = vdevice.CheckVideoDecoderFormat(&D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10, DXGI_FORMAT_P010).is_ok_and(|b| b.as_bool());
    let need = (D3D11_FORMAT_SUPPORT_TEXTURE2D.0 | D3D11_FORMAT_SUPPORT_DECODER_OUTPUT.0) as u32;
    let texture = device.CheckFormatSupport(DXGI_FORMAT_P010).is_ok_and(|f| f & need == need);
    let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
    let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputFrameRate: rate,
        InputWidth: 1920,
        InputHeight: 1080,
        OutputFrameRate: rate,
        OutputWidth: 1920,
        OutputHeight: 1080,
        Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
    };
    let input = D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32;
    let process = vdevice.CreateVideoProcessorEnumerator(&desc).and_then(|e| e.CheckVideoProcessorFormat(DXGI_FORMAT_P010)).is_ok_and(|f| f & input != 0);
    decode && texture && process
}

/// Codecs this PC can decode, in preference order. HEVC only when a decoder MFT for it is installed
/// (e.g. the "HEVC Video Extensions") and accepts a stream; HEVC Main 10 only when, in addition, that decoder
/// runs on the GPU, outputs P010 and the GPU decodes / processes P010: never advertise what would fail.
pub fn probe_codecs() -> Vec<Codec> {
    let mut codecs = Vec::new();
    unsafe {
        let device = create_device().ok();
        let manager = device.as_ref().map(|d| &d.manager);
        if let Some(dev) = &device {
            let gpu = gpu_supports_p010(&dev.device);
            let mft = gpu.then(|| Decoder::new(Codec::Hevc10, manager, 1920, 1080, 60.0).ok()).flatten();
            // P010 offered up front (Main 10 profile hint), or at least registered as an output of an HEVC decoder.
            let p010 = mft.as_ref().is_some_and(|d| d.hardware && (d.p010 || !create_mfts(Codec::Hevc10, Some(MFVideoFormat_P010)).is_empty()));
            log(&format!("video: HEVC Main 10 probe: GPU P010 {gpu}, hardware P010 decoder {p010}"));
            if p010 {
                codecs.push(Codec::Hevc10);
            }
        }
        if Decoder::new(Codec::Hevc, manager, 1920, 1080, 60.0).is_ok() {
            codecs.push(Codec::Hevc);
        }
    }
    codecs.push(Codec::H264);
    log(&format!("video: advertising codecs {:?}", codecs.iter().map(|c| c.as_str()).collect::<Vec<_>>()));
    codecs
}
