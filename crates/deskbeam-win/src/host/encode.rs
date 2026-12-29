//! Media Foundation video encoder for Open PC: the GPU's own hardware MFT (asynchronous, fed NV12 D3D11 textures
//! of the same device, low-latency, CBR, no B-frames, long GOP, keyframes on demand through `ICodecAPI`), or
//! Microsoft's software H.264 MFT as the last resort (synchronous, fed a CPU copy).
//!
//! Output: one Annex B access unit per sample; keyframes always carry their parameter sets (from the stream, or
//! the media type's sequence header when the encoder leaves them out).

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use deskbeam_core::annexb;
use deskbeam_core::pc;
use deskbeam_core::protocol::Codec;
use windows::core::{Interface, Result, GUID, VARIANT};
use windows::Win32::Foundation::{E_FAIL, LUID};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};

use super::capture::Device;

/// One encoded access unit.
pub struct Encoded {
    pub key: bool,
    pub ts_us: u64,
    pub data: Vec<u8>,
}

/// Where encoded access units go (called from the encoder's event thread for hardware MFTs).
pub type Sink = Arc<dyn Fn(Encoded) + Send + Sync>;

fn subtype(codec: Codec) -> GUID {
    if codec == Codec::H264 {
        MFVideoFormat_H264
    } else {
        MFVideoFormat_HEVC
    }
}

/// Async MFTs are free-threaded (MTA objects): their methods may be called from any thread.
struct Mta<T>(T);
unsafe impl<T> Send for Mta<T> {}

unsafe fn activates(category: GUID, flags: MFT_ENUM_FLAG, codec: Codec, luid: Option<LUID>) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // MFTEnum2 with the adapter LUID: only encoders of the GPU that owns the captured output.
    let mut ok = false;
    if let Some(luid) = luid {
        let mut attrs = None;
        if MFCreateAttributes(&mut attrs, 1).is_ok() {
            if let Some(a) = attrs {
                let blob = std::slice::from_raw_parts(&luid as *const LUID as *const u8, std::mem::size_of::<LUID>());
                ok = a.SetBlob(&MFT_ENUM_ADAPTER_LUID, blob).is_ok()
                    && MFTEnum2(category, flags, Some(&input), Some(&output), &a, &mut list, &mut count).is_ok();
            }
        }
    }
    if !ok && MFTEnumEx(category, flags, Some(&input), Some(&output), &mut list, &mut count).is_err() {
        return Vec::new();
    }
    if list.is_null() {
        return Vec::new();
    }
    let out = std::slice::from_raw_parts_mut(list, count as usize).iter_mut().filter_map(|s| s.take()).collect();
    CoTaskMemFree(Some(list as *const c_void));
    out
}

unsafe fn friendly_name(a: &IMFActivate) -> String {
    let mut p = windows::core::PWSTR::null();
    let mut len = 0u32;
    if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len).is_err() || p.is_null() {
        return "unnamed encoder".into();
    }
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const c_void));
    s
}

/// Encoder state the output side needs (the event thread for async MFTs).
struct Output {
    codec: Codec,
    /// Latest parameter sets (Annex B), for keyframes that come without them.
    cache: Vec<u8>,
    provides_samples: bool,
    out_size: u32,
    sink: Sink,
}

impl Output {
    unsafe fn negotiate(&mut self, mft: &IMFTransform) -> Result<()> {
        if let Ok(t) = mft.GetOutputCurrentType(0) {
            if let Ok(n) = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                let mut blob = vec![0u8; n as usize];
                if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None).is_ok() && (blob.starts_with(&[0, 0, 1]) || blob.starts_with(&[0, 0, 0, 1])) {
                    let sets = annexb::parameter_sets(self.codec, &blob);
                    if !sets.is_empty() {
                        self.cache = sets;
                    }
                }
            }
        }
        let info = mft.GetOutputStreamInfo(0)?;
        let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        self.provides_samples = info.dwFlags & provides != 0;
        self.out_size = info.cbSize.max(1 << 20);
        Ok(())
    }

    /// One ProcessOutput call. Ok(false) = the encoder needs more input.
    unsafe fn pull(&mut self, mft: &IMFTransform) -> Result<bool> {
        let provided = if self.provides_samples {
            None
        } else {
            let s = MFCreateSample()?;
            s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
            Some(s)
        };
        let mut buf = MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(provided), dwStatus: 0, pEvents: ManuallyDrop::new(None) };
        let mut status = 0u32;
        let hr = mft.ProcessOutput(0, std::slice::from_mut(&mut buf), &mut status);
        let sample = ManuallyDrop::take(&mut buf.pSample);
        ManuallyDrop::drop(&mut buf.pEvents);
        match hr {
            Ok(()) => {
                if let Some(s) = sample {
                    self.deliver(&s)?;
                }
                Ok(true)
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(false),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let t = mft.GetOutputAvailableType(0, 0)?;
                mft.SetOutputType(0, &t, 0)?;
                self.negotiate(mft)?;
                Ok(true)
            }
            Err(e) => Err(e),
        }
    }

    unsafe fn deliver(&mut self, sample: &IMFSample) -> Result<()> {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let mut p: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        buffer.Lock(&mut p, None, Some(&mut len))?;
        let data = std::slice::from_raw_parts(p, len as usize).to_vec();
        buffer.Unlock()?;
        if data.is_empty() {
            return Ok(());
        }
        let ts_us = (sample.GetSampleTime().unwrap_or(0).max(0) / 10) as u64;
        let data = annexb::with_parameter_sets(self.codec, data, &mut self.cache);
        let key = annexb::is_keyframe(self.codec, &data);
        (self.sink)(Encoded { key, ts_us, data });
        Ok(())
    }
}

enum Kind {
    Async {
        /// METransformNeedInput events not yet answered with ProcessInput.
        credits: Arc<AtomicI32>,
        pump: Option<JoinHandle<()>>,
    },
    Sync {
        output: Output,
        staging: ID3D11Texture2D,
        context: ID3D11DeviceContext,
    },
}

pub struct Encoder {
    mft: IMFTransform,
    codec_api: Option<ICodecAPI>,
    kind: Kind,
    failed: Arc<AtomicBool>,
    pub codec: Codec,
    pub name: String,
    pub hardware: bool,
    pub bitrate: u32,
    width: u32,
    height: u32,
    fps: u32,
}

unsafe fn set_api(api: &ICodecAPI, key: &GUID, v: VARIANT) {
    let _ = api.SetValue(key, &v);
}

unsafe fn video_type(subtype: GUID, w: u32, h: u32, fps: u32) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
    t.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    // BT.709 limited range, what the colour converter writes and what the Mac decodes.
    t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
    t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
    t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
    t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    Ok(t)
}

impl Encoder {
    /// The first hardware encoder of the device's adapter that takes `codec` at this size and rate.
    /// `sink` receives every access unit. `fast`: sooner rather than finer. `bitrate`: None = by size and rate.
    #[allow(clippy::too_many_arguments)]
    pub fn open(codec: Codec, dev: &Device, luid: LUID, width: u32, height: u32, fps: u32, bitrate: Option<u32>, fast: bool, sink: Sink) -> Result<Encoder> {
        let hw = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
        Encoder::first(hw, Some(luid), true, codec, dev, width, height, fps, bitrate, fast, sink)
    }

    /// Microsoft's software H.264 encoder (fed CPU copies of the NV12 surfaces of `dev`): the last resort.
    pub fn open_software(dev: &Device, width: u32, height: u32, fps: u32, bitrate: Option<u32>, sink: Sink) -> Result<Encoder> {
        let sw = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        Encoder::first(sw, None, false, Codec::H264, dev, width, height, fps, bitrate, false, sink)
    }

    #[allow(clippy::too_many_arguments)]
    fn first(flags: MFT_ENUM_FLAG, luid: Option<LUID>, hardware: bool, codec: Codec, dev: &Device, w: u32, h: u32, fps: u32, bitrate: Option<u32>, fast: bool, sink: Sink) -> Result<Encoder> {
        let mut last: windows::core::Error = windows::core::Error::new(E_FAIL, "no encoder installed");
        unsafe {
            for a in activates(MFT_CATEGORY_VIDEO_ENCODER, flags, codec, luid) {
                let name = friendly_name(&a);
                match Encoder::setup(&a, codec, dev, hardware, w, h, fps, bitrate, fast, sink.clone()) {
                    Ok(mut e) => {
                        e.name = name;
                        return Ok(e);
                    }
                    Err(e) => {
                        crate::storage::log(&format!("host: encoder {name} ({}) refused: {e}", codec.as_str()));
                        let _ = a.ShutdownObject();
                        last = e;
                    }
                }
            }
        }
        Err(last)
    }

    /// `hardware`: an async MFT fed D3D11 textures; otherwise a sync MFT fed CPU copies made on `dev`.
    #[allow(clippy::too_many_arguments)]
    unsafe fn setup(a: &IMFActivate, codec: Codec, dev: &Device, hardware: bool, w: u32, h: u32, fps: u32, bitrate: Option<u32>, fast: bool, sink: Sink) -> Result<Encoder> {
        let mft: IMFTransform = a.ActivateObject()?;
        let attrs = mft.GetAttributes()?;
        let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
        if hardware != is_async {
            return Err(E_FAIL.into()); // hardware path = async MFT with D3D11, software path = sync MFT
        }
        if is_async {
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        }
        let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        if hardware {
            if attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                return Err(E_FAIL.into());
            }
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, dev.manager.as_raw() as usize)?;
        }

        let bitrate = bitrate.unwrap_or_else(|| pc::bitrate(codec, w, h, fps));
        let codec_api = mft.cast::<ICodecAPI>().ok();
        if let Some(api) = &codec_api {
            set_api(api, &CODECAPI_AVLowLatencyMode, VARIANT::from(true));
            set_api(api, &CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
            set_api(api, &CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(bitrate));
            set_api(api, &CODECAPI_AVEncCommonMaxBitRate, VARIANT::from(bitrate));
            set_api(api, &CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
            if fast {
                // Balanced. AMD's default is its finest and slowest: 7.8 ms a frame at 1440p on an RX 9070 XT, against
                // 3.9 ms here and 3.4 ms at 0, the fastest.
                set_api(api, &CODECAPI_AVEncCommonQualityVsSpeed, VARIANT::from(50u32));
            }
            // Long GOP: recovery is on demand (request_keyframe), so periodic IDRs only cost bandwidth.
            set_api(api, &CODECAPI_AVEncMPVGOPSize, VARIANT::from((fps * 600).min(0xFFFF)));
        }

        let out_type = video_type(subtype(codec), w, h, fps)?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        let profile = if codec == Codec::H264 { eAVEncH264VProfile_High.0 as u32 } else { eAVEncH265VProfile_Main_420_8.0 as u32 };
        out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
        mft.SetOutputType(0, &out_type, 0)?;
        let in_type = video_type(MFVideoFormat_NV12, w, h, fps)?;
        if mft.SetInputType(0, &in_type, 0).is_err() {
            // Some encoders only take their own offered type: the first NV12 one, with our size and rate.
            let mut set = false;
            for i in 0u32..32 {
                let Ok(t) = mft.GetInputAvailableType(0, i) else { break };
                if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                    t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
                    t.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
                    mft.SetInputType(0, &t, 0)?;
                    set = true;
                    break;
                }
            }
            if !set {
                return Err(MF_E_INVALIDMEDIATYPE.into());
            }
        }

        let mut output = Output { codec, cache: Vec::new(), provides_samples: false, out_size: 0, sink };
        output.negotiate(&mft)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

        let failed = Arc::new(AtomicBool::new(false));
        let kind = if is_async {
            let credits = Arc::new(AtomicI32::new(0));
            let events: IMFMediaEventGenerator = mft.cast()?;
            let job = Mta((mft.clone(), events, output));
            let (c, f) = (credits.clone(), failed.clone());
            let pump = std::thread::Builder::new()
                .name("deskbeam-encoder".into())
                .spawn(move || {
                    // Whole-struct move (not a field capture), so the Send wrapper is what crosses threads.
                    let job = job;
                    let Mta((mft, events, mut output)) = job;
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    pump(&mft, &events, &mut output, &c, &f);
                    CoUninitialize();
                })
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
            Kind::Async { credits, pump: Some(pump) }
        } else {
            Kind::Sync { output, staging: staging(dev, w, h)?, context: dev.context.clone() }
        };
        Ok(Encoder { mft, codec_api, kind, failed, codec, name: String::new(), hardware: is_async, bitrate, width: w, height: h, fps })
    }

    /// The encoder can take a frame now (async MFTs ask for input one frame at a time).
    pub fn ready(&self) -> bool {
        match &self.kind {
            Kind::Async { credits, .. } => credits.load(Ordering::Acquire) > 0,
            Kind::Sync { .. } => true,
        }
    }

    /// The encoder reported an error; it has to be replaced.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    /// Encodes `nv12` (a texture of the encoder's device, encode size). `key` forces an IDR.
    pub fn encode(&mut self, nv12: &ID3D11Texture2D, ts_us: u64, key: bool) -> Result<()> {
        unsafe {
            if key {
                if let Some(api) = &self.codec_api {
                    set_api(api, &CODECAPI_AVEncVideoForceKeyFrame, VARIANT::from(1u32));
                }
            }
            let sample = MFCreateSample()?;
            match &mut self.kind {
                Kind::Async { .. } => {
                    let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12, 0, false)?;
                    if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                        buffer.SetCurrentLength(b2.GetContiguousLength()?)?;
                    }
                    sample.AddBuffer(&buffer)?;
                }
                Kind::Sync { staging, context, .. } => {
                    sample.AddBuffer(&read_back(context, staging, nv12, self.width, self.height)?)?;
                }
            }
            sample.SetSampleTime((ts_us as i64).saturating_mul(10))?;
            sample.SetSampleDuration(10_000_000 / self.fps.max(1) as i64)?;
            match self.mft.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                // Not taking input right now: this frame is skipped (before encoding, so nothing breaks).
                Err(e) if e.code() == MF_E_NOTACCEPTING => return Ok(()),
                Err(e) => return Err(e),
            }
            match &mut self.kind {
                Kind::Async { credits, .. } => {
                    credits.fetch_sub(1, Ordering::AcqRel);
                }
                Kind::Sync { output, .. } => while output.pull(&self.mft)? {},
            }
        }
        Ok(())
    }
}

/// Event loop of an async MFT: NeedInput → one more credit, HaveOutput → ProcessOutput. Ends at shutdown.
unsafe fn pump(mft: &IMFTransform, events: &IMFMediaEventGenerator, output: &mut Output, credits: &AtomicI32, failed: &AtomicBool) {
    loop {
        let Ok(ev) = events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) else { break };
        if ev.GetStatus().map(|s| s.is_err()).unwrap_or(true) {
            failed.store(true, Ordering::Release);
            break;
        }
        match ev.GetType().unwrap_or(0) as i32 {
            t if t == METransformNeedInput.0 => {
                credits.fetch_add(1, Ordering::AcqRel);
            }
            t if t == METransformHaveOutput.0 => {
                if let Err(e) = output.pull(mft) {
                    crate::storage::log(&format!("host: encoder output failed: {e}"));
                    failed.store(true, Ordering::Release);
                    break;
                }
            }
            t if t == MEError.0 => {
                failed.store(true, Ordering::Release);
                break;
            }
            _ => {}
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Kind::Async { pump, .. } = &mut self.kind {
                // Shutdown makes the blocked GetEvent return MF_E_SHUTDOWN, which ends the pump thread.
                match self.mft.cast::<IMFShutdown>() {
                    Ok(s) => {
                        let _ = s.Shutdown();
                        if let Some(p) = pump.take() {
                            let _ = p.join();
                        }
                    }
                    Err(_) => drop(pump.take()), // detach: it ends with the MFT
                }
            }
        }
    }
}

unsafe fn staging(dev: &Device, w: u32, h: u32) -> Result<ID3D11Texture2D> {
    let td = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut t = None;
    dev.device.CreateTexture2D(&td, None, Some(&mut t))?;
    t.ok_or_else(|| E_FAIL.into())
}

/// GPU NV12 → tightly packed system-memory NV12 for the software encoder.
unsafe fn read_back(context: &ID3D11DeviceContext, staging: &ID3D11Texture2D, nv12: &ID3D11Texture2D, w: u32, h: u32) -> Result<IMFMediaBuffer> {
    context.CopyResource(staging, nv12);
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
    let (w, h, pitch) = (w as usize, h as usize, mapped.RowPitch as usize);
    let size = w * h * 3 / 2;
    let result = (|| -> Result<IMFMediaBuffer> {
        let buffer = MFCreateMemoryBuffer(size as u32)?;
        let mut p: *mut u8 = std::ptr::null_mut();
        buffer.Lock(&mut p, None, None)?;
        let src = mapped.pData as *const u8;
        // Y rows, then the interleaved UV rows, which start after `h` rows of the mapped pitch.
        for row in 0..h + h / 2 {
            std::ptr::copy_nonoverlapping(src.add(row * pitch), p.add(row * w), w);
        }
        buffer.Unlock()?;
        buffer.SetCurrentLength(size as u32)?;
        Ok(buffer)
    })();
    context.Unmap(staging, 0);
    result
}
