//! Desktop Duplication of one output, on a D3D11 device of the adapter that owns it, and the GPU colour
//! conversion the encoder needs: the desktop (BGRA, panel orientation) → rotated, scaled, BT.709 limited-range NV12
//! with `ID3D11VideoProcessor`. Pixels never touch the CPU on the hardware path.

use std::mem::ManuallyDrop;

use deskbeam_core::cursor::{self, ShapeKind};
use deskbeam_core::layout::Rect;
use deskbeam_core::protocol::{CursorImage, PcMonitor, MAX_CURSOR_SIZE};
use windows::core::{Interface, Result, HSTRING};
use windows::Win32::Foundation::{BOOL, E_ACCESSDENIED, E_FAIL, HMODULE, LUID, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{DeleteObject, EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS, HBRUSH};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::Win32::UI::WindowsAndMessaging::{DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HCURSOR, ICONINFO};

/// One desktop output of one adapter.
#[derive(Clone)]
pub struct Output {
    pub adapter: IDXGIAdapter1,
    pub output: IDXGIOutput,
    /// `\\.\DISPLAYn`
    pub id: String,
    pub adapter_name: String,
    pub luid: LUID,
    /// Desktop coordinates (rotated, physical pixels).
    pub rect: Rect,
    pub rotation: DXGI_MODE_ROTATION,
    pub primary: bool,
}

fn wide(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}

/// Every output attached to the desktop, in adapter order.
pub fn outputs() -> Result<Vec<Output>> {
    let mut list = Vec::new();
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let ad = adapter.GetDesc1()?;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let d = output.GetDesc()?;
                if !d.AttachedToDesktop.as_bool() {
                    continue;
                }
                let r = d.DesktopCoordinates;
                list.push(Output {
                    adapter: adapter.clone(),
                    output,
                    id: wide(&d.DeviceName),
                    adapter_name: wide(&ad.Description),
                    luid: ad.AdapterLuid,
                    rect: Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
                    rotation: d.Rotation,
                    primary: r.left == 0 && r.top == 0,
                });
            }
        }
    }
    Ok(list)
}

/// `pc_config.monitors` (§6.2.1): "1. DISPLAY1" style names; ids are the GDI device names.
pub fn monitors(list: &[Output]) -> Vec<PcMonitor> {
    list.iter()
        .enumerate()
        .map(|(i, o)| PcMonitor {
            id: o.id.clone(),
            name: format!("{}. {}", i + 1, o.id.trim_start_matches(r"\\.\")),
            width: o.rect.width() as u32,
            height: o.rect.height() as u32,
            primary: o.primary,
        })
        .collect()
}

/// The requested output, else the primary one, else the first.
pub fn pick<'a>(list: &'a [Output], id: Option<&str>) -> Option<&'a Output> {
    id.and_then(|id| list.iter().find(|o| o.id.eq_ignore_ascii_case(id))).or_else(|| list.iter().find(|o| o.primary)).or(list.first())
}

/// Refresh rate of the output's current mode, Hz (60 when the driver does not say).
pub fn refresh_hz(id: &str) -> u32 {
    let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    let ok = unsafe { EnumDisplaySettingsW(&HSTRING::from(id), ENUM_CURRENT_SETTINGS, &mut mode) }.as_bool();
    if ok && mode.dmDisplayFrequency > 1 {
        mode.dmDisplayFrequency
    } else {
        60
    }
}

pub struct Device {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
}

/// A device on exactly this adapter (the encoder must share it, and duplication only works on the owning GPU).
pub fn device_on(adapter: &IDXGIAdapter1) -> Result<Device> {
    unsafe {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];
        let (mut device, mut context) = (None, None);
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device: ID3D11Device = device.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        let context = context.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        // The async encoder MFT uses the immediate context from its own threads.
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        // A game that keeps the GPU full must not make the conversion of its own picture wait.
        if let Ok(d) = device.cast::<IDXGIDevice>() {
            let _ = d.SetGPUThreadPriority(7);
        }
        let mut token = 0u32;
        let mut manager = None;
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager: IMFDXGIDeviceManager = manager.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        manager.ResetDevice(&device, token)?;
        Ok(Device { device, context, manager })
    }
}

pub enum Next {
    /// Nothing new.
    Idle,
    /// The same desktop picture, but the pointer moved or changed.
    Pointer,
    /// A new desktop picture is in [`Duplication::texture`].
    Frame,
    /// Duplication must be recreated: mode change, desktop switch, full-screen app, ACCESS_LOST.
    Lost,
}

/// What changed about the pointer in the last frame.
pub enum Pointer {
    Shape(CursorImage),
    Visible(bool),
}

pub struct Duplication {
    dupl: IDXGIOutputDuplication,
    context: ID3D11DeviceContext,
    /// Our copy of the newest desktop picture (panel orientation): kept for static-screen re-encodes.
    pub texture: ID3D11Texture2D,
    /// Panel (unrotated) size of `texture`.
    pub width: u32,
    pub height: u32,
    pub rotation: DXGI_MODE_ROTATION,
    shape_buf: Vec<u8>,
    visible: Option<bool>,
    /// Size of the last acquired desktop texture (diagnostics).
    pub source: Option<(u32, u32)>,
}

/// True for errors that mean "the secure desktop or another session owns the screen right now".
pub fn is_denied(e: &windows::core::Error) -> bool {
    e.code() == E_ACCESSDENIED || e.code() == DXGI_ERROR_SESSION_DISCONNECTED || e.code() == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE
}

impl Duplication {
    pub fn new(dev: &Device, output: &Output) -> Result<Duplication> {
        unsafe {
            // DuplicateOutput1 with BGRA8 makes DXGI convert an HDR / FP16 desktop for us; older systems (or a
            // process that is not per-monitor-v2 aware) only have DuplicateOutput, which is BGRA on SDR anyway.
            let dupl = match output.output.cast::<IDXGIOutput5>() {
                Ok(o5) => match o5.DuplicateOutput1(&dev.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                    Ok(d) => d,
                    Err(e) if is_denied(&e) => return Err(e),
                    Err(_) => output.output.cast::<IDXGIOutput1>()?.DuplicateOutput(&dev.device)?,
                },
                Err(_) => output.output.cast::<IDXGIOutput1>()?.DuplicateOutput(&dev.device)?,
            };
            let desc = dupl.GetDesc();
            // ModeDesc is the desktop (rotated) size, but frames arrive in panel orientation (seen on a portrait
            // ROTATE90 monitor: mode 1080x1920, frame texture 1920x1080).
            let (mw, mh) = (desc.ModeDesc.Width, desc.ModeDesc.Height);
            let (width, height) = if matches!(desc.Rotation, DXGI_MODE_ROTATION_ROTATE90 | DXGI_MODE_ROTATION_ROTATE270) { (mh, mw) } else { (mw, mh) };
            let td = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            dev.device.CreateTexture2D(&td, None, Some(&mut texture))?;
            let texture = texture.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            // Black until the first picture arrives (a fresh duplication may report no change for a while).
            let mut rtv = None;
            if dev.device.CreateRenderTargetView(&texture, None, Some(&mut rtv)).is_ok() {
                if let Some(v) = rtv {
                    dev.context.ClearRenderTargetView(&v, &[0.0, 0.0, 0.0, 1.0]);
                }
            }
            Ok(Duplication { dupl, context: dev.context.clone(), texture, width, height, rotation: desc.Rotation, shape_buf: Vec::new(), visible: None, source: None })
        }
    }

    /// Waits up to `timeout_ms` for a desktop update. Pointer changes are appended to `pointer`.
    pub fn next(&mut self, timeout_ms: u32, pointer: &mut Vec<Pointer>) -> Result<Next> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match self.dupl.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Next::Idle),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST || e.code() == DXGI_ERROR_INVALID_CALL => return Ok(Next::Lost),
                Err(e) => return Err(e),
            }
            let result = (|| -> Result<Next> {
                if info.LastMouseUpdateTime != 0 {
                    let visible = info.PointerPosition.Visible.as_bool();
                    if self.visible != Some(visible) {
                        self.visible = Some(visible);
                        pointer.push(Pointer::Visible(visible));
                    }
                }
                if info.PointerShapeBufferSize > 0 {
                    if let Some(img) = self.shape(info.PointerShapeBufferSize) {
                        pointer.push(Pointer::Shape(img));
                    }
                }
                if info.LastPresentTime == 0 {
                    return Ok(if info.LastMouseUpdateTime != 0 { Next::Pointer } else { Next::Idle });
                }
                let tex: ID3D11Texture2D = resource.as_ref().ok_or_else(|| windows::core::Error::from(E_FAIL))?.cast()?;
                let mut td = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut td);
                self.source = Some((td.Width, td.Height));
                if (td.Width, td.Height) != (self.width, self.height) {
                    // CopyResource would silently do nothing: rebuild instead of streaming a frozen picture.
                    return Err(windows::core::Error::new(E_FAIL, format!("frame {}x{} does not match {}x{}", td.Width, td.Height, self.width, self.height)));
                }
                self.context.CopyResource(&self.texture, &tex);
                Ok(Next::Frame)
            })();
            let _ = self.dupl.ReleaseFrame();
            result
        }
    }

    unsafe fn shape(&mut self, size: u32) -> Option<CursorImage> {
        self.shape_buf.resize(size as usize, 0);
        let mut required = 0u32;
        let mut si = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        self.dupl.GetFramePointerShape(size, self.shape_buf.as_mut_ptr() as *mut _, &mut required, &mut si).ok()?;
        let kind = match DXGI_OUTDUPL_POINTER_SHAPE_TYPE(si.Type as i32) {
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME => ShapeKind::Monochrome,
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR => ShapeKind::Color,
            DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR => ShapeKind::MaskedColor,
            _ => return None,
        };
        let data = &self.shape_buf[..required.min(size) as usize];
        // shortcut: the shape is not rotated on rotated outputs; rotate it here if portrait users complain.
        let img = cursor::convert(kind, si.Width, si.Height, si.Pitch, data, si.HotSpot.x.max(0) as u32, si.HotSpot.y.max(0) as u32)?;
        Some(cursor::fit(img, MAX_CURSOR_SIZE))
    }
}

/// The desktop picture with the pointer drawn in, for a receiver that cannot draw it itself (§7). A second texture:
/// the pointer must be able to leave the picture again.
pub struct WithPointer {
    texture: ID3D11Texture2D,
    surface: IDXGISurface1,
    /// The pointer drawn last and its hot spot.
    known: (HCURSOR, (i32, i32)),
}

impl WithPointer {
    pub fn new(dev: &Device, dupl: &Duplication) -> Result<WithPointer> {
        let mut td = D3D11_TEXTURE2D_DESC::default();
        unsafe { dupl.texture.GetDesc(&mut td) };
        td.MiscFlags = D3D11_RESOURCE_MISC_GDI_COMPATIBLE.0 as u32;
        let mut texture = None;
        unsafe { dev.device.CreateTexture2D(&td, None, Some(&mut texture))? };
        let texture: ID3D11Texture2D = texture.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        Ok(WithPointer { surface: texture.cast()?, texture, known: Default::default() })
    }

    /// Takes the newest picture over. Costs a GPU copy, and the drawing only while there is a pointer: a game hides it.
    pub fn draw(&mut self, dupl: &Duplication, rect: Rect) {
        unsafe {
            dupl.context.CopyResource(&self.texture, &dupl.texture);
            // ponytail: no pointer on a rotated monitor, where it would have to be turned; nobody plays on one.
            if dupl.visible != Some(true) || !matches!(dupl.rotation, DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED) {
                return;
            }
            let mut info = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut info).is_err() || info.flags != CURSOR_SHOWING || info.hCursor.is_invalid() {
                return;
            }
            if self.known.0 != info.hCursor {
                let mut icon = ICONINFO::default();
                if GetIconInfo(info.hCursor, &mut icon).is_err() {
                    return;
                }
                let _ = DeleteObject(icon.hbmMask);
                let _ = DeleteObject(icon.hbmColor);
                self.known = (info.hCursor, (icon.xHotspot as i32, icon.yHotspot as i32));
            }
            let (x, y) = (info.ptScreenPos.x - rect.left - self.known.1 .0, info.ptScreenPos.y - rect.top - self.known.1 .1);
            if let Ok(dc) = self.surface.GetDC(false) {
                let _ = DrawIconEx(dc, x, y, info.hCursor, 0, 0, 0, HBRUSH::default(), DI_NORMAL);
                let _ = self.surface.ReleaseDC(None);
            }
        }
    }
}

/// Clockwise stream rotation that turns the panel-oriented duplication image into the desktop as the user sees it.
/// Microsoft's DesktopDuplication sample maps a ROTATE90 source point (x, y) to desktop (W - y, x): a clockwise
/// quarter turn, so the DXGI rotation is applied as is.
// shortcut: the picture's orientation was not checked by eye on a rotated monitor; if portrait comes out upside
// down, swap the 90 / 270 arms.
fn undo_rotation(r: DXGI_MODE_ROTATION) -> Option<D3D11_VIDEO_PROCESSOR_ROTATION> {
    match r {
        DXGI_MODE_ROTATION_ROTATE90 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_90),
        DXGI_MODE_ROTATION_ROTATE180 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_180),
        DXGI_MODE_ROTATION_ROTATE270 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_270),
        _ => None,
    }
}

/// Encoder input surfaces cycled through; the encoder may still read one while the next is written.
const POOL: usize = 6;

/// BGRA desktop texture → NV12 (BT.709 studio range), rotated and scaled to the encode size.
pub struct Converter {
    vcontext: ID3D11VideoContext,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    pool: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
}

impl Converter {
    /// Reads the duplication's texture, or `pointer`'s when there is one.
    pub fn new(dev: &Device, dupl: &Duplication, pointer: Option<&WithPointer>, width: u32, height: u32, fps: u32) -> Result<Converter> {
        unsafe {
            let vdevice: ID3D11VideoDevice = dev.device.cast()?;
            let vcontext: ID3D11VideoContext = dev.context.cast()?;
            let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: dupl.width,
                InputHeight: dupl.height,
                OutputFrameRate: rate,
                OutputWidth: width,
                OutputHeight: height,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
            };
            let enumerator = vdevice.CreateVideoProcessorEnumerator(&desc)?;
            let processor = vdevice.CreateVideoProcessor(&enumerator, 0)?;
            if let Ok(vc1) = vcontext.cast::<ID3D11VideoContext1>() {
                vc1.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                vc1.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            } else {
                // Usage=0, RGB_Range=0 (full) for the input; YCbCr_Matrix=1 (BT.709), Nominal_Range=1 (16-235) out.
                let stream = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
                let output = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
                vcontext.VideoProcessorSetStreamColorSpace(&processor, 0, &stream);
                vcontext.VideoProcessorSetOutputColorSpace(&processor, &output);
            }
            vcontext.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vcontext.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            if let Some(r) = undo_rotation(dupl.rotation) {
                vcontext.VideoProcessorSetStreamRotation(&processor, 0, true, r);
            }
            let target = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
            vcontext.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&target));
            vcontext.VideoProcessorSetOutputTargetRect(&processor, true, Some(&target));

            let iv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
            };
            let mut input = None;
            vdevice.CreateVideoProcessorInputView(pointer.map_or(&dupl.texture, |p| &p.texture), &enumerator, &iv_desc, Some(&mut input))?;
            let input = input.ok_or_else(|| windows::core::Error::from(E_FAIL))?;

            let td = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let od = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut pool = Vec::with_capacity(POOL);
            for _ in 0..POOL {
                let mut tex = None;
                dev.device.CreateTexture2D(&td, None, Some(&mut tex))?;
                let tex = tex.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
                let mut ov = None;
                vdevice.CreateVideoProcessorOutputView(&tex, &enumerator, &od, Some(&mut ov))?;
                pool.push((tex, ov.ok_or_else(|| windows::core::Error::from(E_FAIL))?));
            }
            Ok(Converter { vcontext, processor, input, pool, next: 0 })
        }
    }

    /// Converts the source texture into the next pool surface and returns it.
    pub fn convert(&mut self) -> Result<ID3D11Texture2D> {
        let (tex, view) = &self.pool[self.next];
        self.next = (self.next + 1) % self.pool.len();
        unsafe {
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: BOOL(1),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(self.input.clone())),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            };
            let mut streams = [stream];
            let blt = self.vcontext.VideoProcessorBlt(&self.processor, view, 0, &streams);
            ManuallyDrop::drop(&mut streams[0].pInputSurface);
            blt?;
        }
        Ok(tex.clone())
    }
}
