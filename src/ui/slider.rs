//! Keep the native trackbar's keyboard, accessibility and range support. Use the
//! exact painted track for dragging, including on non-integral DPI scales.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Drag {
    hwnd: HWND,
    offset: i32,
}

pub(super) struct Track {
    pub radius: i32,
    travel: i32,
    min: i32,
    span: i32,
    pos: i32,
}

impl Track {
    pub fn new(hwnd: HWND, scale: Scale) -> Self {
        let mut rect = RECT::default();
        unsafe {
            GetClientRect(hwnd, &mut rect);
        }
        let read = |msg| unsafe { SendMessageW(hwnd, msg, 0, 0) as i32 };
        let min = read(TBM_GETRANGEMIN);
        let radius = scale.px(9);
        Self {
            radius,
            travel: (rect.right - 2 * radius).max(1),
            min,
            span: (read(TBM_GETRANGEMAX) - min).max(1),
            pos: read(TBM_GETPOS),
        }
    }

    pub fn center(&self) -> i32 {
        self.radius + ((self.pos - self.min) * self.travel + self.span / 2) / self.span
    }

    fn value(&self, x: i32) -> i32 {
        let dx = (x - self.radius).clamp(0, self.travel);
        self.min + (dx * self.span + self.travel / 2) / self.travel
    }
}

impl View {
    fn move_thumb(&self, hwnd: HWND, x: i32) {
        let track = Track::new(hwnd, self.scale.get());
        // A single pixel can cover multiple milliseconds. Grabbing the thumb
        // without moving must preserve fine adjustments made with arrow keys.
        if x == track.center() {
            return;
        }
        let value = track.value(x);
        if track.pos != value {
            unsafe {
                SendMessageW(hwnd, TBM_SETPOS, 1, value as isize);
                InvalidateRect(hwnd, null(), 0);
                self.post(GetDlgCtrlID(hwnd) as usize, TB_THUMBTRACK as usize);
            }
        }
    }

    pub(super) fn slider_mouse(&self, hwnd: HWND, msg: u32, lp: LPARAM) -> bool {
        let drag = self.drag.get().filter(|d| d.hwnd == hwnd);
        let x = lp as i16 as i32;
        match msg {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => unsafe {
                if IsWindowEnabled(hwnd) == 0 {
                    return true;
                }
                SetFocus(hwnd);
                SetCapture(hwnd);
                if GetCapture() != hwnd {
                    return true;
                }
                let track = Track::new(hwnd, self.scale.get());
                let dx = x - track.center();
                let offset = if dx.abs() <= track.radius { dx } else { 0 };
                self.drag.set(Some(Drag { hwnd, offset }));
                self.move_thumb(hwnd, x - offset);
                true
            },
            WM_MOUSEMOVE | WM_LBUTTONUP if drag.is_some() => {
                self.move_thumb(hwnd, x - drag.unwrap().offset);
                if msg == WM_LBUTTONUP {
                    unsafe {
                        ReleaseCapture();
                    }
                }
                true
            }
            WM_CANCELMODE | WM_KILLFOCUS | WM_ENABLE if drag.is_some() => {
                if unsafe { GetCapture() } == hwnd {
                    unsafe {
                        ReleaseCapture();
                    }
                }
                false
            }
            WM_CAPTURECHANGED if drag.is_some() => {
                // Includes mouse-up, Alt+Tab and another window taking capture.
                self.drag.set(None);
                self.post(unsafe { GetDlgCtrlID(hwnd) } as usize, TB_ENDTRACK as usize);
                false
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_range_is_monotone_at_all_panel_scales() {
        for scale in [0.65, 1.0, 1.25, 1.5, 2.0] {
            let s = Scale(scale);
            for (lo, hi) in SLIDERS.iter().map(|r| (r.min, r.max)).chain([(0, 100)]) {
                let mut t = Track {
                    radius: s.px(9),
                    travel: s.px(327) - 2 * s.px(9),
                    min: lo as i32,
                    span: (hi - lo) as i32,
                    pos: lo as i32,
                };
                assert_eq!(t.value(-50), lo as i32);
                assert_eq!(t.value(s.px(327) + 50), hi as i32);
                let mut last = 0;
                for x in t.radius..=t.radius + t.travel {
                    let value = t.value(x);
                    assert!(value >= last);
                    last = value;
                    t.pos = value;
                    assert_eq!(t.value(t.center()), value);
                }
            }
        }
    }
}
