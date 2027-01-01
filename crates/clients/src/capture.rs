//! Capturing scaled live previews and focusing NosTale client windows (`TNosTaleMainF`) for CCTV.

use std::{
    collections::HashMap,
    ffi::c_void,
    ptr,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, COLORONCOLOR, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HALFTONE, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
            SetBrushOrgEx, SetStretchBltMode, StretchBlt,
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        UI::WindowsAndMessaging::{
            BringWindowToTop, EnumWindows, GetClassNameW, GetClientRect, GetWindowThreadProcessId, IsIconic, SW_RESTORE,
            SetForegroundWindow, ShowWindow,
        },
    },
    core::BOOL,
};

const WINDOW_CLASS: &str = "TNosTaleMainF";
const PW_CLIENTONLY: u32 = 1;
const PW_RENDERFULLCONTENT: u32 = 2;
const SURFACE_IDLE_TTL: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowPreviewStatus {
    Ok,
    Minimized,
    NotFound,
}

#[derive(Debug, Clone)]
pub struct WindowPreview {
    pub status: WindowPreviewStatus,
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}

/// Uncompressed top-down 32bpp RGBA frame for low-latency live CCTV streaming.
#[derive(Debug, Clone)]
pub struct RawWindowFrame {
    pub status: WindowPreviewStatus,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Encodes a [`RawWindowFrame`] into an 8-byte little-endian header + raw RGBA payload for
/// zero-base64 binary IPC into a `<canvas>` (`ImageData`).
pub fn encode_frame_packet(frame: &RawWindowFrame) -> Vec<u8> {
    let status = match frame.status {
        WindowPreviewStatus::Ok => 0u8,
        WindowPreviewStatus::Minimized => 1u8,
        WindowPreviewStatus::NotFound => 2u8,
    };
    let w = u16::try_from(frame.width).unwrap_or(0).to_le_bytes();
    let h = u16::try_from(frame.height).unwrap_or(0).to_le_bytes();
    let mut out = Vec::with_capacity(8 + frame.rgba.len());
    out.extend_from_slice(&[status, 0, w[0], w[1], h[0], h[1], 0, 0]);
    out.extend_from_slice(&frame.rgba);
    out
}

struct CachedSurface {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    full_dc: HDC,
    full_bmp: HBITMAP,
    prev_full: HGDIOBJ,
    small_dc: HDC,
    small_dib: HBITMAP,
    prev_small: HGDIOBJ,
    small_bits: *mut u8,
    last_used: Instant,
}

// SAFETY: `CachedSurface` is exclusively stored inside a process-wide `Mutex` and never accessed concurrently.
unsafe impl Send for CachedSurface {}

impl Drop for CachedSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.small_dc.is_invalid() {
                let _ = SelectObject(self.small_dc, self.prev_small);
                let _ = DeleteDC(self.small_dc);
            }
            if !self.small_dib.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.small_dib.0));
            }
            if !self.full_dc.is_invalid() {
                let _ = SelectObject(self.full_dc, self.prev_full);
                let _ = DeleteDC(self.full_dc);
            }
            if !self.full_bmp.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.full_bmp.0));
            }
        }
    }
}

impl CachedSurface {
    fn create(win_dc: HDC, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Result<Self> {
        let full_dc = unsafe { CreateCompatibleDC(Some(win_dc)) };
        let full_bmp = unsafe { CreateCompatibleBitmap(win_dc, src_w as i32, src_h as i32) };
        if full_dc.is_invalid() || full_bmp.is_invalid() {
            unsafe {
                if !full_dc.is_invalid() {
                    let _ = DeleteDC(full_dc);
                }
                if !full_bmp.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(full_bmp.0));
                }
            }
            anyhow::bail!("failed to allocate cached full capture surface");
        }
        let prev_full = unsafe { SelectObject(full_dc, HGDIOBJ(full_bmp.0)) };

        let small_dc = unsafe { CreateCompatibleDC(Some(win_dc)) };
        if small_dc.is_invalid() {
            unsafe {
                let _ = SelectObject(full_dc, prev_full);
                let _ = DeleteDC(full_dc);
                let _ = DeleteObject(HGDIOBJ(full_bmp.0));
            }
            anyhow::bail!("failed to allocate cached scaled DC");
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: dst_w as i32,
                biHeight: -(dst_h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = ptr::null_mut();
        let small_dib =
            unsafe { CreateDIBSection(Some(small_dc), &bmi, DIB_RGB_COLORS, &raw mut bits, None, 0) }.context("CreateDIBSection failed")?;
        if small_dib.is_invalid() || bits.is_null() {
            unsafe {
                let _ = DeleteDC(small_dc);
                let _ = SelectObject(full_dc, prev_full);
                let _ = DeleteDC(full_dc);
                let _ = DeleteObject(HGDIOBJ(full_bmp.0));
            }
            anyhow::bail!("CreateDIBSection returned null pixel pointer");
        }
        let prev_small = unsafe { SelectObject(small_dc, HGDIOBJ(small_dib.0)) };
        unsafe {
            let _ = SetStretchBltMode(small_dc, COLORONCOLOR);
        }

        Ok(Self {
            src_w,
            src_h,
            dst_w,
            dst_h,
            full_dc,
            full_bmp,
            prev_full,
            small_dc,
            small_dib,
            prev_small,
            small_bits: bits.cast::<u8>(),
            last_used: Instant::now(),
        })
    }
}

fn capture_cache() -> &'static Mutex<HashMap<u32, CachedSurface>> {
    static CACHE: OnceLock<Mutex<HashMap<u32, CachedSurface>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Captures a scaled top-down 32bpp RGBA frame of the game client's window using reusable
/// GDI DIBSection surfaces (zero PNG/Base64 overhead) for smooth 20-30 FPS live CCTV.
pub fn capture_window_rgba(pid: u32, max_width: u32) -> Result<RawWindowFrame> {
    let Some(hwnd) = find_game_window(pid) else {
        if let Ok(mut cache) = capture_cache().lock() {
            cache.remove(&pid);
        }
        return Ok(RawWindowFrame { status: WindowPreviewStatus::NotFound, width: 0, height: 0, rgba: Vec::new() });
    };

    if unsafe { IsIconic(hwnd) }.as_bool() {
        return Ok(RawWindowFrame { status: WindowPreviewStatus::Minimized, width: 0, height: 0, rgba: Vec::new() });
    }

    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect) }.context("GetClientRect failed")?;
    let src_w = (rect.right - rect.left).max(0) as u32;
    let src_h = (rect.bottom - rect.top).max(0) as u32;
    if src_w == 0 || src_h == 0 {
        return Ok(RawWindowFrame { status: WindowPreviewStatus::Minimized, width: 0, height: 0, rgba: Vec::new() });
    }

    let target_max_w = max_width.clamp(160, 960);
    let (dst_w, dst_h) = if src_w > target_max_w {
        let h = ((u64::from(src_h) * u64::from(target_max_w)) / u64::from(src_w)).max(1) as u32;
        (target_max_w, h)
    } else {
        (src_w, src_h)
    };

    let win_dc = DcGuard { hwnd, dc: unsafe { GetDC(Some(hwnd)) } };
    if win_dc.dc.is_invalid() {
        anyhow::bail!("GetDC returned null");
    }

    let mut cache = capture_cache().lock().unwrap();
    let now = Instant::now();
    cache.retain(|&k, v| k == pid || now.duration_since(v.last_used) < SURFACE_IDLE_TTL);

    let needs_new = cache.get(&pid).is_none_or(|s| s.src_w != src_w || s.src_h != src_h || s.dst_w != dst_w || s.dst_h != dst_h);
    if needs_new {
        cache.remove(&pid);
        let surface = CachedSurface::create(win_dc.dc, src_w, src_h, dst_w, dst_h)?;
        cache.insert(pid, surface);
    }

    let surface = cache.get_mut(&pid).expect("surface just inserted");
    surface.last_used = now;

    let printed = unsafe { PrintWindow(hwnd, surface.full_dc, PRINT_WINDOW_FLAGS(PW_CLIENTONLY | PW_RENDERFULLCONTENT)) }.as_bool()
        || unsafe { PrintWindow(hwnd, surface.full_dc, PRINT_WINDOW_FLAGS(PW_CLIENTONLY)) }.as_bool();
    if !printed {
        let _ = unsafe { BitBlt(surface.full_dc, 0, 0, src_w as i32, src_h as i32, Some(win_dc.dc), 0, 0, SRCCOPY) };
    }

    unsafe {
        let _ = StretchBlt(
            surface.small_dc,
            0,
            0,
            dst_w as i32,
            dst_h as i32,
            Some(surface.full_dc),
            0,
            0,
            src_w as i32,
            src_h as i32,
            SRCCOPY,
        );
    }

    let byte_len = (dst_w as usize) * (dst_h as usize) * 4;
    // SAFETY: `small_bits` points to a valid `dst_w * dst_h * 4` byte top-down 32bpp DIB owned by `surface`.
    let bgra = unsafe { std::slice::from_raw_parts(surface.small_bits, byte_len) };
    let mut rgba = vec![0u8; byte_len];
    for (src, dst) in bgra.as_chunks::<4>().0.iter().zip(rgba.as_chunks_mut::<4>().0.iter_mut()) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }

    Ok(RawWindowFrame { status: WindowPreviewStatus::Ok, width: dst_w, height: dst_h, rgba })
}

struct FindContext {
    target_pid: u32,
    found: Option<HWND>,
}

unsafe extern "system" fn find_visit(window: HWND, context: LPARAM) -> BOOL {
    // SAFETY: `context` points to a valid `FindContext` on the caller's stack.
    let ctx = unsafe { &mut *(context.0 as *mut FindContext) };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if pid != ctx.target_pid {
        return true.into();
    }
    let mut class = [0u16; 64];
    let len = unsafe { GetClassNameW(window, &mut class) }.max(0) as usize;
    if String::from_utf16_lossy(&class[..len]) == WINDOW_CLASS {
        ctx.found = Some(window);
        return false.into();
    }
    true.into()
}

fn find_game_window(pid: u32) -> Option<HWND> {
    let mut ctx = FindContext { target_pid: pid, found: None };
    // EnumWindows returns Err when the callback stops early after finding our window.
    let _ = unsafe { EnumWindows(Some(find_visit), LPARAM(&raw mut ctx as isize)) };
    ctx.found
}

/// Restores (if minimized) and brings the game window of `pid` to the foreground.
pub fn focus_window(pid: u32) -> Result<bool> {
    let Some(hwnd) = find_game_window(pid) else {
        return Ok(false);
    };
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(true)
}

struct DcGuard {
    hwnd: HWND,
    dc: HDC,
}

impl Drop for DcGuard {
    fn drop(&mut self) {
        if !self.dc.is_invalid() {
            unsafe {
                let _ = ReleaseDC(Some(self.hwnd), self.dc);
            }
        }
    }
}

struct MemDcGuard(HDC);

impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct BitmapGuard(HBITMAP);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

/// Captures a scaled PNG preview of the game client's window.
/// Returns `Minimized` when the window is iconic (Windows does not render iconic surfaces).
pub fn capture_window_png(pid: u32, max_width: u32) -> Result<WindowPreview> {
    let Some(hwnd) = find_game_window(pid) else {
        return Ok(WindowPreview { status: WindowPreviewStatus::NotFound, width: 0, height: 0, png: Vec::new() });
    };

    if unsafe { IsIconic(hwnd) }.as_bool() {
        return Ok(WindowPreview { status: WindowPreviewStatus::Minimized, width: 0, height: 0, png: Vec::new() });
    }

    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect) }.context("GetClientRect failed")?;
    let src_w = (rect.right - rect.left).max(0) as u32;
    let src_h = (rect.bottom - rect.top).max(0) as u32;
    if src_w == 0 || src_h == 0 {
        return Ok(WindowPreview { status: WindowPreviewStatus::Minimized, width: 0, height: 0, png: Vec::new() });
    }

    let target_max_w = max_width.clamp(160, 960);
    let (dst_w, dst_h) = if src_w > target_max_w {
        let h = ((u64::from(src_h) * u64::from(target_max_w)) / u64::from(src_w)).max(1) as u32;
        (target_max_w, h)
    } else {
        (src_w, src_h)
    };

    let win_dc = DcGuard { hwnd, dc: unsafe { GetDC(Some(hwnd)) } };
    if win_dc.dc.is_invalid() {
        anyhow::bail!("GetDC returned null");
    }

    // 1. Capture full client surface into an offscreen bitmap.
    let full_dc = MemDcGuard(unsafe { CreateCompatibleDC(Some(win_dc.dc)) });
    let full_bmp = BitmapGuard(unsafe { CreateCompatibleBitmap(win_dc.dc, src_w as i32, src_h as i32) });
    if full_dc.0.is_invalid() || full_bmp.0.is_invalid() {
        anyhow::bail!("failed to allocate capture surface");
    }
    let prev_full = unsafe { SelectObject(full_dc.0, HGDIOBJ(full_bmp.0.0)) };

    let printed = unsafe { PrintWindow(hwnd, full_dc.0, PRINT_WINDOW_FLAGS(PW_CLIENTONLY | PW_RENDERFULLCONTENT)) }.as_bool()
        || unsafe { PrintWindow(hwnd, full_dc.0, PRINT_WINDOW_FLAGS(PW_CLIENTONLY)) }.as_bool();
    if !printed {
        let _ = unsafe { BitBlt(full_dc.0, 0, 0, src_w as i32, src_h as i32, Some(win_dc.dc), 0, 0, SRCCOPY) };
    }

    // 2. Scale down into a compact preview bitmap.
    let small_dc = MemDcGuard(unsafe { CreateCompatibleDC(Some(win_dc.dc)) });
    let small_bmp = BitmapGuard(unsafe { CreateCompatibleBitmap(win_dc.dc, dst_w as i32, dst_h as i32) });
    if small_dc.0.is_invalid() || small_bmp.0.is_invalid() {
        unsafe {
            let _ = SelectObject(full_dc.0, prev_full);
        }
        anyhow::bail!("failed to allocate scaled preview surface");
    }
    let prev_small = unsafe { SelectObject(small_dc.0, HGDIOBJ(small_bmp.0.0)) };

    unsafe {
        let _ = SetStretchBltMode(small_dc.0, HALFTONE);
        let _ = SetBrushOrgEx(small_dc.0, 0, 0, None);
        let _ = StretchBlt(small_dc.0, 0, 0, dst_w as i32, dst_h as i32, Some(full_dc.0), 0, 0, src_w as i32, src_h as i32, SRCCOPY);
    }

    // 3. Read top-down 32bpp BGRA pixels.
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: dst_w as i32,
            biHeight: -(dst_h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let pixel_count = (dst_w as usize) * (dst_h as usize);
    let mut bgra = vec![0u8; pixel_count * 4];
    let lines = unsafe { GetDIBits(small_dc.0, small_bmp.0, 0, dst_h, Some(bgra.as_mut_ptr().cast::<c_void>()), &mut bmi, DIB_RGB_COLORS) };

    unsafe {
        let _ = SelectObject(small_dc.0, prev_small);
        let _ = SelectObject(full_dc.0, prev_full);
    }

    if lines == 0 {
        anyhow::bail!("GetDIBits returned 0 scanlines");
    }

    // Convert BGRA -> RGB (smaller & faster to encode).
    let mut rgb = Vec::with_capacity(pixel_count * 3);
    for px in bgra.as_chunks::<4>().0 {
        rgb.push(px[2]);
        rgb.push(px[1]);
        rgb.push(px[0]);
    }

    let mut png_bytes = Vec::with_capacity(pixel_count / 2);
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, dst_w, dst_h);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_filter(png::Filter::NoFilter);
        let mut writer = encoder.write_header().context("PNG header write failed")?;
        writer.write_image_data(&rgb).context("PNG image encode failed")?;
    }

    Ok(WindowPreview { status: WindowPreviewStatus::Ok, width: dst_w, height: dst_h, png: png_bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_frame_packet_header_and_pixels() {
        let frame = RawWindowFrame { status: WindowPreviewStatus::Ok, width: 320, height: 200, rgba: vec![10, 20, 30, 255] };
        let packet = encode_frame_packet(&frame);
        assert_eq!(packet.len(), 12);
        assert_eq!(packet[0], 0);
        assert_eq!(u16::from_le_bytes([packet[2], packet[3]]), 320);
        assert_eq!(u16::from_le_bytes([packet[4], packet[5]]), 200);
        assert_eq!(&packet[8..], &[10, 20, 30, 255]);

        let min = encode_frame_packet(&RawWindowFrame { status: WindowPreviewStatus::Minimized, width: 0, height: 0, rgba: Vec::new() });
        assert_eq!(min[0], 1);
        assert_eq!(min.len(), 8);
    }
}
