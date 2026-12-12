//! 注册用户选择的 Windows 快捷键，并通过 UI Automation 读取当次选区。

use eframe::egui;
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    mem::size_of,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};
use windows::{
    core::{w, Interface},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
            Threading::GetCurrentProcessId,
        },
        UI::{
            Accessibility::{CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationTextPattern, UIA_TextPatternId},
            Input::KeyboardAndMouse::{
                RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_TAB,
            },
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
                GUITHREADINFO, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY,
            },
        },
    },
};

const HOTKEY_ID: i32 = 1;
pub(super) const MAX_AGE: Duration = Duration::from_secs(2);
const MAX_TEXT: i32 = 512;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum Shortcut {
    #[default]
    CtrlAltT,
    CtrlTab,
}

impl Shortcut {
    pub(super) const ALL: [Self; 2] = [Self::CtrlAltT, Self::CtrlTab];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::CtrlAltT => "Ctrl+Alt+T",
            Self::CtrlTab => "Ctrl+Tab",
        }
    }

    fn keys(self) -> (HOT_KEY_MODIFIERS, u32) {
        match self {
            Self::CtrlAltT => (MOD_CONTROL | MOD_ALT, u32::from(b'T')),
            Self::CtrlTab => (MOD_CONTROL, u32::from(VK_TAB.0)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    window: usize,
    focus: usize,
    pid: u32,
}

impl Target {
    fn foreground() -> Option<Self> {
        unsafe {
            let window = GetForegroundWindow();
            let mut pid = 0;
            let thread = GetWindowThreadProcessId(window, Some(&mut pid));
            if thread == 0 || pid == 0 || pid == GetCurrentProcessId() {
                return None;
            }
            let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
            GetGUIThreadInfo(thread, &mut info).ok()?;
            if info.hwndFocus.0.is_null() {
                return None;
            }
            Some(Self { window: window.0 as usize, focus: info.hwndFocus.0 as usize, pid })
        }
    }
}

#[derive(Clone, Copy)]
struct Trigger {
    target: Target,
    started: Instant,
}

impl Trigger {
    fn current(self) -> bool {
        self.started.elapsed() < MAX_AGE && Target::foreground() == Some(self.target)
    }
}

struct Messages {
    ctx: egui::Context,
    trigger: Cell<Option<Trigger>>,
    keys: u32,
}

unsafe extern "system" fn window_message(
    hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, data: usize,
) -> LRESULT {
    if msg == WM_HOTKEY && wp.0 == HOTKEY_ID as usize {
        let messages = &*(data as *const Messages);
        if lp.0 as u32 == messages.keys {
            messages.trigger.set(Target::foreground().map(|target| Trigger { target, started: Instant::now() }));
            messages.ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
        return LRESULT(0);
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

struct Registration {
    hwnd: HWND,
    messages: Box<Messages>,
}

impl Registration {
    fn new(shortcut: Shortcut, ctx: &egui::Context) -> windows::core::Result<Self> {
        let (modifiers, vk) = shortcut.keys();
        let messages = Box::new(Messages {
            ctx: ctx.clone(),
            trigger: Cell::new(None),
            keys: (vk << 16) | modifiers.0,
        });
        // 消息窗口及其子类回调都运行在岛仔界面线程。
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0),
                0, 0, 0, 0, HWND_MESSAGE, None, None, None,
            )?;
            let registration = Self { hwnd, messages };
            SetWindowSubclass(hwnd, Some(window_message), 1, (&*registration.messages as *const Messages) as usize).ok()?;
            RegisterHotKey(hwnd, HOTKEY_ID, modifiers | MOD_NOREPEAT, vk)?;
            Ok(registration)
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(self.hwnd, HOTKEY_ID);
            let _ = RemoveWindowSubclass(self.hwnd, Some(window_message), 1);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[derive(Default)]
pub(super) struct Session {
    desired: Option<(String, Shortcut)>,
    window: Option<Registration>,
    capture: Option<Receiver<(Trigger, Option<String>)>>,
    capture_valid: bool,
}

impl Session {
    pub(super) fn conflicts(&self, id: &str, shortcut: Shortcut) -> bool {
        self.desired.as_ref().is_some_and(|(owner, key)| owner == id && *key == shortcut) && self.window.is_none()
    }

    pub(super) fn poll(
        &mut self, ctx: &egui::Context, desired: Option<(String, Shortcut)>,
    ) -> Option<(String, Instant, String)> {
        let changed = self.desired != desired;
        if changed {
            self.capture_valid = false;
            self.window = None;
            self.window = desired.as_ref().and_then(|(_, key)| Registration::new(*key, ctx).ok());
            self.desired = desired;
        }
        let trigger = self.window.as_ref().and_then(|window| window.messages.trigger.take());
        if let Some(pending) = &self.capture {
            match pending.try_recv() {
                Ok((request, text)) => {
                    self.capture = None;
                    if self.capture_valid && request.current() {
                        if let (Some((id, _)), Some(text)) = (&self.desired, text) {
                            return Some((id.clone(), request.started, text));
                        }
                    }
                }
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => self.capture = None,
            }
        }

        let request = trigger.filter(|request| request.current())?;
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        std::thread::Builder::new().name("plugin-selection".into()).spawn(move || {
            let text = read_selection(request);
            let _ = tx.send((request, text));
            wake.request_repaint_of(egui::ViewportId::ROOT);
        }).ok()?;
        self.capture = Some(rx);
        self.capture_valid = true;
        None
    }
}

struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn read_selection(request: Trigger) -> Option<String> {
    unsafe {
        if !request.current() {
            return None;
        }
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
        let _com = Com;
        let ui = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
        let timed = ui.cast::<IUIAutomation2>().ok()?;
        timed.SetConnectionTimeout(500).ok()?;
        timed.SetTransactionTimeout(500).ok()?;
        let walker = ui.RawViewWalker().ok()?;
        let focused = ui.GetFocusedElement().ok()?;
        let mut element = focused.clone();
        for _ in 0..8 {
            if !request.current() || element.CurrentProcessId().ok()? != request.target.pid as i32
                || element.CurrentIsPassword().ok()?.as_bool()
            {
                return None;
            }
            if let Ok(pattern) = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) {
                let ranges = pattern.GetSelection().ok()?;
                if ranges.Length().ok()? != 1 || !request.current() {
                    return None;
                }
                let range = ranges.GetElement(0).ok()?;
                let text = range.GetText(MAX_TEXT + 1).ok()?.to_string();
                if text.trim().is_empty() || text.encode_utf16().count() > MAX_TEXT as usize {
                    return None;
                }
                let current_focus = ui.GetFocusedElement().ok()?;
                return (ui.CompareElements(&focused, &current_focus).ok()?.as_bool() && request.current())
                    .then(|| text.trim().to_owned());
            }
            element = walker.GetParentElement(&element).ok()?;
        }
        None
    }
}
