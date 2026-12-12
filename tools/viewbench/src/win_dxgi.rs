use std::mem::size_of;
use std::ptr;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput,
    IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

use crate::core::{Rect, overlaps_any};

pub struct DesktopDuplicator {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output1: IDXGIOutput1,
    dupl: IDXGIOutputDuplication,
    /// Desktop coordinates of this output in physical screen space.
    output_rect: Rect,
    staging: Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT)>,
    move_buf: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    dirty_buf: Vec<RECT>,
}

/// RAII guard for a frame acquired from IDXGIOutputDuplication. Automatically releases the frame
/// when dropped.
pub struct AcquiredFrame<'a> {
    dupl: &'a mut DesktopDuplicator,
    desktop_tex: ID3D11Texture2D,
    last_present_time: i64,
    dirty_rects: Vec<Rect>,
    move_dst_rects: Vec<Rect>,
    has_metadata: bool,
}

impl<'a> AcquiredFrame<'a> {
    /// QPC timestamp of the last DWM present included in this frame (0 if mouse-only update).
    pub fn last_present_time(&self) -> i64 {
        self.last_present_time
    }

    pub fn is_desktop_present(&self) -> bool {
        self.last_present_time > 0
    }

    pub fn output_rect(&self) -> Rect {
        self.dupl.output_rect
    }

    /// True if any dirty rect or move destination rect intersects `screen_rect`.
    /// If DWM presented without rect metadata (e.g. initial full-desktop frame), returns true
    /// as long as `screen_rect` intersects this monitor output.
    pub fn overlaps_screen_rect(&self, screen_rect: Rect) -> bool {
        if !screen_rect.intersects(&self.dupl.output_rect) {
            return false;
        }
        if !self.has_metadata {
            return true;
        }
        let local = screen_rect.translate(-self.dupl.output_rect.left, -self.dupl.output_rect.top);
        overlaps_any(local, &self.dirty_rects, &self.move_dst_rects)
    }

    /// Copy only the small `patch_screen_rect` (clipped to this output) via a staging texture
    /// into a tightly packed BGRA8 buffer (`w * h * 4` bytes).
    pub fn read_patch_screen_rect(&mut self, patch_screen_rect: Rect) -> Result<Vec<u8>, String> {
        let clipped = patch_screen_rect
            .intersection(&self.dupl.output_rect)
            .ok_or("patch rect outside monitor output")?;
        let local = clipped.translate(-self.dupl.output_rect.left, -self.dupl.output_rect.top);
        let w = local.width() as u32;
        let h = local.height() as u32;
        if w == 0 || h == 0 {
            return Err("empty patch rect".into());
        }

        let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            self.desktop_tex.GetDesc(&mut tex_desc);
        }
        let fmt = if tex_desc.Format.0 == 0 {
            DXGI_FORMAT_B8G8R8A8_UNORM
        } else {
            tex_desc.Format
        };

        let staging = self.dupl.ensure_staging(w, h, fmt)?;

        let src_box = D3D11_BOX {
            left: local.left as u32,
            top: local.top as u32,
            front: 0,
            right: local.right as u32,
            bottom: local.bottom as u32,
            back: 1,
        };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.dupl
                .context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &self.desktop_tex, 0, Some(&src_box));
            self.dupl
                .context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map staging texture failed: {e}"))?;
        }

        let row_bytes = (w as usize) * 4;
        let pitch = mapped.RowPitch as usize;
        if pitch < row_bytes {
            unsafe {
                self.dupl.context.Unmap(&staging, 0);
            }
            return Err(format!("unexpected staging row pitch {pitch} < {row_bytes}"));
        }
        let mut out = vec![0u8; row_bytes * (h as usize)];
        unsafe {
            let src_base = mapped.pData as *const u8;
            for y in 0..(h as usize) {
                ptr::copy_nonoverlapping(
                    src_base.add(y * pitch),
                    out.as_mut_ptr().add(y * row_bytes),
                    row_bytes,
                );
            }
            self.dupl.context.Unmap(&staging, 0);
        }

        Ok(out)
    }
}

impl Drop for AcquiredFrame<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.dupl.dupl.ReleaseFrame();
        }
    }
}

impl DesktopDuplicator {
    /// Initialize DXGI Desktop Duplication on the monitor output containing `point` (or the
    /// first attached desktop output if `point` is not inside any output).
    pub fn new_for_point(point: (i32, i32)) -> Result<Self, String> {
        let factory: IDXGIFactory1 = unsafe {
            CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1 failed: {e}"))?
        };

        let mut chosen: Option<(IDXGIAdapter1, IDXGIOutput, Rect)> = None;
        let mut fallback: Option<(IDXGIAdapter1, IDXGIOutput, Rect)> = None;

        let mut adapter_idx = 0u32;
        loop {
            let adapter = match unsafe { factory.EnumAdapters1(adapter_idx) } {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(format!("EnumAdapters1({adapter_idx}) failed: {e}")),
            };
            adapter_idx += 1;

            let mut out_idx = 0u32;
            loop {
                let output = match unsafe { adapter.EnumOutputs(out_idx) } {
                    Ok(o) => o,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(_) => break,
                };
                out_idx += 1;

                let desc = match unsafe { output.GetDesc() } {
                    Ok(d) => d,
                    Err(_) => continue,
                };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let r = Rect::new(
                    desc.DesktopCoordinates.left,
                    desc.DesktopCoordinates.top,
                    desc.DesktopCoordinates.right,
                    desc.DesktopCoordinates.bottom,
                );
                if r.is_empty() {
                    continue;
                }
                if r.contains_point(point.0, point.1) {
                    chosen = Some((adapter.clone(), output, r));
                    break;
                }
                if fallback.is_none() {
                    fallback = Some((adapter.clone(), output, r));
                }
            }
            if chosen.is_some() {
                break;
            }
        }

        let (adapter, output, output_rect) = chosen
            .or(fallback)
            .ok_or("no attached desktop monitor found via DXGI")?;

        let feature_levels = [D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice failed: {e}"))?;
        }
        let device = device.ok_or("D3D11CreateDevice returned null device")?;
        let context = context.ok_or("D3D11CreateDevice returned null context")?;

        let output1: IDXGIOutput1 = output
            .cast()
            .map_err(|e| format!("IDXGIOutput1 cast failed: {e}"))?;
        let dupl = unsafe {
            output1.DuplicateOutput(&device).map_err(|e| {
                format!(
                    "DuplicateOutput failed ({e}); ensure local interactive desktop (not RDP/UAC) and matching GPU"
                )
            })?
        };

        Ok(Self {
            device,
            context,
            output1,
            dupl,
            output_rect,
            staging: None,
            move_buf: Vec::new(),
            dirty_buf: Vec::new(),
        })
    }

    pub fn output_rect(&self) -> Rect {
        self.output_rect
    }

    fn recreate_duplication(&mut self) -> Result<(), String> {
        self.dupl = unsafe {
            self.output1
                .DuplicateOutput(&self.device)
                .map_err(|e| format!("DuplicateOutput recreate failed: {e}"))?
        };
        Ok(())
    }

    fn ensure_staging(&mut self, w: u32, h: u32, fmt: DXGI_FORMAT) -> Result<ID3D11Texture2D, String> {
        if let Some((tex, sw, sh, sfmt)) = &self.staging
            && *sw == w
            && *sh == h
            && *sfmt == fmt
        {
            return Ok(tex.clone());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .map_err(|e| format!("CreateTexture2D staging failed: {e}"))?;
        }
        let tex = tex.ok_or("CreateTexture2D returned null")?;
        self.staging = Some((tex.clone(), w, h, fmt));
        Ok(tex)
    }

    /// Acquire the next desktop frame, waiting up to `timeout_ms`.
    /// Returns `Ok(None)` on `DXGI_ERROR_WAIT_TIMEOUT`.
    /// Automatically recovers once from `DXGI_ERROR_ACCESS_LOST`.
    pub fn acquire_next(&mut self, timeout_ms: u32) -> Result<Option<AcquiredFrame<'_>>, String> {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;

        for attempt in 0..2 {
            let res = unsafe {
                self.dupl
                    .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource)
            };
            match res {
                Ok(()) => break,
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST && attempt == 0 => {
                    self.recreate_duplication()?;
                    continue;
                }
                Err(e) => return Err(format!("AcquireNextFrame failed: {e}")),
            }
        }

        let Some(res) = resource else {
            unsafe {
                let _ = self.dupl.ReleaseFrame();
            }
            return Err("AcquireNextFrame succeeded with null resource".into());
        };

        let desktop_tex: ID3D11Texture2D = match res.cast() {
            Ok(t) => t,
            Err(e) => {
                unsafe {
                    let _ = self.dupl.ReleaseFrame();
                }
                return Err(format!("IDXGIResource -> ID3D11Texture2D cast failed: {e}"));
            }
        };

        let mut dirty_rects = Vec::new();
        let mut move_dst_rects = Vec::new();
        let mut has_metadata = false;

        if frame_info.LastPresentTime > 0 && frame_info.TotalMetadataBufferSize > 0 {
            let total = frame_info.TotalMetadataBufferSize as usize;

            let move_cap = total / size_of::<DXGI_OUTDUPL_MOVE_RECT>() + 1;
            self.move_buf.resize(move_cap, DXGI_OUTDUPL_MOVE_RECT::default());
            let mut move_bytes = 0u32;
            let move_ok = unsafe {
                self.dupl
                    .GetFrameMoveRects(
                        (self.move_buf.len() * size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32,
                        self.move_buf.as_mut_ptr(),
                        &mut move_bytes,
                    )
                    .is_ok()
            };
            if move_ok {
                let count = (move_bytes as usize) / size_of::<DXGI_OUTDUPL_MOVE_RECT>();
                for m in &self.move_buf[..count] {
                    let r = m.DestinationRect;
                    move_dst_rects.push(Rect::new(r.left, r.top, r.right, r.bottom));
                }
            }

            let dirty_cap = total / size_of::<RECT>() + 1;
            self.dirty_buf.resize(dirty_cap, RECT::default());
            let mut dirty_bytes = 0u32;
            let dirty_ok = unsafe {
                self.dupl
                    .GetFrameDirtyRects(
                        (self.dirty_buf.len() * size_of::<RECT>()) as u32,
                        self.dirty_buf.as_mut_ptr(),
                        &mut dirty_bytes,
                    )
                    .is_ok()
            };
            if dirty_ok {
                let count = (dirty_bytes as usize) / size_of::<RECT>();
                for r in &self.dirty_buf[..count] {
                    dirty_rects.push(Rect::new(r.left, r.top, r.right, r.bottom));
                }
            }

            if move_ok && dirty_ok && (!dirty_rects.is_empty() || !move_dst_rects.is_empty()) {
                has_metadata = true;
            }
        }

        Ok(Some(AcquiredFrame {
            dupl: self,
            desktop_tex,
            last_present_time: frame_info.LastPresentTime,
            dirty_rects,
            move_dst_rects,
            has_metadata,
        }))
    }

    /// Drain queued frames without blocking (up to 16 frames).
    pub fn drain(&mut self) {
        for _ in 0..16 {
            match self.acquire_next(0) {
                Ok(Some(_frame)) => {}
                _ => break,
            }
        }
    }
}
