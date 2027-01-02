//! Read the shell's per-app Jump List on the menu's STA. Windows exposes no
//! public reader for tasks or pins. Keep the version-specific COM layouts
//! private and fall back to the ordinary dock menu when unavailable.
//! ABI references: Open-Shell JumpLists.cpp and System Informer appresolverp.h.

use crate::{from_wide_slice, to_wide};
use dock_core::model::{DockApp, LaunchTarget};
use std::ffi::c_void;
use std::ptr::null_mut;
use windows::Win32::Foundation::{HWND, PROPERTYKEY};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, CMF_DEFAULTONLY, CMINVOKECOMMANDINFO, DestinationList, IContextMenu,
    IShellItem, IShellLinkW, SHCreateItemFromParsingName, SHLoadIndirectString,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetMenuDefaultItem, SW_SHOWNORMAL,
};
use windows_core::{
    GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCSTR, PCWSTR, PWSTR, Result, interface, w,
};

const RESOLVER: GUID = GUID::from_u128(0x660b90c8_73a9_4b58_8cae_355b7f55341b);
const AUTOMATIC: GUID = GUID::from_u128(0xf0ae1542_f497_484b_a175_a20db09144ba);
const TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9),
    pid: 2,
};

#[interface("de25675a-72de-44b4-9373-05170450c140")]
unsafe trait IResolver: IUnknown {
    fn shortcut(&self, item: *mut c_void, id: *mut PWSTR) -> HRESULT;
    fn unused_shortcut_object(&self) -> HRESULT;
    fn window(&self, hwnd: HWND, id: *mut PWSTR, a: *mut i32, b: *mut i32, c: *mut i32) -> HRESULT;
}

#[interface("e9c5ef8d-fd41-4f72-ba87-eb03bad5817c")]
unsafe trait IAutomatic: IUnknown {
    fn initialize(&self, id: PCWSTR, link: PCWSTR, extra: PCWSTR) -> HRESULT;
    fn unused_has_list(&self) -> HRESULT;
    fn list(
        &self,
        kind: u32,
        limit: u32,
        flags: u32,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT;
}

#[repr(C)]
#[derive(Default)]
struct Category {
    kind: u32,
    // Union of a task-allocated category name and a known category number.
    value: PWSTR,
    count: u32,
    reserved: [u32; 10],
}

#[interface("507101cd-f6ad-46c8-8e20-eeb9e6bac47f")]
unsafe trait ICustom: IUnknown {
    fn unused_minimum(&self) -> HRESULT;
    fn set_id(&self, id: PCWSTR) -> HRESULT;
    fn unused_slots(&self) -> HRESULT;
    fn count(&self, count: *mut u32) -> HRESULT;
    fn category(&self, index: u32, flags: u32, category: *mut Category) -> HRESULT;
    fn unused_delete(&self) -> HRESULT;
    fn items(&self, index: u32, iid: *const GUID, out: *mut *mut c_void) -> HRESULT;
}

// Only for strings returned with COM task allocator ownership.
unsafe fn take_string(value: PWSTR) -> Option<String> {
    if value.is_null() {
        return None;
    }
    // SAFETY: The contract of this function gives it ownership of a NUL-terminated string from the
    // COM task allocator. The text is copied before the one `CoTaskMemFree`, and `value` is not
    // used after that.
    unsafe {
        let text = value.to_string().ok();
        CoTaskMemFree(Some(value.0.cast()));
        text.filter(|s| !s.is_empty())
    }
}

fn app_id(app: &DockApp) -> Option<String> {
    if let Some(id) = &app.aumid {
        return Some(id.clone());
    }
    if let Some(LaunchTarget::Packaged(id)) = &app.launch {
        return Some(id.clone());
    }
    // SAFETY: The resolver vtable follows the ABI references at the top of the file. Each
    // successful call stores a new task-allocated string in `id`, and `take_string` frees it once.
    // `wide` and `item` outlive the calls that borrow them.
    unsafe {
        let resolver: IResolver = CoCreateInstance(&RESOLVER, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut id = PWSTR::null();
        if let Some(win) = app.windows.first()
            && resolver
                .window(
                    HWND(win.hwnd as _),
                    &mut id,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
                .is_ok()
            && let Some(name) = take_string(id)
        {
            return Some(name);
        }
        let path = match &app.launch {
            Some(LaunchTarget::Link(path)) => path.to_str()?,
            _ => app.exe.as_deref()?,
        };
        let wide = to_wide(path);
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        resolver.shortcut(item.as_raw(), &mut id).ok().ok()?;
        take_string(id)
    }
}

pub struct Entry {
    pub group: String,
    pub label: String,
    object: IUnknown,
}

impl Entry {
    // Invoke the shell object's default verb so task arguments, working
    // directory and elevation flags stay on the original shell link.
    fn default_command(&self) -> Result<(IContextMenu, u32)> {
        // SAFETY: `menu` is created here and destroyed once, after the last call that uses it. The
        // `windows` crate wrappers hold references to all COM objects for the calls.
        unsafe {
            let context: IContextMenu = self.object.cast().or_else(|_| {
                self.object
                    .cast::<IShellItem>()?
                    .BindToHandler(None, &BHID_SFUIObject)
            })?;
            let menu = CreatePopupMenu()?;
            let result = context.QueryContextMenu(menu, 0, 1, 0x7fff, CMF_DEFAULTONLY);
            let id = GetMenuDefaultItem(menu, 0, Default::default());
            let _ = DestroyMenu(menu);
            result.ok()?;
            if !(1..=0x7fff).contains(&id) {
                return Err(windows_core::Error::from_hresult(
                    windows::Win32::Foundation::E_FAIL,
                ));
            }
            Ok((context, id - 1))
        }
    }

    pub fn invoke(&self, hwnd: HWND) -> Result<()> {
        let (context, offset) = self.default_command()?;
        // SAFETY: The structure has its true `cbSize` and lives for the synchronous call. `offset`
        // is below 0x7fff, so `lpVerb` is a command offset and not a string pointer, and `context`
        // is the menu that issued it.
        unsafe {
            context.InvokeCommand(&CMINVOKECOMMANDINFO {
                cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                hwnd,
                lpVerb: PCSTR(offset as usize as _),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            })
        }
    }
}

fn label(object: &IUnknown) -> Option<String> {
    // SAFETY: `GetDisplayName` returns a task-allocated string, which `take_string` frees once.
    // `wide` is NUL-terminated and outlives the load call, and `buf` is passed as a slice with its
    // length.
    unsafe {
        if let Ok(item) = object.cast::<IShellItem>() {
            return take_string(item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?);
        }
        let title = object
            .cast::<IPropertyStore>()
            .ok()?
            .GetValue(&TITLE)
            .ok()?
            .to_string();
        if title.is_empty() {
            return None;
        }
        let mut buf = [0u16; 512];
        let wide = to_wide(&title);
        if SHLoadIndirectString(PCWSTR(wide.as_ptr()), &mut buf, None).is_ok() {
            return Some(from_wide_slice(&buf));
        }
        Some(title)
    }
}

// Compare targets and arguments, never just the display name. Excel, for
// example, publishes the same workbook in both Pinned and Recent.
fn destination(object: &IUnknown) -> Option<(String, String)> {
    // SAFETY: `GetDisplayName` returns a task-allocated string, which `take_string` frees once.
    // `path` and `args` are passed as slices with their lengths, and the null find data pointer is
    // optional.
    unsafe {
        if let Ok(item) = object.cast::<IShellItem>() {
            return Some((
                take_string(item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok()?)?
                    .to_lowercase(),
                String::new(),
            ));
        }
        let link = object.cast::<IShellLinkW>().ok()?;
        let mut path = vec![0; 32768];
        let mut args = vec![0; 32768];
        link.GetPath(&mut path, null_mut(), 0).ok()?;
        link.GetArguments(&mut args).ok()?;
        let path = from_wide_slice(&path);
        (!path.is_empty()).then(|| (path.to_lowercase(), from_wide_slice(&args)))
    }
}

fn append(entries: &mut Vec<Entry>, group: &str, fetch: impl FnOnce(*mut *mut c_void) -> HRESULT) {
    let mut raw = null_mut();
    if fetch(&mut raw).is_err() || raw.is_null() {
        return;
    }
    // SAFETY: All callers ask for `IObjectArray::IID`, so after a success the non-null `raw` is an
    // `IObjectArray` with one reference that we own. `from_raw` takes that reference once.
    unsafe {
        let array = IObjectArray::from_raw(raw);
        for i in 0..array.GetCount().unwrap_or(0).min(12) {
            if let Ok(object) = array.GetAt::<IUnknown>(i)
                && let Some(label) = label(&object)
            {
                entries.push(Entry {
                    group: group.into(),
                    label,
                    object,
                });
            }
        }
    }
}

fn show_recent() -> bool {
    let mut enabled = 1u32;
    let mut size = 4;
    // SAFETY: `enabled` is 4 bytes and `size` says 4, so Windows cannot write past it.
    // `RRF_RT_REG_DWORD` refuses other value types, and both strings are static.
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"),
            w!("Start_TrackDocs"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut enabled).cast()),
            Some(&mut size),
        );
    }
    enabled != 0
}

pub fn entries(app: &DockApp) -> Vec<Entry> {
    app_id(app).map(|id| read(&id)).unwrap_or_default()
}

// Some Windows PowerShell installations still point the admin task at
// a removed Start menu shortcut. Repair only this in-memory link, retaining
// the original elevation flag and using the system executable directly.
fn resolve_powershell_task(entry: &Entry) {
    use windows::Win32::UI::Shell::{IShellLinkDataList, SLDF_RUNAS_USER};
    // SAFETY: All calls go through COM interfaces that `entry.object` itself returned. `wide` is
    // NUL-terminated and outlives `SetPath`, which copies the string.
    unsafe {
        let Ok(link) = entry.object.cast::<IShellLinkW>() else {
            return;
        };
        let Ok(flags) = link
            .cast::<IShellLinkDataList>()
            .and_then(|data| data.GetFlags())
        else {
            return;
        };
        if flags & SLDF_RUNAS_USER.0 as u32 == 0 {
            return;
        }
        let Some((path, args)) = destination(&entry.object) else {
            return;
        };
        if !args.is_empty()
            || !path.ends_with(r"\windows powershell\windows powershell 5.1.lnk")
            || std::path::Path::new(&path).exists()
        {
            return;
        }
        if let Some(exe) = crate::system_file(r"WindowsPowerShell\v1.0\powershell.exe")
            && exe.is_file()
        {
            let wide = to_wide(&exe.to_string_lossy());
            let _ = link.SetPath(PCWSTR(wide.as_ptr()));
        }
    }
}

fn read(id: &str) -> Vec<Entry> {
    let powershell = id.eq_ignore_ascii_case(
        r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe",
    );
    let wide = to_wide(id);
    let id = PCWSTR(wide.as_ptr());
    let mut entries = Vec::new();
    // SAFETY: `id` points into `wide`, which lives until the function returns. The two private
    // vtables and `Category` follow the ABI references at the top of the file. `take_string` runs
    // only for kind 0, where the category holds a task-allocated name.
    unsafe {
        let auto = CoCreateInstance::<_, IAutomatic>(&AUTOMATIC, None, CLSCTX_INPROC_SERVER)
            .ok()
            .filter(|a| a.initialize(id, PCWSTR::null(), PCWSTR::null()).is_ok());
        let recent = show_recent();
        let automatic = |entries: &mut Vec<Entry>, kind| {
            if let Some(a) = &auto
                && (kind == 0 || recent)
            {
                let group = ["Pinned", "Recent", "Frequent"][kind as usize];
                append(entries, group, |out| {
                    a.list(kind, 12, 1, &IObjectArray::IID, out)
                });
            }
        };
        automatic(&mut entries, 0);
        let pinned: Vec<_> = entries
            .iter()
            .filter_map(|e| destination(&e.object))
            .collect();
        let pin_count = entries.len();
        let mut tasks = None;
        let mut has_documents = false;
        let mut count = 0;
        if let Ok(custom) =
            CoCreateInstance::<_, ICustom>(&DestinationList, None, CLSCTX_INPROC_SERVER)
            && custom.set_id(id).is_ok()
            && custom.count(&mut count).is_ok()
        {
            for i in 0..count.min(16) {
                let mut cat = Category::default();
                if custom.category(i, 1, &mut cat).is_err() {
                    continue;
                }
                has_documents |= matches!(cat.kind, 0 | 1);
                match cat.kind {
                    0 => {
                        if let Some(name) = take_string(cat.value)
                            && recent
                        {
                            append(&mut entries, &name, |out| {
                                custom.items(i, &IObjectArray::IID, out)
                            });
                        }
                    }
                    1 => match cat.value.0 as usize {
                        1 => automatic(&mut entries, 2),
                        2 => automatic(&mut entries, 1),
                        _ => {}
                    },
                    2 => tasks = Some((custom.clone(), i)),
                    _ => {}
                }
            }
        }
        // Some apps (Directory Opus) register only a Tasks category and
        // leave recent destinations to the automatic list.
        if !has_documents {
            automatic(&mut entries, 1);
        }
        if !pinned.is_empty() {
            let mut index = 0;
            entries.retain(|e| {
                index += 1;
                index <= pin_count
                    || !destination(&e.object).is_some_and(|key| pinned.contains(&key))
            });
        }
        entries.truncate(pin_count.max(10));
        if let Some((custom, i)) = tasks {
            let start = entries.len();
            append(&mut entries, "Tasks", |out| {
                custom.items(i, &IObjectArray::IID, out)
            });
            if powershell {
                entries[start..].iter().for_each(resolve_powershell_task);
            }
        }
    }
    entries
}

#[test]
#[ignore = "requires taskbar pins with existing Windows Jump Lists"]
fn inspect_lists() {
    use dock_core::model::{DockItem, merge_items};
    let _com = crate::initialize_com().unwrap();
    let pins = crate::pins::import_windows_taskbar_pins();
    let mut found = false;
    for item in merge_items(&pins, &[], 0, false) {
        let DockItem::App(app) = item else { continue };
        if !["Excel", "Directory Opus", "Windows PowerShell"].contains(&app.name.as_str()) {
            continue;
        }
        let items = entries(&app);
        found = true;
        assert!(!items.is_empty());
        for group in ["Pinned", "Recent", "Tasks"] {
            let rows: Vec<_> = items.iter().filter(|e| e.group == group).collect();
            let commands = rows.iter().filter(|e| e.default_command().is_ok()).count();
            assert_eq!(commands, rows.len(), "{} {group}", app.name);
            println!("{} {group}: {commands}/{} commands", app.name, rows.len());
        }
    }
    assert!(found);
}
