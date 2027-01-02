//! Pure Windows `Shell_NotifyIcon` (`WM_COPYDATA`) wire protocol parser and click callback builder.
//!
//! Supports Windows 11's 32-bit-handle `TRAYNOTIFYDATAW` wire format (identical for 32-bit and
//! 64-bit senders) and constructs accurate v0/v3 and v4 callback messages when the user clicks a
//! notification-area tray icon on the dock.

/// `dwData` values sent with `WM_COPYDATA` to `Shell_TrayWnd`.
pub const DW_APPBAR: usize = 0;
pub const DW_NOTIFY_ICON: usize = 1;
pub const DW_ICON_RECT: usize = 3;

/// Magic signature at offset 0 of `TRAYNOTIFYDATAW`.
pub const NOTIFY_SIGNATURE: u32 = 0x3475_3423;

const NOTIFY_PACKET_SIZE: usize = 8 + 956;
/// Windows 11 can append 520 bytes without changing the inner cbSize.
pub const EXTENDED_NOTIFY_PACKET_SIZE: usize = NOTIFY_PACKET_SIZE + 520;

/// `Shell_NotifyIcon` message actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Nim {
    Add,
    Modify,
    Delete,
    SetFocus,
    SetVersion,
}

impl Nim {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Add),
            1 => Some(Self::Modify),
            2 => Some(Self::Delete),
            3 => Some(Self::SetFocus),
            4 => Some(Self::SetVersion),
            _ => None,
        }
    }
}

/// `NOTIFYICONDATAW.uFlags` bits.
pub mod nif {
    pub const MESSAGE: u32 = 0x01;
    pub const ICON: u32 = 0x02;
    pub const TIP: u32 = 0x04;
    pub const STATE: u32 = 0x08;
    pub const INFO: u32 = 0x10;
    pub const GUID: u32 = 0x20;
}

/// `NOTIFYICONDATAW.dwState` bits.
pub mod nis {
    pub const HIDDEN: u32 = 0x01;
}

/// Unique identity of a tray icon: either its 16-byte GUID (when `NIF_GUID` is set) or `(hwnd, uid)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrayKey {
    Guid([u8; 16]),
    HwndUid(isize, u32),
}

/// Parsed fields of a `Shell_NotifyIcon` wire packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifyIconPacket {
    pub action: Nim,
    pub hwnd: isize,
    pub uid: u32,
    pub flags: u32,
    pub callback_message: Option<u32>,
    pub hicon: Option<isize>,
    pub tip: Option<String>,
    pub hidden: Option<bool>,
    pub version: Option<u32>,
    pub guid: Option<[u8; 16]>,
}

impl NotifyIconPacket {
    pub fn key(&self) -> TrayKey {
        if let Some(g) = self.guid
            && g != [0u8; 16]
        {
            TrayKey::Guid(g)
        } else {
            TrayKey::HwndUid(self.hwnd, self.uid)
        }
    }
}

fn read_u32(data: &[u8], off: usize) -> Option<u32> {
    let slice = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_utf16_z(data: &[u8], off: usize, max_units: usize) -> Option<String> {
    let bytes = data.get(off..off + max_units * 2)?;
    let mut units = Vec::new();
    for chunk in bytes.chunks_exact(2) {
        let u = u16::from_le_bytes([chunk[0], chunk[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    Some(String::from_utf16_lossy(&units))
}

/// Parses a `WM_COPYDATA` payload (`dwData == DW_NOTIFY_ICON`) sent by `shell32.dll`.
pub fn parse_notify_icon(data: &[u8]) -> Option<NotifyIconPacket> {
    if read_u32(data, 0)? != NOTIFY_SIGNATURE {
        return None;
    }
    // The Windows 11 wire structure always uses 32-bit handles. Older callers
    // can specify their original 32/64-bit NOTIFYICONDATAW version in cbSize.
    let cb_size = read_u32(data, 8)?;
    let size = match cb_size {
        152 | 168 => 152,
        936 => 936,
        952 => 952,
        956 | 968 | 976 => 956,
        _ => return None,
    };
    if data.len() != NOTIFY_PACKET_SIZE
        && data.len() != 8 + size
        && !(data.len() == EXTENDED_NOTIFY_PACKET_SIZE && cb_size == 956)
    {
        return None;
    }
    let action = Nim::from_u32(read_u32(data, 4)?)?;
    // Payload starts at offset 8 with `NOTIFYICONDATAW` (32-bit handle fields, sign-extended).
    const BASE: usize = 8;
    let hwnd = read_u32(data, BASE + 0x004)? as i32 as isize;
    let uid = read_u32(data, BASE + 0x008)?;
    let flags = read_u32(data, BASE + 0x00C)?;
    if hwnd == 0 || flags & !0xff != 0 {
        return None;
    }
    let update = matches!(action, Nim::Add | Nim::Modify);
    if size == 152 && (flags & (nif::STATE | nif::INFO) != 0 || action == Nim::SetVersion) {
        return None;
    }

    let callback_message = if update && flags & nif::MESSAGE != 0 {
        let message = read_u32(data, BASE + 0x010)?;
        // Only app-defined and registered messages may be dispatched on clicks.
        if !(0x0400..=0xffff).contains(&message) {
            return None;
        }
        Some(message)
    } else {
        None
    };

    let hicon = if update && flags & nif::ICON != 0 {
        read_u32(data, BASE + 0x014)
            .map(|h| h as i32 as isize)
            .filter(|&h| h != 0)
    } else {
        None
    };

    let tip = if update && flags & nif::TIP != 0 {
        Some(read_utf16_z(
            data,
            BASE + 0x018,
            if size == 152 { 64 } else { 128 },
        )?)
    } else {
        None
    };

    let hidden = if update && flags & nif::STATE != 0 {
        let state = read_u32(data, BASE + 0x118);
        let mask = read_u32(data, BASE + 0x11C);
        match (state, mask) {
            (Some(s), Some(m)) if m & nis::HIDDEN != 0 => Some(s & nis::HIDDEN != 0),
            _ => None,
        }
    } else {
        None
    };

    let version = if action == Nim::SetVersion {
        Some(read_u32(data, BASE + 0x320).filter(|v| matches!(v, 0 | 3 | 4))?)
    } else {
        None
    };

    let guid = if flags & nif::GUID != 0 {
        let guid: [u8; 16] = data.get(BASE + 0x3A8..BASE + 0x3B8)?.try_into().ok()?;
        if size < 952 || guid == [0; 16] {
            return None;
        }
        Some(guid)
    } else {
        None
    };

    Some(NotifyIconPacket {
        action,
        hwnd,
        uid,
        flags,
        callback_message,
        hicon,
        tip,
        hidden,
        version,
        guid,
    })
}

/// Mouse action performed on a tray icon in our dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayClick {
    LeftClick,
    DoubleClick,
    RightClick,
    MiddleClick,
}

/// One callback `(wParam, lParam)` pair to deliver via `SendNotifyMessageW(owner_hwnd, callback_msg, w, l)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrayCallbackMsg {
    pub wparam: usize,
    pub lparam: isize,
}

/// Builds the exact callback sequence expected by tray icon owners (handles both legacy v0/v3 and v4).
pub fn build_click_callbacks(
    uid: u32,
    version: u32,
    click: TrayClick,
    cursor_x: i32,
    cursor_y: i32,
) -> Vec<TrayCallbackMsg> {
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONDOWN: u32 = 0x0204;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_MBUTTONDOWN: u32 = 0x0207;
    const WM_MBUTTONUP: u32 = 0x0208;
    const WM_CONTEXTMENU: u32 = 0x007B;
    const NIN_SELECT: u32 = 0x0400;

    let events: Vec<u32> = match click {
        TrayClick::LeftClick => {
            if version >= 3 {
                vec![WM_LBUTTONDOWN, WM_LBUTTONUP, NIN_SELECT]
            } else {
                vec![WM_LBUTTONDOWN, WM_LBUTTONUP]
            }
        }
        TrayClick::DoubleClick => {
            if version >= 3 {
                vec![WM_LBUTTONDBLCLK, WM_LBUTTONUP, NIN_SELECT]
            } else {
                vec![WM_LBUTTONDBLCLK, WM_LBUTTONUP]
            }
        }
        TrayClick::RightClick => {
            if version >= 3 {
                vec![WM_RBUTTONDOWN, WM_RBUTTONUP, WM_CONTEXTMENU]
            } else {
                vec![WM_RBUTTONDOWN, WM_RBUTTONUP]
            }
        }
        TrayClick::MiddleClick => vec![WM_MBUTTONDOWN, WM_MBUTTONUP],
    };

    let make_v4_wparam = || -> usize {
        let lo = (cursor_x as i16 as u16) as usize;
        let hi = (cursor_y as i16 as u16) as usize;
        lo | (hi << 16)
    };

    events
        .into_iter()
        .map(|ev| {
            if version >= 4 {
                TrayCallbackMsg {
                    wparam: make_v4_wparam(),
                    lparam: ((ev & 0xFFFF) | ((uid & 0xFFFF) << 16)) as i32 as isize,
                }
            } else {
                TrayCallbackMsg {
                    wparam: uid as usize,
                    lparam: ev as isize,
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_notify_icon_add_packet() {
        let mut buf = vec![0u8; 8 + 0x3BC];
        buf[0..4].copy_from_slice(&NOTIFY_SIGNATURE.to_le_bytes());
        buf[4..8].copy_from_slice(&0u32.to_le_bytes()); // NIM_ADD
        buf[8..12].copy_from_slice(&956u32.to_le_bytes());
        buf[8 + 0x004..8 + 0x008].copy_from_slice(&0x0001_0203u32.to_le_bytes()); // hwnd
        buf[8 + 0x008..8 + 0x00C].copy_from_slice(&7u32.to_le_bytes()); // uid
        let flags = nif::MESSAGE | nif::ICON | nif::TIP;
        buf[8 + 0x00C..8 + 0x010].copy_from_slice(&flags.to_le_bytes());
        buf[8 + 0x010..8 + 0x014].copy_from_slice(&0x8001u32.to_le_bytes()); // callback
        buf[8 + 0x014..8 + 0x018].copy_from_slice(&0x0000_BEEFu32.to_le_bytes()); // hicon
        for (i, u) in "Discord".encode_utf16().enumerate() {
            buf[8 + 0x018 + i * 2..8 + 0x018 + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }

        let pkt = parse_notify_icon(&buf).expect("valid packet");
        assert_eq!(pkt.action, Nim::Add);
        assert_eq!(pkt.hwnd, 0x0001_0203);
        assert_eq!(pkt.uid, 7);
        assert_eq!(pkt.callback_message, Some(0x8001));
        assert_eq!(pkt.hicon, Some(0xBEEF));
        assert_eq!(pkt.tip.as_deref(), Some("Discord"));
        assert_eq!(pkt.key(), TrayKey::HwndUid(0x0001_0203, 7));
    }

    #[test]
    fn accepts_windows_11_extended_tray_packets_only_at_the_exact_length() {
        // Shell_NotifyIconW sends a 956-byte structure in a 1484-byte WM_COPYDATA.
        let mut data = [0u8; 1485];
        for (i, word) in [NOTIFY_SIGNATURE, 0, 956, 0x1234, 1, 7, 0x8001, 0x1002b]
            .into_iter()
            .enumerate()
        {
            data[4 * i..4 * i + 4].copy_from_slice(&word.to_le_bytes());
        }
        let packet = parse_notify_icon(&data[..1484]).unwrap();
        assert_eq!(packet.hicon, Some(0x1002b));
        assert_eq!(packet.callback_message, Some(0x8001));
        assert_eq!(parse_notify_icon(&data[..964]), Some(packet));
        assert!(parse_notify_icon(&data[..1483]).is_none());
        assert!(parse_notify_icon(&data).is_none());
        data[8..12].copy_from_slice(&152u32.to_le_bytes());
        assert!(parse_notify_icon(&data[..1484]).is_none());
    }

    #[test]
    fn rejects_invalid_lengths_owners_flags_callbacks_and_versions() {
        let mut data = [0u8; 964];
        data[..4].copy_from_slice(&NOTIFY_SIGNATURE.to_le_bytes());
        data[8..12].copy_from_slice(&956u32.to_le_bytes());
        data[12] = 7;
        assert!(parse_notify_icon(&data).is_some());
        assert!(parse_notify_icon(&data[..963]).is_none());
        assert!(parse_notify_icon(&[0; 964]).is_none());
        for (offset, val) in [
            (0, 0u32),
            (4, 5),
            (8, 1),
            (12, 0),
            (20, 256),
            (20, nif::GUID),
        ] {
            let mut bad = data;
            bad[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
            assert!(parse_notify_icon(&bad).is_none());
        }
        data[20] = nif::MESSAGE as u8;
        for message in [0u32, 0x10, 0x3ff, 0x10000] {
            data[24..28].copy_from_slice(&message.to_le_bytes());
            assert!(parse_notify_icon(&data).is_none());
        }
        data[4] = 4;
        data[8 + 0x320] = 5;
        assert!(parse_notify_icon(&data).is_none());
        data[8 + 0x320] = 4;
        let version = parse_notify_icon(&data).unwrap();
        assert_eq!(version.version, Some(4));
        assert_eq!(version.callback_message, None);
    }

    #[test]
    fn v4_right_click_packs_anchor_and_context_menu() {
        let msgs = build_click_callbacks(9, 4, TrayClick::RightClick, 1800, 24);
        assert_eq!(msgs.len(), 3);
        let expected_w = (1800u16 as usize) | ((24u16 as usize) << 16);
        assert_eq!(msgs[2].wparam, expected_w);
        assert_eq!(msgs[2].lparam as u32 & 0xFFFF, 0x007B); // WM_CONTEXTMENU
        assert_eq!((msgs[2].lparam as u32) >> 16, 9);
    }
}
