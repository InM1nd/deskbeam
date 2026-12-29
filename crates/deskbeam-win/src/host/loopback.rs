//! What the PC plays (Protocol §6.3): WASAPI loopback of the default render endpoint, in its mix format, turned
//! into 48 kHz stereo Int16LE packets of 10 ms. Follows default-device changes (checked once a second) and
//! survives unplugged / invalidated devices by reopening.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use deskbeam_core::frames::{self, FORMAT_I16LE};
use deskbeam_core::pcm::{SampleFormat, ToStereo48k};
use windows::core::{Result, HSTRING, PWSTR};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

use crate::storage::{data_dir, log};

/// 10 ms at 48 kHz, stereo.
const PACKET_SAMPLES: usize = 480 * 2;

/// A mix format we can convert.
pub struct MixFormat {
    pub rate: u32,
    pub channels: u16,
    pub bits: u16,
    pub format: SampleFormat,
}

impl std::fmt::Display for MixFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} Hz, {} ch, {}-bit {:?}", self.rate, self.channels, self.bits, self.format)
    }
}

unsafe fn parse_format(p: *const WAVEFORMATEX) -> Option<MixFormat> {
    let wf = p.read_unaligned();
    // WAVE_FORMAT_EXTENSIBLE carries the real tag in its SubFormat GUID's first field.
    let tag = if wf.wFormatTag == 0xFFFE && wf.cbSize >= 22 {
        (p as *const WAVEFORMATEXTENSIBLE).read_unaligned().SubFormat.data1 as u16
    } else {
        wf.wFormatTag
    };
    let format = match (tag, wf.wBitsPerSample) {
        (3, 32) => SampleFormat::F32,
        (1, 16) => SampleFormat::I16,
        (1, 32) => SampleFormat::I32,
        _ => return None,
    };
    let fmt = MixFormat { rate: wf.nSamplesPerSec, channels: wf.nChannels, bits: wf.wBitsPerSample, format };
    // The converter assumes packed frames of `channels` samples.
    (wf.nBlockAlign as usize == fmt.channels as usize * (fmt.bits as usize / 8)).then_some(fmt)
}

unsafe fn default_device() -> Result<(IMMDevice, String)> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let id: PWSTR = device.GetId()?;
    let s = id.to_string().unwrap_or_default();
    CoTaskMemFree(Some(id.0 as *const _));
    Ok((device, s))
}

/// The default render endpoint's mix format (for the self-test).
pub fn mix_format() -> Result<MixFormat> {
    unsafe {
        let (device, _) = default_device()?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let p = client.GetMixFormat()?;
        let f = parse_format(p);
        CoTaskMemFree(Some(p as *const _));
        f.ok_or_else(|| E_FAIL.into())
    }
}

/// The output device is muted; loopback still hears what is played. Ends with this value, or at DeskBeam's next start
/// if it does not live to do it: a PC that stays silent for no visible reason is worse than an echo.
struct Silent(IAudioEndpointVolume);

fn marker() -> std::path::PathBuf {
    data_dir().join("muted.txt")
}

impl Silent {
    /// None when the user had muted it already: that is not ours to end.
    unsafe fn new(device: &IMMDevice, id: &str) -> Option<Silent> {
        let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).ok()?;
        if volume.GetMute().ok()?.as_bool() {
            return None;
        }
        std::fs::write(marker(), id).ok()?;
        volume.SetMute(true, std::ptr::null()).ok()?;
        Some(Silent(volume))
    }
}

impl Drop for Silent {
    fn drop(&mut self) {
        if unsafe { self.0.SetMute(false, std::ptr::null()) }.is_ok() {
            let _ = std::fs::remove_file(marker());
        }
    }
}

/// Ends a silence that a crash left behind.
pub fn unmute_leftover() {
    let Ok(id) = std::fs::read_to_string(marker()) else { return };
    let done = unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .and_then(|e| e.GetDevice(&HSTRING::from(id)))
            .and_then(|d| d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None))
            .and_then(|v| v.SetMute(false, std::ptr::null()))
    };
    log(&format!("app: sound was still off from a share: {done:?}"));
    let _ = std::fs::remove_file(marker());
}

pub struct Loopback {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Loopback {
    /// `sink` gets complete §3 audio frames (header + PCM); `epoch` is the session's timestamp origin.
    /// `on`, and `mute` (silence on the PC itself meanwhile): may change at any time.
    pub fn spawn(on: Arc<AtomicBool>, mute: Arc<AtomicBool>, epoch: Instant, sink: impl Fn(Vec<u8>) + Send + 'static) -> Loopback {
        let stop = Arc::new(AtomicBool::new(false));
        let (o, s) = (on, stop.clone());
        let thread = std::thread::Builder::new()
            .name("deskbeam-loopback".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                while !s.load(Ordering::Relaxed) {
                    if !o.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    if let Err(e) = capture(&o, &mute, &s, epoch, &sink) {
                        log(&format!("host: loopback: {e}"));
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
                CoUninitialize();
            })
            .ok();
        Loopback { stop, thread }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Captures until audio is switched off, the session stops, or the default device changes (Ok) or fails (Err).
unsafe fn capture(on: &AtomicBool, mute: &AtomicBool, stop: &AtomicBool, epoch: Instant, sink: &dyn Fn(Vec<u8>)) -> Result<()> {
    let (device, id) = default_device()?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let p = client.GetMixFormat()?;
    let fmt = parse_format(p);
    let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, p, None);
    CoTaskMemFree(Some(p as *const _));
    init?;
    let fmt = fmt.ok_or_else(|| windows::core::Error::new(E_FAIL, "unsupported mix format"))?;
    let mut conv = ToStereo48k::new(fmt.rate, fmt.channels, fmt.format).ok_or_else(|| windows::core::Error::new(E_FAIL, "unsupported mix format"))?;
    let block = fmt.channels as usize * (fmt.bits as usize / 8);
    let cap: IAudioCaptureClient = client.GetService()?;
    client.Start()?;
    log(&format!("host: loopback {fmt}"));

    let mut pcm: Vec<i16> = Vec::with_capacity(PACKET_SAMPLES * 4);
    let mut checked = Instant::now();
    let (mut silent, mut wanted) = (None, false);
    let result = (|| -> Result<()> {
        while on.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
            if mute.load(Ordering::Relaxed) != wanted {
                wanted = !wanted;
                silent = if wanted { Silent::new(&device, &id) } else { None };
            }
            while cap.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    // Silence need not be sent (§6.3); start the next sound cleanly.
                    conv.reset();
                    pcm.clear();
                } else {
                    conv.push(std::slice::from_raw_parts(data, frames as usize * block), &mut pcm);
                }
                cap.ReleaseBuffer(frames)?;
            }
            let mut start = 0;
            while pcm.len() - start >= PACKET_SAMPLES {
                let bytes: Vec<u8> = pcm[start..start + PACKET_SAMPLES].iter().flat_map(|s| s.to_le_bytes()).collect();
                sink(frames::build_audio(epoch.elapsed().as_micros() as u64, 48_000, 2, FORMAT_I16LE, &bytes));
                start += PACKET_SAMPLES;
            }
            pcm.drain(..start);
            if checked.elapsed() >= Duration::from_secs(1) {
                checked = Instant::now();
                if default_device().map(|(_, now)| now != id).unwrap_or(true) {
                    return Ok(()); // the default output changed: follow it
                }
            }
        }
        Ok(())
    })();
    drop(silent);
    let _ = client.Stop();
    result
}
