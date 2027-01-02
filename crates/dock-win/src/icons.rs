//! High-DPI premultiplied BGRA icon extraction for `.exe`, `.lnk`, Store/Packaged AUMIDs,
//! Shell places (Downloads / Recycle Bin empty & full), running HWNDs, and `HICON`s.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;

use dock_core::model::{IconSource, Place};
use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    GetDIBits, GetObjectW, HBITMAP,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHQUERYRBINFO, SHQueryRecycleBinW,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GCLP_HICON, GCLP_HICONSM, GetClassLongPtrW, GetIconInfo, HICON, ICON_BIG, ICON_SMALL2,
    ICONINFO, PrivateExtractIconsW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETICON,
};
use windows::core::{Owned, PCWSTR};

use crate::to_wide;

const ICON_PX: i32 = 128;

/// Premultiplied BGRA bitmap ready for Direct2D `CreateBitmap`.
#[derive(Clone, Debug)]
pub struct IconBitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Reads the top-down BGRA pixels of an `HBITMAP` as they are.
fn read_pixels(bitmap: HBITMAP) -> Option<IconBitmap> {
    // SAFETY: `bm` is a local `BITMAP` and its true size is passed. `bgra` holds `w * h * 4` bytes,
    // which is exactly `h` lines of 32-bit pixels, and a 32-bit `BI_RGB` bitmap has no color table
    // that could overrun `bmi`. `hdc` is created here and deleted once.
    unsafe {
        let mut bm = BITMAP::default();
        GetObjectW(
            bitmap.into(),
            size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast::<c_void>()),
        );
        let (width, height) = (bm.bmWidth, bm.bmHeight);
        if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) {
            return None;
        }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let (width, height) = (width as u32, height as u32);
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        let hdc = CreateCompatibleDC(None);
        let lines = GetDIBits(
            hdc,
            bitmap,
            0,
            height,
            Some(bgra.as_mut_ptr().cast::<c_void>()),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);
        (lines != 0).then_some(IconBitmap {
            width,
            height,
            bgra,
        })
    }
}

fn has_alpha(image: &IconBitmap) -> bool {
    image.bgra.chunks_exact(4).any(|p| p[3] != 0)
}

fn premultiplied(mut image: IconBitmap) -> IconBitmap {
    for p in image.bgra.chunks_exact_mut(4) {
        let alpha = u32::from(p[3]);
        for color in &mut p[..3] {
            *color = ((u32::from(*color) * alpha + 127) / 255) as u8;
        }
    }
    image
}

/// Extracts premultiplied BGRA pixels from an `HICON` without destroying the caller's `HICON`.
pub fn hicon_to_bgra(icon: HICON) -> Option<IconBitmap> {
    let mut info = ICONINFO::default();
    // SAFETY: `GetIconInfo` fails for an invalid `icon`. On success it gives a new mask bitmap and,
    // for a color icon, a new color bitmap. Each one gets one owner, which deletes it.
    let (color, mask) = unsafe {
        GetIconInfo(icon, &mut info).ok()?;
        (Owned::new(info.hbmColor), Owned::new(info.hbmMask))
    };
    let mut image = read_pixels(*color)?;
    // If legacy icon had zero alpha across color bitmap, apply transparency from mask bitmap.
    if !has_alpha(&image) {
        let mask = read_pixels(*mask)?;
        for (p, m) in image
            .bgra
            .chunks_exact_mut(4)
            .zip(mask.bgra.chunks_exact(4))
        {
            p[3] = if m[0] == 0 { 255 } else { 0 };
        }
    }
    Some(premultiplied(image))
}

fn opaque_if_no_alpha(mut image: IconBitmap) -> IconBitmap {
    if !has_alpha(&image) {
        for p in image.bgra.chunks_exact_mut(4) {
            p[3] = if p[..3] == [0; 3] { 0 } else { 255 };
        }
    }
    image
}

fn shell_item_pixels(parsing_name: &str) -> Option<IconBitmap> {
    let wide = to_wide(parsing_name);
    let size = SIZE {
        cx: ICON_PX,
        cy: ICON_PX,
    };
    // SAFETY: `wide` is NUL-terminated and outlives the parse call. `GetImage` gives a new bitmap
    // that gets one owner, which deletes it.
    let bitmap = unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        Owned::new(
            factory
                .GetImage(size, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)
                .ok()?,
        )
    };
    read_pixels(*bitmap)
}

fn extract_via_shell_item(parsing_name: &str) -> Option<IconBitmap> {
    shell_item_pixels(parsing_name)
        .map(opaque_if_no_alpha)
        .map(premultiplied)
}

fn extract_from_resource(file: &Path, index: i32) -> Option<IconBitmap> {
    let wide = to_wide(&file.to_string_lossy());
    let mut name = [0u16; 260];
    name.get_mut(..wide.len())?.copy_from_slice(&wide);
    let mut icon = HICON::default();
    // SAFETY: `name` is NUL-terminated, because `wide` ends with NUL and fits in it. The icon slice
    // has one element, so Windows writes one `HICON`. The new icon gets one owner, which destroys
    // it.
    let icon = unsafe {
        let icons = Some(std::slice::from_mut(&mut icon));
        PrivateExtractIconsW(&name, index, ICON_PX, ICON_PX, icons, None, 0);
        Owned::new(icon)
    };
    hicon_to_bgra(*icon)
}

fn extract_from_window(hwnd_val: isize) -> Option<IconBitmap> {
    let hwnd = HWND(hwnd_val as *mut c_void);
    let window_icon = |kind: u32| {
        let mut icon = 0usize;
        // SAFETY: `hwnd` is passed by value and checked by Windows. `icon` is a local that is
        // written only before `SendMessageTimeoutW` returns.
        unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(kind as usize),
                LPARAM(96),
                SMTO_ABORTIFHUNG,
                120,
                Some(&mut icon),
            );
        }
        hicon_to_bgra(HICON(icon as *mut c_void))
    };
    // SAFETY: `hwnd` is passed by value and checked by Windows, and the result is a plain value.
    let class_icon = |index| hicon_to_bgra(HICON(unsafe { GetClassLongPtrW(hwnd, index) } as _));
    window_icon(ICON_BIG)
        .or_else(|| window_icon(ICON_SMALL2))
        .or_else(|| class_icon(GCLP_HICON))
        .or_else(|| class_icon(GCLP_HICONSM))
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

fn extract_icon(source: &IconSource) -> Option<IconBitmap> {
    match source {
        IconSource::File(path) => shell_item_pixels(&path.to_string_lossy())
            .filter(has_alpha)
            .map(premultiplied)
            .or_else(|| extract_from_resource(path, 0))
            .or_else(|| extract_via_shell_item(&path.to_string_lossy())),
        IconSource::Resource { file, index } => extract_from_resource(file, *index)
            .or_else(|| extract_via_shell_item(&file.to_string_lossy())),
        IconSource::Packaged(aumid) => {
            extract_via_shell_item(&format!("shell:AppsFolder\\{aumid}"))
        }
        IconSource::Shell(name) => extract_via_shell_item(name),
        IconSource::Window(hwnd) => extract_from_window(*hwnd),
    }
}

/// Resolves the best `IconSource` for a dock `Place` given cached Recycle Bin fullness.
pub fn place_icon_source(place: Place, recycle_bin_full: bool) -> IconSource {
    match (place, crate::system_file("imageres.dll")) {
        (Place::Downloads, _) => IconSource::Shell("shell:Downloads".into()),
        // Shell imageres.dll icons: -55 = empty bin, -54 = full bin on Windows 11.
        (Place::RecycleBin, Some(file)) => IconSource::Resource {
            file,
            index: if recycle_bin_full { -54 } else { -55 },
        },
        (Place::RecycleBin, None) => IconSource::Shell("shell:RecycleBinFolder".into()),
    }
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
        self.entries
            .entry(primary.clone())
            .or_insert_with(|| extract_icon(primary).or_else(|| extract_icon(fallback?)))
            .as_ref()
    }

    pub fn get(&self, primary: &IconSource) -> Option<&IconBitmap> {
        self.entries.get(primary)?.as_ref()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[test]
fn icon_without_alpha_keeps_its_black_pixels() {
    use windows::Win32::UI::WindowsAndMessaging::CreateIcon;

    let mut mask = [0u8; 16 * 16 / 8];
    mask[0] = 0b1000_0000;
    let mut colors = [0u8; 16 * 16 * 4];
    colors[4..8].copy_from_slice(&[0, 0, 255, 0]);
    // SAFETY: `mask` and `colors` hold 16 x 16 pixels at 1 and 32 bits. The new icon gets one
    // owner, which destroys it.
    let icon = unsafe {
        let icon = CreateIcon(None, 16, 16, 1, 32, mask.as_ptr(), colors.as_ptr());
        windows::core::Owned::new(icon.unwrap())
    };
    let image = hicon_to_bgra(*icon).unwrap();
    assert_eq!(image.bgra[..12], [0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 255]);
}
