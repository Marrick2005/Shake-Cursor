//! Raw input only. The underlying application keeps normal legacy messages
//! and shortcuts. Keyboard packets are discarded immediately after matching.
use crate::{config::Settings, motion::Detector};
use std::{io, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::*,
    UI::{
        Input::{KeyboardAndMouse::*, *},
        WindowsAndMessaging::*,
    },
};

const HEADER: u32 = size_of::<RAWINPUTHEADER>() as u32;

fn devices(hwnd: HWND, enabled: bool, keyboard: bool) -> [RAWINPUTDEVICE; 2] {
    let device = |usage, listen| RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: usage,
        dwFlags: if listen {
            RIDEV_INPUTSINK | RIDEV_DEVNOTIFY
        } else {
            RIDEV_REMOVE
        },
        hwndTarget: if listen { hwnd } else { null_mut() },
    };
    [device(2, enabled), device(6, enabled && keyboard)]
}

pub fn register(hwnd: HWND, enabled: bool, keyboard: bool) -> io::Result<()> {
    let devices = devices(hwnd, enabled, keyboard);
    if unsafe { RegisterRawInputDevices(devices.as_ptr(), 2, size_of::<RAWINPUTDEVICE>() as u32) }
        == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Drain bounded batches *after* processing the WM_INPUT removed by GetMessage.
/// Keyboard entries can have a shorter native size than RAWINPUT, so walk by
/// each header's aligned dwSize, never by a Rust array stride.
pub fn read(lp: LPARAM, mut deliver: impl FnMut(&RAWINPUT)) {
    let mut first = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    unsafe {
        if GetRawInputData(
            lp as _,
            RID_INPUT,
            (&raw mut first).cast(),
            &mut size,
            HEADER,
        ) != u32::MAX
        {
            deliver(&first);
        }
        if (GetQueueStatus(QS_RAWINPUT) >> 16) & QS_RAWINPUT == 0 {
            return;
        }
        let mut batch = [RAWINPUT::default(); 65];
        let capacity = size_of::<RAWINPUT>() * 64;
        size = capacity as u32;
        let count = GetRawInputBuffer(batch.as_mut_ptr(), &mut size, HEADER);
        if count == u32::MAX {
            return;
        }
        let base = batch.as_ptr().cast::<u8>();
        let mut offset = 0;
        for _ in 0..count {
            if offset + size_of::<RAWINPUTHEADER>() > capacity {
                break;
            }
            let ptr = base.add(offset).cast::<RAWINPUT>();
            let len = (*ptr).header.dwSize as usize;
            if len < HEADER as usize || offset + len > capacity {
                break;
            }
            deliver(&*ptr);
            offset += len.next_multiple_of(align_of::<RAWINPUT>());
        }
    }
}

fn down(vk: u16) -> bool {
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

fn modifiers() -> u32 {
    let mut mods = 0;
    if down(VK_LWIN) || down(VK_RWIN) {
        mods |= MOD_WIN;
    }
    if down(VK_SHIFT) {
        mods |= MOD_SHIFT;
    }
    if down(VK_CONTROL) {
        mods |= MOD_CONTROL;
    }
    if down(VK_MENU) {
        mods |= MOD_ALT;
    }
    mods
}

pub fn button_pressed() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        .any(down)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Pulse,
    Cancel,
    Screenshot,
}

#[derive(Default)]
pub struct Input {
    detector: Detector,
    // Raw button-down bits sit at even offsets, up bits one bit above.
    held: u32,
    device: HANDLE,
    last_packet: u64,
}

impl Input {
    pub fn reset(&mut self) {
        self.detector.reset();
        self.held = 0;
        self.device = null_mut();
    }

    pub fn handle(&mut self, raw: &RAWINPUT, now: u64, cfg: &Settings, quiet: bool) -> Action {
        if !cfg.enabled {
            return Action::None;
        }
        match raw.header.dwType {
            RIM_TYPEKEYBOARD if cfg.keyboard => {
                let k = unsafe { raw.data.keyboard };
                if k.Flags as u32 & RI_KEY_BREAK == 0
                    && cfg.shortcuts.iter().any(|s| s.vk == k.VKey)
                    && {
                        let flags = modifiers();
                        cfg.shortcuts.iter().any(|s| s.matches(k.VKey, flags))
                    }
                {
                    self.detector.reset();
                    return Action::Screenshot;
                }
            }
            RIM_TYPEMOUSE => {
                let mouse = unsafe { raw.data.mouse };
                if self.device != raw.header.hDevice {
                    self.detector.reset();
                    self.device = raw.header.hDevice;
                }
                // Recover if a mouse disappeared while a button was down.
                if self.held != 0 && now.saturating_sub(self.last_packet) > 200 && !button_pressed()
                {
                    self.held = 0;
                }
                self.last_packet = now;
                let flags = unsafe { mouse.Anonymous.Anonymous.usButtonFlags as u32 };
                let buttons = 0x155;
                self.held |= flags & buttons;
                self.held &= !((flags >> 1) & buttons);
                if self.held != 0 || flags != 0 || quiet || mouse.usFlags & MOUSE_MOVE_ABSOLUTE != 0
                {
                    self.detector.reset();
                    return Action::Cancel;
                }
                if self
                    .detector
                    .push(now, mouse.lLastX, mouse.lLastY, cfg.tuning)
                {
                    return Action::Pulse;
                }
            }
            _ => {}
        }
        Action::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(dx: i32, buttons: u16) -> RAWINPUT {
        let mut m = RAWMOUSE {
            lLastX: dx,
            ..Default::default()
        };
        m.Anonymous.Anonymous.usButtonFlags = buttons;
        RAWINPUT {
            header: RAWINPUTHEADER {
                dwType: RIM_TYPEMOUSE,
                ..Default::default()
            },
            data: RAWINPUT_0 { mouse: m },
        }
    }

    #[test]
    fn device_requests_respect_pause_keyboard_and_legacy_input() {
        let hwnd = std::ptr::dangling_mut();
        for enabled in [false, true] {
            for keyboard in [false, true] {
                let [mouse, keys] = devices(hwnd, enabled, keyboard);
                assert_eq!((mouse.usUsage, keys.usUsage), (2, 6));
                for (d, listen) in [(mouse, enabled), (keys, enabled && keyboard)] {
                    if listen {
                        assert_eq!(d.hwndTarget, hwnd);
                        assert_eq!(d.dwFlags, RIDEV_INPUTSINK | RIDEV_DEVNOTIFY);
                        assert_eq!(d.dwFlags & RIDEV_NOLEGACY, 0);
                    } else {
                        assert!(d.hwndTarget.is_null());
                        assert_eq!(d.dwFlags, RIDEV_REMOVE);
                    }
                }
            }
        }
    }

    #[test]
    fn mixed_devices_absolute_and_wheel_input_cannot_complete_a_shake() {
        let cfg = Settings::default();
        for variant in 0..4 {
            let mut input = Input::default();
            for i in 0..40 {
                let mut packet = mouse(if i / 10 % 2 == 0 { 20 } else { -20 }, 0);
                if i == 20 {
                    match variant {
                        0 => packet.data.mouse.usFlags = MOUSE_MOVE_ABSOLUTE,
                        1 => {
                            packet.data.mouse.Anonymous.Anonymous.usButtonFlags =
                                RI_MOUSE_WHEEL as u16
                        }
                        2 => packet.header.hDevice = std::ptr::dangling_mut(),
                        _ => {}
                    }
                }
                assert_ne!(
                    input.handle(&packet, i * 8, &cfg, variant == 3 && i == 20),
                    Action::Pulse
                );
            }
        }
    }

    #[test]
    fn drag_and_release_clear_the_history_for_all_five_buttons() {
        let cfg = Settings::default();
        let mut input = Input::default();
        for i in 0..5 {
            assert_eq!(
                input.handle(&mouse(0, 1 << (2 * i)), 0, &cfg, false),
                Action::Cancel
            );
            for t in 1..100 {
                let dx = if t / 10 % 2 == 0 { 25 } else { -25 };
                assert_eq!(
                    input.handle(&mouse(dx, 0), t * 8, &cfg, false),
                    Action::Cancel
                );
            }
            assert_eq!(
                input.handle(&mouse(0, 2 << (2 * i)), 800, &cfg, false),
                Action::Cancel
            );
            assert_eq!(input.handle(&mouse(50, 0), 801, &cfg, false), Action::None);
        }
    }

    #[test]
    fn pressing_print_screen_is_optional_and_release_does_not_trigger() {
        let mut input = Input::default();
        let mut cfg = Settings::default();
        let mut raw = RAWINPUT {
            header: RAWINPUTHEADER {
                dwType: RIM_TYPEKEYBOARD,
                ..Default::default()
            },
            data: RAWINPUT_0 {
                keyboard: RAWKEYBOARD {
                    VKey: VK_SNAPSHOT,
                    ..Default::default()
                },
            },
        };
        assert_eq!(input.handle(&raw, 0, &cfg, false), Action::Screenshot);
        cfg.keyboard = false;
        assert_eq!(input.handle(&raw, 1, &cfg, false), Action::None);
        cfg.keyboard = true;
        raw.data.keyboard.Flags = RI_KEY_BREAK as u16;
        assert_eq!(input.handle(&raw, 2, &cfg, false), Action::None);
    }
}
