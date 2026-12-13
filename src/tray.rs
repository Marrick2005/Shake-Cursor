use crate::platform::{autostart, copy_wide, instance, wide};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint},
    UI::{Shell::*, WindowsAndMessaging::*},
};

pub const NOTIFY: u32 = WM_APP + 1;
pub const OPEN: u32 = WM_APP + 2;
pub const TOGGLE: u32 = WM_APP + 3;
pub const EXIT: u32 = WM_APP + 4;
pub const MENU: u32 = WM_APP + 11;
pub const STARTUP: u32 = WM_APP + 13;
pub const RESTART: u32 = WM_APP + 14;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

/// Version 4 packs the icon ID in the high word. Legacy Explorer versions
/// leave it in wParam. The event is in the low word in both cases.
pub fn notification(lp: LPARAM) -> Option<u32> {
    match lp as u32 & 0xffff {
        WM_LBUTTONUP | WM_LBUTTONDBLCLK | NIN_SELECT | NIN_KEYSELECT => Some(OPEN),
        WM_CONTEXTMENU | WM_RBUTTONUP => Some(MENU),
        _ => None,
    }
}

fn menu_items(enabled: bool, startup: bool) -> [(u32, &'static str); 7] {
    [
        (OPEN, "打开设置"),
        (0, ""),
        (
            TOGGLE,
            if enabled {
                "关闭摇晃放大"
            } else {
                "开启摇晃放大"
            },
        ),
        (
            STARTUP,
            if startup {
                "关闭开机自启"
            } else {
                "开启开机自启"
            },
        ),
        (0, ""),
        (RESTART, "重新启动"),
        (EXIT, "退出程序"),
    ]
}

pub fn icon(size: i32) -> HICON {
    unsafe {
        let h = LoadImageW(instance(), 1usize as _, IMAGE_ICON, size, size, LR_SHARED);
        if h.is_null() {
            LoadIconW(null_mut(), IDI_APPLICATION)
        } else {
            h
        }
    }
}

pub struct Tray {
    data: NOTIFYICONDATAW,
}

impl Tray {
    pub fn new(hwnd: HWND) -> Self {
        let data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uCallbackMessage: NOTIFY,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            hIcon: icon(unsafe { GetSystemMetrics(SM_CXSMICON) }),
            ..Default::default()
        };
        Self { data }
    }

    pub fn refresh(&mut self, enabled: bool) -> bool {
        let status = if enabled {
            "已启用 · 摇晃鼠标放大光标"
        } else {
            "已暂停"
        };
        copy_wide(&mut self.data.szTip, &format!("ShakeCursor  ·  {status}"));
        unsafe {
            if Shell_NotifyIconW(NIM_MODIFY, &self.data) != 0 {
                return true;
            }
            if Shell_NotifyIconW(NIM_ADD, &self.data) == 0 {
                return false;
            }
            self.data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            Shell_NotifyIconW(NIM_SETVERSION, &self.data);
        }
        true
    }

    pub fn menu(&self, wp: WPARAM, lp: LPARAM, enabled: bool) -> u32 {
        let hwnd = self.data.hWnd;
        unsafe {
            let mut p = POINT {
                x: wp as i16 as i32,
                y: (wp >> 16) as i16 as i32,
            };
            if (lp as u32 >> 16) == 0 || (lp as u32 & 0xffff) == WM_RBUTTONUP {
                GetCursorPos(&mut p);
            } else if wp == 0
                || (p.x == -1 && p.y == -1)
                || MonitorFromPoint(p, MONITOR_DEFAULTTONULL).is_null()
            {
                // Keyboard context menu or a missing anchor. Prefer the icon's
                // screen rectangle even when the mouse is on another monitor.
                let id = NOTIFYICONIDENTIFIER {
                    cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
                    hWnd: hwnd,
                    uID: self.data.uID,
                    ..Default::default()
                };
                let mut rect = RECT::default();
                if Shell_NotifyIconGetRect(&id, &mut rect) == 0 {
                    p = POINT {
                        x: rect.left,
                        y: rect.top,
                    };
                } else {
                    GetCursorPos(&mut p);
                }
            }
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return 0;
            }
            for (id, text) in menu_items(enabled, autostart()) {
                if id == 0 {
                    AppendMenuW(menu, MF_SEPARATOR, 0, null());
                } else {
                    AppendMenuW(menu, MF_STRING, id as usize, wide(text).as_ptr());
                }
            }
            SetMenuDefaultItem(menu, OPEN, 0);
            SetForegroundWindow(hwnd);
            let id = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                p.x,
                p.y,
                0,
                hwnd,
                null(),
            ) as u32;
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            if id == 0 {
                Shell_NotifyIconW(NIM_SETFOCUS, &self.data);
            }
            id
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &self.data);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_legacy_v4_and_keyboard_activation() {
        for high in [0, 1 << 16] {
            for event in [NIN_SELECT, NIN_KEYSELECT, WM_LBUTTONDBLCLK, WM_LBUTTONUP] {
                assert_eq!(notification((high | event) as isize), Some(OPEN));
            }
            for event in [WM_RBUTTONUP, WM_CONTEXTMENU] {
                assert_eq!(notification((high | event) as isize), Some(MENU));
            }
            assert_eq!(notification((high | WM_MOUSEMOVE) as isize), None);
        }
    }

    #[test]
    fn menu_shows_actions_for_current_state() {
        for enabled in [true, false] {
            for startup in [true, false] {
                let items = menu_items(enabled, startup);
                assert_eq!(
                    items.map(|(id, _)| id),
                    [OPEN, 0, TOGGLE, STARTUP, 0, RESTART, EXIT]
                );
                assert_eq!(items[2].1.starts_with("关闭"), enabled);
                assert_eq!(items[3].1.starts_with("关闭"), startup);
            }
        }
    }
}
