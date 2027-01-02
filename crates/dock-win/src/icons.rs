//! High-DPI premultiplied BGRA icon extraction for `.exe`, `.lnk`, Store/Packaged AUMIDs,
//! Shell places (Downloads / Recycle Bin empty & full), running HWNDs, and `HICON`s.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;

use dock_core::model::{IconSource, Place};
use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHQUERYRBINFO, SHQueryRecycleBinW,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW, GetIconInfo, HICON, ICON_BIG,
    ICON_SMALL2, ICONINFO, PrivateExtractIconsW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETICON,
};
use windows::core::PCWSTR;

use crate::to_wide;

/// Premultiplied BGRA bitmap ready for Direct2D `CreateBitmap`.
#[derive(Clone, Debug)]
pub struct IconBitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Extracts top-down premultiplied BGRA pixels from an `HBITMAP`.
fn hbitmap_to_bgra(hbmp: HBITMAP) -> Option<IconBitmap> {
    if hbmp.0.is_null() {
        return None;
    }
    // SAFETY: `bm` is a local `BITMAP` and its true size is passed. `bgra` holds `w * h * 4` bytes,
    // which is exactly `h` lines of 32-bit pixels, and a 32-bit `BI_RGB` bitmap has no color table
    // that could overrun `bmi`. `hdc` is created here and deleted once.
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(
            HGDIOBJ(hbmp.0),
            size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast::<c_void>()),
        ) == 0
        {
            return None;
        }
        let w = bm.bmWidth.max(0) as u32;
        let h = bm.bmHeight.unsigned_abs();
        if w == 0 || h == 0 || w > 1024 || h > 1024 {
            return None;
        }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        let hdc = CreateCompatibleDC(None);
        if hdc.0.is_null() {
            return None;
        }
        let lines = GetDIBits(
            hdc,
            hbmp,
            0,
            h,
            Some(bgra.as_mut_ptr().cast::<c_void>()),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);
        if lines == 0 {
            return None;
        }
        fixup_and_premultiply(&mut bgra);
        Some(IconBitmap {
            width: w,
            height: h,
            bgra,
        })
    }
}

/// Converts straight-alpha BGRA to premultiplied BGRA, fixing legacy 32-bpp icons that leave alpha = 0.
fn fixup_and_premultiply(bgra: &mut [u8]) {
    let any_alpha = bgra.chunks_exact(4).any(|p| p[3] != 0);
    if !any_alpha {
        for p in bgra.chunks_exact_mut(4) {
            if p[0] != 0 || p[1] != 0 || p[2] != 0 {
                p[3] = 255;
            }
        }
        return;
    }
    for p in bgra.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a == 0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
        } else if a < 255 {
            p[0] = ((p[0] as u32 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u32 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u32 * a + 127) / 255) as u8;
        }
    }
}

/// Extracts premultiplied BGRA pixels from an `HICON` without destroying the caller's `HICON`.
pub fn hicon_to_bgra(hicon: HICON) -> Option<IconBitmap> {
    if hicon.0.is_null() {
        return None;
    }
    // SAFETY: `GetIconInfo` fails for an invalid `hicon`. On success it gives a new mask bitmap
    // and, for a color icon, a new color bitmap. This function owns them and deletes each one once
    // after its last use.
    unsafe {
        let mut info = ICONINFO::default();
        if GetIconInfo(hicon, &mut info).is_err() {
            return None;
        }
        let color_bmp = info.hbmColor;
        let mask_bmp = info.hbmMask;

        let result = if !color_bmp.0.is_null() {
            let mut img = hbitmap_to_bgra(color_bmp);
            // If legacy icon had zero alpha across color bitmap, apply transparency from mask bitmap.
            if let Some(ref mut bmp) = img
                && !mask_bmp.0.is_null()
                && bmp.bgra.chunks_exact(4).all(|p| p[3] == 0)
                && let Some(mask) = hbitmap_to_bgra(mask_bmp)
                && mask.width == bmp.width
                && mask.height == bmp.height
            {
                for (px, mp) in bmp.bgra.chunks_exact_mut(4).zip(mask.bgra.chunks_exact(4)) {
                    px[3] = if mp[0] == 0 { 255 } else { 0 };
                    if px[3] == 0 {
                        px[0] = 0;
                        px[1] = 0;
                        px[2] = 0;
                    }
                }
            }
            img
        } else {
            None
        };

        if !color_bmp.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(color_bmp.0));
        }
        if !mask_bmp.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        }
        result
    }
}

fn extract_via_shell_item(parsing_name: &str, size_px: i32) -> Option<IconBitmap> {
    // SAFETY: `wide` is NUL-terminated and outlives the parse call. `GetImage` gives a new bitmap
    // that this function owns and deletes once, after `hbitmap_to_bgra` copied its pixels.
    unsafe {
        let wide = to_wide(parsing_name);
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let hbmp = factory
            .GetImage(
                SIZE {
                    cx: size_px,
                    cy: size_px,
                },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let res = hbitmap_to_bgra(hbmp);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        res
    }
}

fn extract_from_resource(file: &Path, index: i32, size_px: u32) -> Option<IconBitmap> {
    let wide = to_wide(&file.to_string_lossy());
    if wide.len() > 260 {
        return None;
    }
    let mut fixed = [0u16; 260];
    fixed[..wide.len()].copy_from_slice(&wide);
    let mut hicon = HICON::default();
    let mut icon_id = 0u32;
    // SAFETY: `fixed` is NUL-terminated, because `wide` ends with NUL and fits in it. The icon
    // slice has one element, so Windows writes one `HICON` and one ID into the two locals.
    let count = unsafe {
        PrivateExtractIconsW(
            &fixed,
            index,
            size_px as i32,
            size_px as i32,
            Some(std::slice::from_mut(&mut hicon)),
            Some(&mut icon_id as *mut u32),
            0,
        )
    };
    if count > 0 && !hicon.0.is_null() {
        let bmp = hicon_to_bgra(hicon);
        // SAFETY: `PrivateExtractIconsW` created `hicon` for this function, and the pixels are
        // already copied. Nothing else holds the handle.
        unsafe {
            let _ = DestroyIcon(hicon);
        }
        bmp
    } else {
        None
    }
}

fn extract_from_window(hwnd_val: isize) -> Option<IconBitmap> {
    let hwnd = HWND(hwnd_val as *mut c_void);
    // SAFETY: `hwnd` is passed by value and checked by Windows. `res` is a local that is written
    // only before `SendMessageTimeoutW` returns. The icons belong to the window or
    // its class, and `hicon_to_bgra` checks and copies them without destroying them.
    unsafe {
        for kind in [ICON_BIG, ICON_SMALL2] {
            let mut res = 0usize;
            if SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(kind as usize),
                LPARAM(96),
                SMTO_ABORTIFHUNG,
                120,
                Some(&mut res),
            )
            .0 != 0
                && res != 0
                && let Some(bmp) = hicon_to_bgra(HICON(res as *mut c_void))
            {
                return Some(bmp);
            }
        }
        for idx in [GCLP_HICON, GCLP_HICONSM] {
            let h = GetClassLongPtrW(hwnd, idx);
            if h != 0
                && let Some(bmp) = hicon_to_bgra(HICON(h as *mut c_void))
            {
                return Some(bmp);
            }
        }
    }
    None
}

/// Checks whether the Windows Recycle Bin currently contains at least one item.
pub fn is_recycle_bin_full() -> bool {
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: The null root path selects all drives, and `info` is a live local with its true
    // `cbSize`.
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info).is_ok() && info.i64NumItems > 0 }
}

/// Extracts an icon bitmap for an `IconSource` at `size_px` (typically 128).
pub fn extract_icon(source: &IconSource, size_px: u32) -> Option<IconBitmap> {
    match source {
        IconSource::File(p) => extract_via_shell_item(&p.to_string_lossy(), size_px as i32)
            .or_else(|| extract_from_resource(p, 0, size_px)),
        IconSource::Resource { file, index } => extract_from_resource(file, *index, size_px)
            .or_else(|| extract_via_shell_item(&file.to_string_lossy(), size_px as i32)),
        IconSource::Packaged(aumid) => {
            extract_via_shell_item(&format!("shell:AppsFolder\\{aumid}"), size_px as i32)
        }
        IconSource::Shell(name) => extract_via_shell_item(name, size_px as i32),
        IconSource::Window(hwnd) => extract_from_window(*hwnd),
    }
}

/// Resolves the best `IconSource` for a dock `Place` given cached Recycle Bin fullness.
pub fn place_icon_source_with_bin(place: Place, recycle_bin_full: bool) -> IconSource {
    match place {
        Place::Downloads => {
            if let Some(p) = dirs_downloads() {
                IconSource::File(p)
            } else {
                IconSource::Shell("shell:Downloads".into())
            }
        }
        Place::RecycleBin => {
            // Shell imageres.dll icons: -55 = empty bin, -54 = full bin on Windows 11.
            if let Some(sys) = crate::system_file("imageres.dll").filter(|p| p.is_file()) {
                IconSource::Resource {
                    file: sys,
                    index: if recycle_bin_full { -54 } else { -55 },
                }
            } else {
                IconSource::Shell("shell:RecycleBinFolder".into())
            }
        }
    }
}

/// Resolves the best `IconSource` for a dock `Place` (queries Recycle Bin live).
pub fn place_icon_source(place: Place) -> IconSource {
    let full = matches!(place, Place::RecycleBin) && is_recycle_bin_full();
    place_icon_source_with_bin(place, full)
}

pub fn dirs_downloads() -> Option<std::path::PathBuf> {
    let profile = std::env::var_os("USERPROFILE")?;
    let p = std::path::PathBuf::from(profile).join("Downloads");
    p.is_dir().then_some(p)
}

/// Simple in-memory icon cache keyed by `IconSource`.
#[derive(Default)]
pub struct IconCache {
    entries: HashMap<IconSource, Option<IconBitmap>>,
}

impl IconCache {
    pub fn get_or_load(
        &mut self,
        primary: &IconSource,
        fallback: Option<&IconSource>,
    ) -> Option<&IconBitmap> {
        if !self.entries.contains_key(primary) {
            let loaded =
                extract_icon(primary, 128).or_else(|| fallback.and_then(|f| extract_icon(f, 128)));
            self.entries.insert(primary.clone(), loaded);
        }
        self.entries.get(primary).and_then(|o| o.as_ref())
    }

    pub fn get(&self, primary: &IconSource) -> Option<&IconBitmap> {
        self.entries.get(primary).and_then(|o| o.as_ref())
    }

    pub fn invalidate(&mut self, source: &IconSource) {
        self.entries.remove(source);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}
