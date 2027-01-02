//! Imports the user's pinned Windows 11 taskbar apps (shortcuts + Store/packaged apps)
//! in the exact Taskband order, read-only.

use std::path::{Path, PathBuf};

use dock_core::config::{PinnedEntry, PinnedKind};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink};
use windows::core::{GUID, Interface, PCWSTR, w};

use crate::{from_wide_slice, to_wide};

// PKEY_AppUserModel_ID = {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5
const PKEY_APPUSERMODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c_2855_9f79_4b39_a8d0_e1d4_2de1_d5f3),
    pid: 5,
};

fn read_taskband_favorites() -> Vec<u8> {
    let mut size = 0u32;
    // SAFETY: The first call gets only the size. `buf` then has exactly `size` bytes, and if the
    // value grew since then the second call fails and does not overrun it. Both strings are static.
    unsafe {
        let read = |data, size: &mut u32| {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband"),
                w!("Favorites"),
                RRF_RT_REG_BINARY,
                None,
                data,
                Some(size),
            )
            .is_ok()
        };
        if !read(None, &mut size) {
            return Vec::new();
        }
        let mut buf = vec![0u8; size as usize];
        if !read(Some(buf.as_mut_ptr().cast()), &mut size) {
            return Vec::new();
        }
        buf.truncate(size as usize);
        buf
    }
}

fn utf16_runs(bytes: &[u8]) -> Vec<String> {
    let is_text = |u: &u16| *u >= 0x20 && !(0xD800..0xE000).contains(u) && *u < 0xFFFE;
    let mut runs = Vec::new();
    for align in 0..2 {
        let units: Vec<u16> = bytes
            .get(align..)
            .unwrap_or_default()
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        runs.extend(
            units
                .split(|u| !is_text(u))
                .filter(|run| run.len() >= 4)
                .map(String::from_utf16_lossy),
        );
    }
    runs
}

fn parse_taskband_records(mut blob: &[u8]) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    while let Some((&[0, a, b, c, d], rest)) = blob.split_first_chunk()
        && let Some((record, rest)) =
            rest.split_at_checked(u32::from_le_bytes([a, b, c, d]) as usize)
    {
        out.push(utf16_runs(record));
        blob = rest;
    }
    out
}

fn find_aumid(text: &str) -> Option<String> {
    let (head, tail) = text.split_once('!')?;
    let (head, publisher) = head.rsplit_once('_')?;
    let package = head
        .rsplit(|c: char| !(c.is_ascii_alphanumeric() || ".-".contains(c)))
        .next()?;
    let app = tail
        .split(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c)))
        .next()?;
    let valid = !package.is_empty()
        && !app.is_empty()
        && publisher.len() == 13
        && publisher
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    valid.then(|| format!("{package}_{publisher}!{app}"))
}

fn expand_env_vars(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some((before, after)) = rest.split_once('%') {
        out += before;
        if let Some((name, tail)) = after.split_once('%')
            && let Ok(value) = std::env::var(name)
        {
            out += &value;
            rest = tail;
        } else {
            out.push('%');
            rest = after;
        }
    }
    out + rest
}

fn pin(id: String, name: &str, kind: PinnedKind) -> PinnedEntry {
    PinnedEntry {
        id,
        name: name.into(),
        kind,
        exe: None,
        aumid: None,
        icon_path: None,
        icon_index: 0,
    }
}

fn file_pin_name(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default();
    stem.to_string_lossy().into_owned()
}

fn read_link(path: &Path, pin: &mut PinnedEntry) -> windows::core::Result<()> {
    let wide = to_wide(&path.to_string_lossy());
    let mut buf = [0u16; 1024];
    // SAFETY: `link` and its casts are live COM references. `wide` is NUL-terminated and outlives
    // `Load`. `buf` is passed as a slice with its length, and the null find data pointer is
    // optional.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?
            .Load(PCWSTR(wide.as_ptr()), STGM_READ)?;
        if link
            .GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .is_ok()
        {
            pin.exe = Some(expand_env_vars(&from_wide_slice(&buf)).to_ascii_lowercase())
                .filter(|target| !target.is_empty());
        }
        let mut icon_index = 0;
        if link.GetIconLocation(&mut buf, &mut icon_index).is_ok() {
            let icon = expand_env_vars(&from_wide_slice(&buf));
            if !icon.starts_with(r"\\") && Path::new(&icon).exists() {
                (pin.icon_path, pin.icon_index) = (Some(icon), icon_index);
            }
        }
        pin.aumid = link
            .cast::<IPropertyStore>()
            .and_then(|store| store.GetValue(&PKEY_APPUSERMODEL_ID))
            .map(|id| id.to_string())
            .ok()
            .filter(|id| !id.is_empty());
    }
    Ok(())
}

fn lnk_pin(path: &Path) -> PinnedEntry {
    let text = path.to_string_lossy();
    let mut pin = pin(
        format!("lnk:{}", text.to_ascii_lowercase()),
        &file_pin_name(path),
        PinnedKind::Link { path: text.into() },
    );
    if let Err(error) = read_link(path, &mut pin) {
        log::warn!("Could not read shortcut {}: {error}", path.display());
    }
    pin
}

fn exe_pin(id: String, name: &str, exe: &Path) -> PinnedEntry {
    let path = exe.to_string_lossy();
    PinnedEntry {
        exe: Some(path.to_ascii_lowercase()),
        ..pin(
            id,
            name,
            PinnedKind::Exe {
                path: path.into(),
                args: String::new(),
            },
        )
    }
}

fn packaged_pin(aumid: String) -> PinnedEntry {
    let package = aumid.split_once('_').map_or(&*aumid, |(name, _)| name);
    let name = package
        .rsplit_once('.')
        .map_or(package, |(_, name)| name)
        .trim_start_matches("Windows");
    PinnedEntry {
        aumid: Some(aumid.clone()),
        ..pin(
            format!("pkg:{}", aumid.to_ascii_lowercase()),
            if name.is_empty() { &aumid } else { name },
            PinnedKind::Packaged {
                aumid: aumid.clone(),
            },
        )
    }
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(extension))
}

fn sorted_taskbar_lnks() -> Vec<PathBuf> {
    let entries = std::env::var_os("APPDATA").and_then(|appdata| {
        let folder = r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar";
        std::fs::read_dir(Path::new(&appdata).join(folder)).ok()
    });
    let mut lnk_files: Vec<PathBuf> = entries
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| has_extension(path, "lnk"))
        .collect();
    lnk_files.sort();
    lnk_files
}

fn best_lnk_match(lnk_files: &[PathBuf], texts: &[String]) -> Option<usize> {
    let is_named = |path: &Path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let name = name.to_ascii_lowercase();
        texts
            .iter()
            .any(|text| text.to_ascii_lowercase().ends_with(&name))
    };
    (0..lnk_files.len())
        .rev()
        .filter(|&i| is_named(&lnk_files[i]))
        .max_by_key(|&i| lnk_files[i].as_os_str().len())
}

fn working_lnk_pin(path: &Path) -> Option<PinnedEntry> {
    Some(lnk_pin(path)).filter(|pin| {
        pin.aumid.is_some() || pin.exe.as_ref().is_some_and(|exe| Path::new(exe).exists())
    })
}

/// Imports the current Windows 11 taskbar pins (shortcuts + Store apps) in Taskband order.
pub fn import_windows_taskbar_pins() -> Vec<PinnedEntry> {
    let mut lnk_files = sorted_taskbar_lnks();
    let mut out: Vec<PinnedEntry> = Vec::new();

    // Match Taskband order first.
    for texts in parse_taskband_records(&read_taskband_favorites()) {
        if let Some(idx) = best_lnk_match(&lnk_files, &texts) {
            out.extend(working_lnk_pin(&lnk_files.remove(idx)));
        } else if let Some(aumid) = texts.iter().find_map(|text| find_aumid(text))
            && !out.iter().any(|pin| {
                pin.aumid
                    .as_ref()
                    .is_some_and(|known| known.eq_ignore_ascii_case(&aumid))
            })
        {
            // A Store/packaged app pinned by AUMID alone.
            out.push(packaged_pin(aumid));
        }
    }

    // Append any remaining shortcuts not referenced in Taskband.
    out.extend(lnk_files.iter().filter_map(|path| working_lnk_pin(path)));

    // Fallback default pins if the taskbar had none (e.g., fresh Windows account).
    if out.is_empty() {
        let defaults = [
            ("explorer", "File Explorer", crate::explorer_path()),
            ("notepad", "Notepad", crate::system_file("notepad.exe")),
        ];
        for (id, name, exe) in defaults {
            if let Some(exe) = exe.filter(|exe| exe.is_file()) {
                out.push(exe_pin(format!("default:{id}"), name, &exe));
            }
        }
    }
    out
}

/// Helper to pin a dropped `.exe` or `.lnk` file directly onto the dock.
pub fn pinned_entry_from_file(path: &Path) -> Option<PinnedEntry> {
    if !path.exists() {
        None
    } else if has_extension(path, "lnk") {
        Some(lnk_pin(path))
    } else if has_extension(path, "exe") {
        let id = format!("exe:{}", path.to_string_lossy().to_ascii_lowercase());
        Some(exe_pin(id, &file_pin_name(path), path))
    } else {
        None
    }
}
