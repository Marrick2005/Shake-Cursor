use crate::{
    config::Settings,
    input::{self, Action, Input},
    media::Media,
    motion::Animation,
    overlay::{self, Overlay},
    platform::{OwnedHandle, now_ms},
    policy::{Policy, Watch},
};
use std::{
    io,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::*, System::Threading::*, UI::WindowsAndMessaging::*,
};

pub const RECLAIM: usize = 10;
pub const RENDER_FAILED: u32 = WM_APP + 10;

pub struct Engine {
    hwnd: HWND,
    input: Input,
    policy: Policy,
    media: Option<Media>,
    watch: Option<Watch>,
    animation: Animation,
    overlay: Option<Overlay>,
    pending_pulses: u8,
    timer: OwnedHandle,
    monitor: HMONITOR,
    interval: Duration,
    deadline: Instant,
    locked: bool,
    suspended: bool,
    last_error: Option<u64>,
    pub capture_affinity: Option<bool>,
    #[cfg(test)]
    frames: usize,
}

impl Engine {
    pub fn new(hwnd: HWND, settings: &Settings) -> io::Result<Self> {
        let timer = unsafe {
            let h = CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            );
            if h.is_null() {
                CreateWaitableTimerExW(null(), null(), 0, TIMER_ALL_ACCESS)
            } else {
                h
            }
        };
        if timer.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut this = Self {
            hwnd,
            input: Input::default(),
            policy: Policy::default(),
            media: None,
            watch: None,
            animation: Animation::default(),
            overlay: None,
            pending_pulses: 0,
            timer: OwnedHandle(timer),
            monitor: null_mut(),
            interval: Duration::from_secs_f64(1.0 / 60.0),
            deadline: Instant::now(),
            locked: false,
            suspended: false,
            last_error: None,
            capture_affinity: None,
            #[cfg(test)]
            frames: 0,
        };
        this.configure(settings)?;
        Ok(this)
    }

    pub fn configure(&mut self, cfg: &Settings) -> io::Result<()> {
        self.reset();
        let on = cfg.enabled && !self.locked && !self.suspended;
        input::register(self.hwnd, on, cfg.keyboard && !cfg.shortcuts.is_empty())?;
        if on {
            self.watch.get_or_insert_with(|| Watch::new(self.hwnd));
        } else {
            self.watch = None;
            self.policy = Policy::default();
        }
        if on && cfg.video {
            if self.media.is_none() {
                self.media = Some(Media::for_host(self.hwnd));
            }
        } else {
            self.media = None;
        }
        Ok(())
    }

    pub fn media_ready(&self) -> bool {
        self.media.as_ref().is_some_and(Media::available)
    }

    pub fn session(&mut self, change: u32, cfg: &Settings) -> io::Result<()> {
        match change {
            WTS_SESSION_LOCK
            | WTS_SESSION_LOGOFF
            | WTS_CONSOLE_DISCONNECT
            | WTS_REMOTE_DISCONNECT => self.locked = true,
            WTS_SESSION_UNLOCK | WTS_SESSION_LOGON | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => {
                self.locked = false
            }
            _ => {}
        }
        self.media = None;
        self.configure(cfg)
    }

    pub fn power(&mut self, change: u32, cfg: &Settings) -> io::Result<()> {
        match change {
            PBT_APMSUSPEND => self.suspended = true,
            PBT_APMRESUMEAUTOMATIC => self.suspended = false,
            PBT_APMRESUMESUSPEND if self.suspended => self.suspended = false,
            _ => return Ok(()),
        }
        self.media = None;
        self.configure(cfg)?;
        crate::graphics::Graphics::release();
        Ok(())
    }

    pub fn recheck_context(&mut self, cfg: &Settings) {
        if (self.animation.active() || self.pending_pulses != 0)
            && self.allowed_cursor(cfg).is_none()
        {
            self.stop();
            self.input.reset();
        }
    }

    pub fn context(&mut self, event: u32, window: HWND, cfg: &Settings) {
        if self.policy.notify(event, window, now_ms(), cfg) {
            self.input.reset();
            self.stop();
        } else {
            self.recheck_context(cfg);
        }
    }

    pub fn raw(&mut self, lp: LPARAM, cfg: &Settings) {
        if self.locked || self.suspended || !cfg.enabled {
            return;
        }
        let now = now_ms();
        let mut trigger = false;
        input::read(lp, |raw| {
            trigger = self.packet(raw, now, cfg, trigger);
        });
        if trigger {
            self.trigger(cfg);
        }
    }

    fn packet(
        &mut self,
        raw: &windows_sys::Win32::UI::Input::RAWINPUT,
        now: u64,
        cfg: &Settings,
        pending: bool,
    ) -> bool {
        match self.input.handle(raw, now, cfg, self.policy.quiet(now)) {
            Action::None => pending,
            Action::Cancel => {
                self.stop();
                false
            }
            Action::Screenshot => {
                self.policy.screenshot(now);
                self.stop();
                false
            }
            Action::Pulse => true,
        }
    }

    fn allowed_cursor(&mut self, cfg: &Settings) -> Option<CURSORINFO> {
        if self.locked || self.suspended || !cfg.enabled || input::button_pressed() {
            return None;
        }
        let ci = overlay::cursor()?;
        let overlay = self.overlay.as_ref().map_or(null_mut(), Overlay::hwnd);
        (!self
            .policy
            .blocked(now_ms(), ci.ptScreenPos, overlay, cfg, self.media.as_ref()))
        .then_some(ci)
    }

    fn trigger(&mut self, cfg: &Settings) {
        let Some(ci) = self.allowed_cursor(cfg) else {
            self.stop();
            self.input.reset();
            return;
        };
        if self
            .last_error
            .is_some_and(|t| now_ms().saturating_sub(t) < 2500)
        {
            return;
        }
        if self.pending_pulses != 0 {
            self.pending_pulses = self.pending_pulses.saturating_add(1);
            return;
        }
        if self.overlay.is_none() {
            // Do not replay a stale gesture if the OS delays child startup.
            self.deadline = Instant::now() + Duration::from_millis(500);
            let Some(mut overlay) = Overlay::new() else {
                self.failed();
                return;
            };
            if !overlay.prime(ci, cfg) {
                drop(overlay);
                self.failed();
                return;
            }
            self.capture_affinity = Some(overlay.excludes_capture());
            self.overlay = Some(overlay);
            self.pending_pulses = 1;
            return;
        }
        let starting = !self.animation.active();
        if !self.animation.pulse(now_ms(), cfg.tuning) {
            return;
        }
        if starting {
            unsafe {
                KillTimer(self.hwnd, RECLAIM);
            }
            self.monitor = null_mut();
            self.deadline = Instant::now();
            self.frame(cfg);
        }
    }

    fn finish_startup(&mut self, cfg: &Settings) {
        let pulses = std::mem::take(&mut self.pending_pulses);
        if !self.overlay.as_mut().is_some_and(Overlay::prepare) {
            self.failed();
            return;
        }
        // Check the current pointer, foreground and media policy again. The
        // cursor may have crossed a display or entered a disallowed window.
        self.trigger(cfg);
        if self.animation.active() {
            for _ in 1..pulses {
                self.animation.pulse(now_ms(), cfg.tuning);
            }
        } else {
            self.reclaim();
        }
    }

    fn failed(&mut self) {
        self.reset();
        crate::graphics::Graphics::release();
        if self.last_error.is_none() {
            unsafe {
                PostMessageW(self.hwnd, RENDER_FAILED, 0, 0);
            }
        }
        self.last_error = Some(now_ms());
    }

    fn frame(&mut self, cfg: &Settings) {
        let Some(ci) = self.allowed_cursor(cfg) else {
            self.stop();
            self.input.reset();
            return;
        };
        let monitor = unsafe { MonitorFromPoint(ci.ptScreenPos, MONITOR_DEFAULTTONEAREST) };
        if monitor != self.monitor {
            self.monitor = monitor;
            self.interval = refresh_interval(monitor);
        }
        let Some(scale) = self.animation.frame(now_ms(), cfg.tuning) else {
            self.release();
            self.input.reset();
            return;
        };
        if !self
            .overlay
            .as_mut()
            .is_some_and(|o| o.show(ci, scale, cfg))
        {
            self.failed();
            return;
        }
        self.last_error = None;
        #[cfg(test)]
        {
            self.frames += 1;
        }
        self.deadline += self.interval;
        let now = Instant::now();
        if self.deadline <= now {
            self.deadline = now + self.interval;
        }
        let ticks = -((self.deadline.duration_since(now).as_nanos() / 100).max(1) as i64);
        if unsafe { SetWaitableTimer(self.timer.0, &ticks, 0, None, null(), 0) } == 0 {
            self.failed();
        }
    }

    /// Wait for the launch thread, a frame deadline, or a window message.
    /// An in-flight launch must never prevent drag/screenshot cancellation.
    fn step(&mut self, msg: &mut MSG, cfg: &Settings) -> Option<bool> {
        unsafe {
            let (handle, timeout) =
                if let Some(h) = self.overlay.as_ref().and_then(Overlay::pending) {
                    let left = self.deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        self.stop();
                        return None;
                    }
                    (h, left.as_millis().max(1) as u32)
                } else if self.animation.active() {
                    (self.timer.0, INFINITE)
                } else {
                    // Idle: no polling, high-resolution timers, or redraws.
                    return Some(GetMessageW(msg, null_mut(), 0, 0) > 0);
                };
            match MsgWaitForMultipleObjectsEx(1, &handle, timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            {
                WAIT_OBJECT_0 if self.pending_pulses != 0 => {
                    // Handle a button or shortcut already queued during scene creation
                    // before making anything visible, even if the worker won the wait.
                    if PeekMessageW(msg, self.hwnd, WM_INPUT, WM_INPUT, PM_REMOVE) != 0 {
                        return Some(msg.message != WM_QUIT);
                    }
                    self.finish_startup(cfg);
                }
                WAIT_OBJECT_0 => self.frame(cfg),
                WAIT_FAILED => self.failed(),
                WAIT_TIMEOUT => self.stop(),
                _ => {
                    if PeekMessageW(msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                        return Some(msg.message != WM_QUIT);
                    }
                }
            }
            None
        }
    }

    pub fn next_message(&mut self, msg: &mut MSG, cfg: &Settings) -> bool {
        loop {
            if let Some(result) = self.step(msg, cfg) {
                return result;
            }
        }
    }

    fn release(&mut self) {
        if let Some(o) = &mut self.overlay {
            o.stop();
        }
        unsafe {
            CancelWaitableTimer(self.timer.0);
            // Reuse expensive graphics resources for a second nearby shake.
            SetTimer(self.hwnd, RECLAIM, 4000, None);
        }
    }

    pub fn reclaim(&mut self) {
        unsafe {
            KillTimer(self.hwnd, RECLAIM);
        }
        if !self.animation.active() && self.pending_pulses == 0 {
            self.overlay = None;
        }
    }

    pub fn stop(&mut self) {
        if self.pending_pulses != 0 {
            self.pending_pulses = 0;
            self.overlay = None;
        }
        if self.animation.active() {
            self.animation.reset();
            self.release();
        }
    }

    pub fn reset(&mut self) {
        self.stop();
        self.animation.reset();
        self.reclaim();
        self.input.reset();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.reset();
        let _ = input::register(self.hwnd, false, false);
    }
}

fn refresh_interval(monitor: HMONITOR) -> Duration {
    let mut rate = 60;
    unsafe {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info.monitorInfo) != 0
            && EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) != 0
        {
            rate = mode.dmDisplayFrequency.clamp(60, 120);
        }
    }
    Duration::from_secs_f64(1.0 / rate as f64)
}

#[cfg(test)]
mod desktop_test;
