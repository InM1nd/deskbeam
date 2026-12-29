//! `DeskBeam.exe --selftest-host`: a headless check of everything Open PC needs on this PC. It prints the
//! adapters and monitors, captures the primary monitor (GPU memory only), encodes 120 frames with each codec's
//! chosen encoder, and opens the loopback device — then exits. No sockets, no input, nothing written to disk
//! (log lines go to stderr instead of deskbeam.log), and no picture leaves the process: only encoded sizes and a
//! not-black yes / no per monitor are printed.

use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use deskbeam_core::pc;
use deskbeam_core::protocol::Codec;

use windows::core::Result;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::capture::{self, Converter, Device, Duplication, Next};
use super::encode::{Encoded, Encoder};
use super::loopback;

const FRAMES: usize = 120;

/// Whether the duplication's current picture is not entirely black: a CPU readback sampled on a 16 px grid, of
/// which only this yes / no is kept.
fn lit(dev: &Device, dupl: &Duplication) -> Result<bool> {
    unsafe {
        let td = D3D11_TEXTURE2D_DESC {
            Width: dupl.width,
            Height: dupl.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut t = None;
        dev.device.CreateTexture2D(&td, None, Some(&mut t))?;
        let staging = t.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        dev.context.CopyResource(&staging, &dupl.texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        dev.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let src = mapped.pData as *const u8;
        let mut any = false;
        'scan: for y in (0..dupl.height as usize).step_by(16) {
            for x in (0..dupl.width as usize).step_by(16) {
                let px = src.add(y * mapped.RowPitch as usize + x * 4);
                if *px > 16 || *px.add(1) > 16 || *px.add(2) > 16 {
                    any = true;
                    break 'scan;
                }
            }
        }
        dev.context.Unmap(&staging, 0);
        Ok(any)
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

/// Returns the process exit code.
pub fn run() -> i32 {
    crate::storage::log_to_stderr();
    println!("DeskBeam {} host self-test", crate::VERSION);
    let list = match capture::outputs() {
        Ok(l) => l,
        Err(e) => {
            println!("FAIL listing displays: {e}");
            return 1;
        }
    };
    let mut seen = Vec::new();
    for o in &list {
        if !seen.contains(&o.luid) {
            seen.push(o.luid);
            println!("adapter  {} (LUID {:08x}:{:08x})", o.adapter_name, o.luid.HighPart, o.luid.LowPart);
        }
    }
    for m in capture::monitors(&list).iter().zip(&list) {
        let (pm, o) = m;
        println!(
            "monitor  {} \"{}\" {}x{} at ({}, {}) rotation {} {} Hz{} on {}",
            pm.id,
            pm.name,
            pm.width,
            pm.height,
            o.rect.left,
            o.rect.top,
            o.rotation.0,
            capture::refresh_hz(&o.id),
            if pm.primary { " primary" } else { "" },
            o.adapter_name
        );
    }
    // Every monitor once: its own adapter's device, duplication and rotated / scaled NV12 conversion.
    for o in &list {
        let check = capture::device_on(&o.adapter).and_then(|dev| {
            let mut dupl = Duplication::new(&dev, o)?;
            let mut pointer = Vec::new();
            // Like a session: up to 250 ms for the first picture (a new duplication's first acquire is pointer-only).
            let t = Instant::now();
            let mut first = None;
            while first.is_none() && t.elapsed() < Duration::from_millis(250) {
                if let Next::Frame = dupl.next(50, &mut pointer)? {
                    first = Some(t.elapsed());
                }
            }
            let lit = if lit(&dev, &dupl)? { "yes" } else { "no" };
            let (w, h) = pc::encode_size(o.rect.width() as u32, o.rect.height() as u32, None);
            Converter::new(&dev, &dupl, None, w, h, 60)?.convert()?;
            Ok(format!(
                "panel {}x{} rotation {}, frame texture {:?} -> NV12 {w}x{h}, first picture {}, not black: {lit}",
                dupl.width,
                dupl.height,
                dupl.rotation.0,
                dupl.source,
                first.map(|d| format!("after {} ms", d.as_millis())).unwrap_or_else(|| "not within 250 ms".into())
            ))
        });
        match check {
            Ok(s) => println!("capture  {}: ok, {s}", o.id),
            Err(e) => println!("capture  {}: FAIL {e}", o.id),
        }
    }
    let Some(output) = capture::pick(&list, None).cloned() else {
        println!("FAIL no display attached");
        return 1;
    };
    let dev = match capture::device_on(&output.adapter) {
        Ok(d) => d,
        Err(e) => {
            println!("FAIL Direct3D 11 device: {e}");
            return 1;
        }
    };
    let mut dupl = match Duplication::new(&dev, &output) {
        Ok(d) => d,
        Err(e) => {
            println!("FAIL Desktop Duplication of {}: {e}", output.id);
            return 1;
        }
    };
    let t0 = Instant::now();
    let mut pointer = Vec::new();
    let mut first = None;
    while t0.elapsed() < Duration::from_secs(2) {
        match dupl.next(100, &mut pointer) {
            Ok(Next::Frame) => {
                first = Some(t0.elapsed());
                break;
            }
            Ok(_) => {}
            Err(e) => {
                println!("FAIL capture: {e}");
                return 1;
            }
        }
    }
    println!(
        "capture  ok: {} panel {}x{} rotation {}, first picture {}, {} pointer update(s)",
        output.id,
        dupl.width,
        dupl.height,
        dupl.rotation.0,
        first.map(|d| format!("after {} ms", d.as_millis())).unwrap_or_else(|| "not within 2 s (static desktop)".into()),
        pointer.len()
    );

    let (w, h) = pc::encode_size(output.rect.width() as u32, output.rect.height() as u32, None);
    let fps = 60.min(capture::refresh_hz(&output.id));
    let mut failed = false;
    for (label, codec, software, fast) in [
        ("hevc", Codec::Hevc, false, false),
        ("hevc for a TV", Codec::Hevc, false, true),
        ("h264", Codec::H264, false, false),
        ("h264 software", Codec::H264, true, false),
    ] {
        let mut conv = match Converter::new(&dev, &dupl, None, w, h, fps) {
            Ok(c) => c,
            Err(e) => {
                println!("FAIL colour conversion {w}x{h}: {e}");
                return 1;
            }
        };
        let (tx, rx) = mpsc::channel::<(Encoded, Instant)>();
        let sink = Arc::new(move |e: Encoded| {
            let _ = tx.send((e, Instant::now()));
        });
        let enc = if software { Encoder::open_software(&dev, w, h, fps, sink) } else { Encoder::open(codec, &dev, output.luid, w, h, fps, fast, sink) };
        let mut enc = match enc {
            Ok(e) => e,
            Err(e) => {
                println!("encoder  {label}: none ({e})");
                failed |= codec == Codec::H264 && !software;
                continue;
            }
        };
        println!("encoder  {label}: {} ({}), {w}x{h}@{fps}, {} kbit/s", enc.name, if enc.hardware { "hardware" } else { "software" }, enc.bitrate / 1000);

        // Paced at the frame rate like a session; a keyframe every 30 frames so both kinds get measured.
        let epoch = Instant::now();
        let mut submitted = Vec::new();
        let interval = Duration::from_micros(1_000_000 / fps as u64);
        for i in 0..FRAMES {
            let due = epoch + interval * i as u32;
            while Instant::now() < due {
                let _ = dupl.next(1, &mut pointer);
            }
            let ready = Instant::now();
            while !enc.ready() && ready.elapsed() < Duration::from_millis(500) {
                std::thread::sleep(Duration::from_micros(200));
            }
            let ts = epoch.elapsed().as_micros() as u64;
            if let Err(e) = conv.convert().and_then(|t| enc.encode(&t, ts, i % 30 == 0)) {
                println!("FAIL encode frame {i}: {e}");
                failed = true;
                break;
            }
            submitted.push(ts);
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut out = Vec::new();
        while out.len() < submitted.len() {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(x) => out.push(x),
                Err(_) => break,
            }
        }
        drop(enc);
        let mut lat: Vec<f64> = out.iter().map(|(e, at)| (*at - epoch).as_secs_f64() * 1e3 - e.ts_us as f64 / 1e3).collect();
        lat.sort_by(f64::total_cmp);
        let keys: Vec<usize> = out.iter().filter(|(e, _)| e.key).map(|(e, _)| e.data.len()).collect();
        let deltas: Vec<usize> = out.iter().filter(|(e, _)| !e.key).map(|(e, _)| e.data.len()).collect();
        let avg = |v: &[usize]| if v.is_empty() { 0 } else { v.iter().sum::<usize>() / v.len() };
        println!(
            "         {} of {} frames out, encode latency p50 {:.2} ms p95 {:.2} ms; {} keyframes avg {} B, deltas avg {} B",
            out.len(),
            submitted.len(),
            percentile(&lat, 0.5),
            percentile(&lat, 0.95),
            keys.len(),
            avg(&keys),
            avg(&deltas)
        );
        if out.len() < submitted.len() / 2 || keys.is_empty() {
            failed = true;
        }
    }
    drop(dupl);

    match loopback::mix_format() {
        Ok(f) => {
            let packets = Arc::new(std::sync::atomic::AtomicU32::new(0));
            let p = packets.clone();
            let lb = loopback::Loopback::spawn(Arc::new(std::sync::atomic::AtomicBool::new(true)), Instant::now(), move |_| {
                p.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            });
            std::thread::sleep(Duration::from_millis(500));
            drop(lb);
            println!("audio    loopback mix format {f} → 48000 Hz stereo s16; {} packets in 0.5 s", packets.load(std::sync::atomic::Ordering::Relaxed));
        }
        Err(e) => println!("audio    loopback unavailable: {e}"),
    }
    println!("{}", if failed { "RESULT   FAIL" } else { "RESULT   ok" });
    i32::from(failed)
}
