//! Low-latency system audio: event-driven shared-mode WASAPI on the default render endpoint,
//! fed from the jitter buffer (48 kHz stereo Int16 PCM, ~55 ms cushion, never more than 180 ms behind).
//! The render thread runs under MMCSS "Pro Audio" so it is scheduled ahead of ordinary threads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use deskbeam_core::audio_ring::JitterBuffer;
use windows::core::{w, Result};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, WaitForSingleObject};

use crate::storage::log;

pub struct AudioPlayer {
    pub buffer: Arc<Mutex<JitterBuffer>>,
    muted: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioPlayer {
    pub fn start(muted: bool) -> AudioPlayer {
        let buffer = Arc::new(Mutex::new(JitterBuffer::for_48k_stereo()));
        let muted = Arc::new(AtomicBool::new(muted));
        let stop = Arc::new(AtomicBool::new(false));
        let (b, m, s) = (buffer.clone(), muted.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("deskbeam-audio".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let mut task_index = 0u32;
                let mmcss = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task_index)
                    .inspect_err(|e| log(&format!("audio: MMCSS Pro Audio unavailable: {e}")))
                    .ok();
                while !s.load(Ordering::Relaxed) {
                    // Device missing / unplugged / invalidated: retry on whatever is the default endpoint then.
                    if let Err(e) = play(&b, &m, &s) {
                        log(&format!("audio: {e}"));
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
                if let Some(h) = mmcss {
                    let _ = AvRevertMmThreadCharacteristics(h);
                }
                log(&format!("audio: {} underruns this stream", b.lock().unwrap().underruns()));
                CoUninitialize();
            })
            .ok();
        AudioPlayer { buffer, muted, stop, thread }
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    /// Audio switched off on the Mac: drop what is buffered.
    pub fn clear(&self) {
        self.buffer.lock().unwrap().clear();
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

unsafe fn play(buffer: &Mutex<JitterBuffer>, muted: &AtomicBool, stop: &AtomicBool) -> Result<()> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: 48_000,
        nAvgBytesPerSec: 48_000 * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    // AUTOCONVERTPCM: the engine resamples / converts to the device mix format for us.
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // 20 ms engine buffer: scheduling headroom; latency is set by the jitter buffer, not this.
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 200_000, 0, &format, None)?;
    let event = CreateEventW(None, false, false, None)?;
    let result = (|| -> Result<()> {
        client.SetEventHandle(event)?;
        let render: IAudioRenderClient = client.GetService()?;
        let frames = client.GetBufferSize()?;
        client.Start()?;
        while !stop.load(Ordering::Relaxed) {
            WaitForSingleObject(event, 200);
            let free = frames.saturating_sub(client.GetCurrentPadding()?);
            if free == 0 {
                continue;
            }
            let data = render.GetBuffer(free)?;
            let out = std::slice::from_raw_parts_mut(data as *mut i16, free as usize * 2);
            buffer.lock().unwrap().pull(out); // drains even when muted, so unmuting is instantly in sync
            if muted.load(Ordering::Relaxed) {
                out.fill(0);
            }
            render.ReleaseBuffer(free, 0)?;
        }
        Ok(())
    })();
    let _ = client.Stop();
    let _ = CloseHandle(event);
    result
}
