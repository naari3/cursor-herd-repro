//! 測る側 (ゲーム役)。GLFW のカーソル無効モード + rawMouseInput と同じ形でウィンドウを持ち、
//! 60Hz のフレームループの中で GLFW + Toolscreen 相当の win32k 呼び出しを行う。

use std::cell::{Cell, RefCell};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BLACK_BRUSH, BeginPaint, ClientToScreen, ScreenToClient, DT_CENTER, DT_NOPREFIX, DT_WORDBREAK, DrawTextW, EndPaint, FillRect,
    GetStockObject, PAINTSTRUCT, SetBkMode, SetTextColor, TRANSPARENT, UpdateWindow,
};
use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer, Sleep, TIMER_ALL_ACCESS,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows_sys::Win32::UI::Input::Ime::{ImmGetContext, ImmGetOpenStatus, ImmReleaseContext, ImmSetOpenStatus};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout, GetKeyboardState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_KEYUP, MAPVK_VSC_TO_VK, MapVirtualKeyExW, SendInput, ToUnicodeEx, VK_ESCAPE, VK_LSHIFT, VK_MENU,
    VK_SHIFT,
};
use windows_sys::Win32::UI::Input::{
    GetCurrentInputMessageSource, GetRawInputData, INPUT_MESSAGE_SOURCE, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RIDEV_REMOVE, RegisterRawInputDevices,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::input::MEASURING;
use crate::safety::{self, AbortReason, FOCUS_LOST};
use crate::stats::{FrameRec, Pacing, next_frame_start};

/// 計測対象の呼び出しの種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Kind {
    PeekMessage,
    GetProp,
    GetRawInputData,
    GetCursorInfo,
    SetCursor,
    GetAncestor,
    SetCursorPos,
    GetAsyncKeyState,
    TranslateMessageKey,
    GetKeyboardLayout,
    GetKeyState,
    GetKeyboardState,
    MapVirtualKeyEx,
    ToUnicodeEx,
    GetCurrentInputMessageSource,
    GetGUIThreadInfo,
    SetTimer,
}

pub const KIND_COUNT: usize = 17;
pub const KIND_NAMES: [&str; KIND_COUNT] = [
    "PeekMessage",
    "GetProp",
    "GetRawInputData",
    "GetCursorInfo",
    "SetCursor",
    "GetAncestor",
    "SetCursorPos",
    "GetAsyncKeyState",
    "TranslateMessage(キー)",
    "GetKeyboardLayout",
    "GetKeyState",
    "GetKeyboardState",
    "MapVirtualKeyEx",
    "ToUnicodeEx",
    "GetCurrentInputMessageSource",
    "GetGUIThreadInfo",
    "SetTimer",
];

/// キーのメッセージ 1 件ごとに回す呼び出しの並び (30 回で 1 巡)。
/// 比率は README #104 の「遅いフレームで増えた呼び出し」に合わせた:
/// GetKeyboardLayout (Toolscreen + msctf) 9、GetKeyState (msctf + GLFW) 8、
/// GetCurrentInputMessageSource (msctf) 3、スレッド状態の取得 3 (公開 API に NtUserGetThreadState は無いので
/// GetGUIThreadInfo で代用)、SetTimer (coremessaging) 3、GetKeyboardState 2、MapVirtualKeyEx 1、ToUnicodeEx 1。
pub const KEY_CALL_CYCLE: [Kind; 30] = {
    use Kind::*;
    [
        GetKeyboardLayout, GetKeyState, GetCurrentInputMessageSource, GetKeyboardLayout, GetKeyState,
        GetGUIThreadInfo, GetKeyboardLayout, GetKeyState, SetTimer, GetKeyboardLayout,
        GetKeyState, GetKeyboardState, GetKeyboardLayout, GetKeyState, GetCurrentInputMessageSource,
        GetKeyboardLayout, GetKeyState, GetGUIThreadInfo, GetKeyboardLayout, GetKeyState,
        SetTimer, GetKeyboardLayout, GetKeyState, GetKeyboardState, GetKeyboardLayout,
        MapVirtualKeyEx, ToUnicodeEx, GetCurrentInputMessageSource, GetGUIThreadInfo, SetTimer,
    ]
};

#[derive(Clone, Copy, Debug)]
pub struct GameCfg {
    pub work_ns: u64,
    pub period_ns: u64,
    pub pacing: Pacing,
    pub key_calls: u32,
    pub cursor_every: u32,
    pub peek_extra: u32,
    pub nolegacy: bool,
}

/// ウィンドウスレッドだけが触る状態。
struct Tls {
    hwnd: Cell<usize>,
    captured: Cell<bool>,
    measuring: Cell<bool>,
    key_calls: Cell<u32>,
    cursor_every: Cell<u32>,
    mouse_seq: Cell<u32>,
    mouse_msgs: Cell<u32>,
    raw_msgs: Cell<u32>,
    key_msgs: Cell<u32>,
    calls: Cell<u32>,
    /// 最後に見たカーソル位置 (クライアント座標)。GLFW の lastCursorPos に相当。
    last_cursor: Cell<(i32, i32)>,
    center: Cell<(i32, i32)>,
    call_ns: RefCell<Vec<Vec<u32>>>,
}

thread_local! {
    static G: Tls = Tls {
        hwnd: Cell::new(0),
        captured: Cell::new(false),
        measuring: Cell::new(false),
        key_calls: Cell::new(0),
        cursor_every: Cell::new(0),
        mouse_seq: Cell::new(0),
        mouse_msgs: Cell::new(0),
        raw_msgs: Cell::new(0),
        key_msgs: Cell::new(0),
        calls: Cell::new(0),
        last_cursor: Cell::new((0, 0)),
        center: Cell::new((0, 0)),
        call_ns: RefCell::new(vec![Vec::new(); KIND_COUNT]),
    };
}

/// 呼び出し 1 回の時間を測って記録する。
#[inline]
fn timed<R>(kind: Kind, f: impl FnOnce() -> R) -> R {
    let t = Instant::now();
    let r = f();
    let ns = t.elapsed().as_nanos().min(u32::MAX as u128) as u32;
    G.with(|g| {
        g.calls.set(g.calls.get() + 1);
        if g.measuring.get() {
            g.call_ns.borrow_mut()[kind as usize].push(ns);
        }
    });
    r
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

const PROP_NAME: [u16; 5] = [b'G' as u16, b'L' as u16, b'F' as u16, b'W' as u16, 0];
const TIMER_ID: usize = 0x4852;

/// マウスのメッセージ 1 件ごとの処理 (Toolscreen 相当の呼び出しを一定の割合で行う)。
unsafe fn on_mouse_message(hwnd: HWND) {
    let (seq, every) = G.with(|g| {
        g.mouse_msgs.set(g.mouse_msgs.get() + 1);
        let s = g.mouse_seq.get().wrapping_add(1);
        g.mouse_seq.set(s);
        (s, g.cursor_every.get())
    });
    if every > 0 && seq % every == 0 {
        unsafe {
            let mut ci: CURSORINFO = std::mem::zeroed();
            ci.cbSize = size_of::<CURSORINFO>() as u32;
            timed(Kind::GetCursorInfo, || GetCursorInfo(&mut ci));
            timed(Kind::SetCursor, || SetCursor(std::ptr::null_mut()));
            timed(Kind::GetAncestor, || GetAncestor(hwnd, GA_ROOT));
        }
    }
}

/// キーのメッセージ 1 件ごとの処理 (Toolscreen + TSF + GLFW 相当の呼び出し)。
unsafe fn on_key_message(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
    let n = G.with(|g| {
        g.key_msgs.set(g.key_msgs.get() + 1);
        g.key_calls.get()
    });
    let vk = wparam as u32;
    let scan = ((lparam >> 16) & 0xFF) as u32;
    let mut kb = [0u8; 256];
    let mut out = [0u16; 8];
    for i in 0..n as usize {
        unsafe {
            match KEY_CALL_CYCLE[i % KEY_CALL_CYCLE.len()] {
                Kind::GetKeyboardLayout => {
                    timed(Kind::GetKeyboardLayout, || GetKeyboardLayout(0));
                }
                Kind::GetKeyState => {
                    timed(Kind::GetKeyState, || GetKeyState(if i % 2 == 0 { VK_SHIFT } else { VK_MENU } as i32));
                }
                Kind::GetCurrentInputMessageSource => {
                    let mut src: INPUT_MESSAGE_SOURCE = std::mem::zeroed();
                    timed(Kind::GetCurrentInputMessageSource, || GetCurrentInputMessageSource(&mut src));
                }
                Kind::GetGUIThreadInfo => {
                    let mut gi: GUITHREADINFO = std::mem::zeroed();
                    gi.cbSize = size_of::<GUITHREADINFO>() as u32;
                    timed(Kind::GetGUIThreadInfo, || GetGUIThreadInfo(0, &mut gi));
                }
                Kind::SetTimer => {
                    // 発火しない長さのタイマーを掛け直すだけ
                    timed(Kind::SetTimer, || SetTimer(hwnd, TIMER_ID, USER_TIMER_MAXIMUM, None));
                }
                Kind::GetKeyboardState => {
                    timed(Kind::GetKeyboardState, || GetKeyboardState(kb.as_mut_ptr()));
                }
                Kind::MapVirtualKeyEx => {
                    let hkl = GetKeyboardLayout(0);
                    timed(Kind::MapVirtualKeyEx, || MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK, hkl));
                }
                Kind::ToUnicodeEx => {
                    let hkl = GetKeyboardLayout(0);
                    // フラグ 4: キーボードの状態 (デッドキーなど) を変えない
                    timed(Kind::ToUnicodeEx, || ToUnicodeEx(vk, scan, kb.as_ptr(), out.as_mut_ptr(), 8, 4, hkl));
                }
                _ => {}
            }
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        // GLFW はどのメッセージでも最初に GetPropW でウィンドウの情報を引く
        timed(Kind::GetProp, || GetPropW(hwnd, PROP_NAME.as_ptr()));
        match msg {
            WM_INPUT => {
                let header = size_of::<RAWINPUTHEADER>() as u32;
                let mut size: u32 = 0;
                timed(Kind::GetRawInputData, || {
                    GetRawInputData(lparam as _, RID_INPUT, std::ptr::null_mut(), &mut size, header)
                });
                let mut buf = [0u64; 32]; // 256 バイト、8 バイト境界
                if size > 0 && size as usize <= size_of_val(&buf) {
                    timed(Kind::GetRawInputData, || {
                        GetRawInputData(lparam as _, RID_INPUT, buf.as_mut_ptr().cast(), &mut size, header)
                    });
                }
                G.with(|g| g.raw_msgs.set(g.raw_msgs.get() + 1));
                on_mouse_message(hwnd);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_MOUSEMOVE => {
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                G.with(|g| g.last_cursor.set((x, y)));
                on_mouse_message(hwnd);
                0
            }
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
                if wparam as u16 == VK_ESCAPE && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) {
                    safety::request_abort(AbortReason::Esc);
                }
                on_key_message(hwnd, wparam, lparam);
                if msg == WM_SYSKEYDOWN || msg == WM_SYSKEYUP {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                } else {
                    0
                }
            }
            WM_SYSCOMMAND => {
                // Alt 単独でメニューに入らないようにする (GLFW と同じ)
                if (wparam & 0xFFF0) == SC_KEYMENU as usize {
                    0
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_SETCURSOR => {
                if (lparam & 0xFFFF) as u32 == HTCLIENT && G.with(|g| g.captured.get()) {
                    SetCursor(std::ptr::null_mut());
                    1
                } else {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
            }
            WM_KILLFOCUS => {
                on_focus_lost();
                0
            }
            WM_ACTIVATE => {
                if (wparam & 0xFFFF) as u32 == WA_INACTIVE {
                    on_focus_lost();
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CLOSE => {
                safety::request_abort(AbortReason::WindowClosed);
                0
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rc);
                FillRect(hdc, &rc, GetStockObject(BLACK_BRUSH) as _);
                SetBkMode(hdc, TRANSPARENT as _);
                SetTextColor(hdc, 0x00C0C0C0);
                let text = wide(
                    "cursor-herd-repro 計測中\n\nEsc でいつでも中断できる\n\
                     このウィンドウが前面のあいだだけ、合成したマウス移動とキー入力がこのウィンドウに届く",
                );
                rc.top = (rc.bottom - rc.top) / 2 - 40;
                DrawTextW(hdc, text.as_ptr(), -1, &mut rc, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX);
                EndPaint(hwnd, &ps);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// カーソルを捕まえている間に前面でなくなった: 合成入力を止め、閉じ込めを外し、中断する。
fn on_focus_lost() {
    if G.with(|g| g.captured.get()) {
        FOCUS_LOST.store(true, Ordering::SeqCst);
        unsafe { ClipCursor(std::ptr::null()) };
        safety::request_abort(AbortReason::FocusLost);
    }
}

/// 1 回の走行 (計測区間や待ち時間) の記録。
pub struct RunLog {
    pub frames: Vec<FrameRec>,
    /// 種類別の呼び出し時間 (ns)。計測しない走行では空。
    pub call_ns: Vec<Vec<u32>>,
    pub elapsed: Duration,
}

pub struct Game {
    hwnd: HWND,
    cfg: GameCfg,
    timer: HANDLE,
    prev_foreground: HWND,
    saved_cursor: POINT,
    captured: bool,
    clip_1x1: bool,
    released: bool,
    /// 取得前の IME の状態 (true = 開いていた)。
    pub ime_was_open: Option<bool>,
}

impl Game {
    pub fn create(cfg: GameCfg) -> Result<Game, String> {
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            timeBeginPeriod(1);
            let hinst = GetModuleHandleW(std::ptr::null());
            let class = wide("CursorHerdReproWindow");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: std::ptr::null_mut(),
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                hbrBackground: GetStockObject(BLACK_BRUSH) as _,
                lpszMenuName: std::ptr::null(),
                lpszClassName: class.as_ptr(),
            };
            if RegisterClassW(&wc) == 0 {
                return Err("RegisterClassW が失敗した".into());
            }
            // 主モニターの中央に、クライアント領域 1280x720 (画面が小さければ 80% まで) で作る
            let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let (cw, ch) = (1280.min(sw * 8 / 10), 720.min(sh * 8 / 10));
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let mut rc = RECT { left: 0, top: 0, right: cw, bottom: ch };
            AdjustWindowRect(&mut rc, style, 0);
            let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                wide("cursor-herd-repro (Esc で中断)").as_ptr(),
                style,
                (sw - ww) / 2,
                (sh - wh) / 2,
                ww,
                wh,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return Err("CreateWindowExW が失敗した".into());
            }
            SetPropW(hwnd, PROP_NAME.as_ptr(), 1 as HANDLE);
            G.with(|g| {
                g.hwnd.set(hwnd as usize);
                g.key_calls.set(cfg.key_calls);
                g.cursor_every.set(cfg.cursor_every);
            });
            // 高精度の待機タイマー (無ければ Sleep(1) で代用)
            let timer = CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            );
            let mut saved_cursor = POINT { x: 0, y: 0 };
            GetCursorPos(&mut saved_cursor);
            Ok(Game {
                hwnd,
                cfg,
                timer,
                prev_foreground: GetForegroundWindow(),
                saved_cursor,
                captured: false,
                clip_1x1: false,
                released: false,
                ime_was_open: None,
            })
        }
    }

    pub fn hwnd(&self) -> usize {
        self.hwnd as usize
    }

    pub fn is_foreground(&self) -> bool {
        unsafe { GetForegroundWindow() == self.hwnd }
    }

    /// メッセージを処理しながら dur だけ待つ (計測外)。cond が true になったら早く戻る。
    fn pump_for(&self, dur: Duration, cond: impl Fn() -> bool) -> bool {
        let end = Instant::now() + dur;
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        loop {
            unsafe {
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if cond() {
                return true;
            }
            if Instant::now() >= end || safety::aborted() {
                return false;
            }
            unsafe { Sleep(5) };
        }
    }

    /// ウィンドウを表示して前面に出す。出られなければクリックを待つ。
    pub fn acquire_foreground(&mut self, wait_secs: f64) -> bool {
        unsafe {
            ShowWindow(self.hwnd, SW_SHOWNORMAL);
            UpdateWindow(self.hwnd);
            SetForegroundWindow(self.hwnd);
        }
        if self.pump_for(Duration::from_millis(200), || self.is_foreground()) {
            return true;
        }
        // 前面に出る権利が無い場合の定番の回避: Alt を 1 回押してから再度要求する
        for _ in 0..2 {
            unsafe {
                let mk = |up: bool| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VK_MENU,
                            wScan: 0,
                            dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                let seq = [mk(false), mk(true)];
                SendInput(2, seq.as_ptr(), size_of::<INPUT>() as i32);
                SetForegroundWindow(self.hwnd);
            }
            if self.pump_for(Duration::from_millis(300), || self.is_foreground()) {
                return true;
            }
        }
        if wait_secs > 0.0 {
            println!("ウィンドウを前面に出せなかった。テスト用ウィンドウをクリックしてほしい ({wait_secs:.0} 秒待つ)");
            return self.pump_for(Duration::from_secs_f64(wait_secs), || self.is_foreground());
        }
        false
    }

    fn client_rect_on_screen(&self) -> RECT {
        unsafe {
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(self.hwnd, &mut rc);
            let mut tl = POINT { x: rc.left, y: rc.top };
            let mut br = POINT { x: rc.right, y: rc.bottom };
            ClientToScreen(self.hwnd, &mut tl);
            ClientToScreen(self.hwnd, &mut br);
            RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y }
        }
    }

    /// GLFW のカーソル無効モードと同じ状態にする: 非表示、クライアント領域に閉じ込め、中央へ、raw input 登録。
    pub fn capture(&mut self) -> Result<(), String> {
        unsafe {
            // IME が開いていると W/A/S/D が変換中の文字になるので閉じる (自分のウィンドウの状態だけを変える)
            let himc = ImmGetContext(self.hwnd);
            if !himc.is_null() {
                self.ime_was_open = Some(ImmGetOpenStatus(himc) != 0);
                ImmSetOpenStatus(himc, 0);
                ImmReleaseContext(self.hwnd, himc);
            }
            let rid = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: if self.cfg.nolegacy { 0x30 } else { 0 }, hwndTarget: self.hwnd };
            if RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) == 0 {
                return Err("RegisterRawInputDevices が失敗した".into());
            }
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(self.hwnd, &mut rc);
            let center = ((rc.right - rc.left) / 2, (rc.bottom - rc.top) / 2);
            G.with(|g| {
                g.center.set(center);
                g.last_cursor.set(center);
                g.captured.set(true);
            });
            self.captured = true;
            FOCUS_LOST.store(false, Ordering::SeqCst);
            let scr = self.client_rect_on_screen();
            if ClipCursor(&scr) == 0 {
                return Err("ClipCursor が失敗した".into());
            }
            SetCursorPos(scr.left + center.0, scr.top + center.1);
            SetCursor(std::ptr::null_mut());
        }
        Ok(())
    }

    /// カーソルを中央の 1x1 に閉じ込める / クライアント領域に戻す (受け手の推定用)。
    pub fn set_clip_1x1(&mut self, on: bool) {
        let scr = self.client_rect_on_screen();
        let c = G.with(|g| g.center.get());
        unsafe {
            if on {
                SetCursorPos(scr.left + c.0, scr.top + c.1);
                let r = RECT { left: scr.left + c.0, top: scr.top + c.1, right: scr.left + c.0 + 1, bottom: scr.top + c.1 + 1 };
                ClipCursor(&r);
            } else {
                ClipCursor(&scr);
            }
        }
        G.with(|g| g.last_cursor.set(c));
        self.clip_1x1 = on;
    }

    /// 捕まえているカーソルが実際に閉じ込められているか (クライアント領域と一致するか)。
    pub fn clip_is_active(&self) -> bool {
        unsafe {
            let mut cur: RECT = std::mem::zeroed();
            GetClipCursor(&mut cur);
            let want = self.client_rect_on_screen();
            cur.left == want.left && cur.top == want.top && cur.right == want.right && cur.bottom == want.bottom
        }
    }

    /// 1 フレームぶんのメッセージ処理 (GLFW の glfwPollEvents に相当)。取り出した件数を返す。
    fn pump(&self) -> u32 {
        let mut n = 0u32;
        let t0 = Instant::now();
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        unsafe {
            loop {
                let got = timed(Kind::PeekMessage, || PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE));
                if got == 0 {
                    break;
                }
                n += 1;
                if matches!(msg.message, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) {
                    timed(Kind::TranslateMessageKey, || TranslateMessage(&msg));
                } else {
                    TranslateMessage(&msg);
                }
                DispatchMessageW(&msg);
                // 取り出しが入力に追いつかない場合でも、操作不能にならないように打ち切る
                if n % 64 == 0 && t0.elapsed() > Duration::from_millis(250) {
                    break;
                }
            }
            for _ in 0..self.cfg.peek_extra {
                timed(Kind::PeekMessage, || PeekMessageW(&mut msg, self.hwnd, WM_TIMER, WM_TIMER, PM_NOREMOVE));
            }
            // GLFW は毎フレーム、修飾キーの取りこぼしを GetKeyState / GetAsyncKeyState で確かめる
            if timed(Kind::GetAsyncKeyState, || GetAsyncKeyState(VK_ESCAPE as i32)) as u16 & 0x8000 != 0 {
                safety::request_abort(AbortReason::Esc);
            }
            timed(Kind::GetAsyncKeyState, || GetAsyncKeyState(VK_LSHIFT as i32));
            // カーソルが中央からずれていたら戻す (GLFW のカーソル無効モード)
            if self.captured && !self.clip_1x1 {
                if self.cfg.nolegacy {
                    // WM_MOUSEMOVE が来ないので、カーソル位置を直接読む
                    let mut cp = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut cp);
                    ScreenToClient(self.hwnd, &mut cp);
                    G.with(|g| g.last_cursor.set((cp.x, cp.y)));
                }
                let (last, center) = G.with(|g| (g.last_cursor.get(), g.center.get()));
                if last != center {
                    let mut p = POINT { x: center.0, y: center.1 };
                    ClientToScreen(self.hwnd, &mut p);
                    timed(Kind::SetCursorPos, || SetCursorPos(p.x, p.y));
                    G.with(|g| g.last_cursor.set(center));
                }
            }
        }
        n
    }

    fn wait_until(&self, target: Instant) {
        loop {
            let now = Instant::now();
            if now >= target {
                return;
            }
            let rem = target - now;
            if rem > Duration::from_micros(1500) {
                unsafe {
                    if !self.timer.is_null() {
                        // 100ns 単位、負の値は相対時間。少し手前で起きて残りは回して待つ
                        let due: i64 = -(((rem - Duration::from_micros(800)).as_nanos() / 100) as i64);
                        SetWaitableTimer(self.timer, &due, 0, None, std::ptr::null(), 0);
                        WaitForSingleObject(self.timer, 100);
                    } else {
                        Sleep(1);
                    }
                }
            } else {
                std::hint::spin_loop();
            }
        }
    }

    /// dur のあいだフレームループを回す。measure が true なら呼び出し時間も記録する。
    /// 中断の印が立ったら途中で戻る。
    pub fn run(&mut self, dur: Duration, measure: bool) -> RunLog {
        let period = self.cfg.period_ns;
        let mut frames = Vec::with_capacity((dur.as_secs_f64() * 61.0) as usize + 8);
        G.with(|g| {
            for v in g.call_ns.borrow_mut().iter_mut() {
                v.clear();
            }
            g.measuring.set(measure);
        });
        let t_begin = Instant::now();
        let t_end = t_begin + dur;
        let mut start = t_begin;
        if measure {
            MEASURING.store(true, Ordering::SeqCst);
        }
        while start < t_end && !safety::aborted() {
            G.with(|g| {
                g.mouse_msgs.set(0);
                g.raw_msgs.set(0);
                g.key_msgs.set(0);
                g.calls.set(0);
            });
            let a = Instant::now();
            let msgs = self.pump();
            let b = Instant::now();
            // ゲーム相当の CPU 仕事 (busy spin)
            let spin_end = b + Duration::from_nanos(self.cfg.work_ns);
            while Instant::now() < spin_end {
                std::hint::spin_loop();
            }
            let c = Instant::now();
            let (next_rel, slack) =
                next_frame_start(0, (c - start).as_nanos() as u64, period, self.cfg.pacing);
            let next = start + Duration::from_nanos(next_rel);
            self.wait_until(next);
            G.with(|g| {
                frames.push(FrameRec {
                    frame_ns: next_rel,
                    pump_ns: (b - a).as_nanos() as u64,
                    work_ns: (c - a).as_nanos() as u64,
                    slack_ns: slack,
                    msgs,
                    mouse_msgs: g.mouse_msgs.get(),
                    raw_msgs: g.raw_msgs.get(),
                    key_msgs: g.key_msgs.get(),
                    calls: g.calls.get(),
                });
            });
            start = next;
        }
        if measure {
            MEASURING.store(false, Ordering::SeqCst);
        }
        let call_ns = G.with(|g| {
            g.measuring.set(false);
            if measure {
                std::mem::replace(&mut *g.call_ns.borrow_mut(), vec![Vec::new(); KIND_COUNT])
            } else {
                vec![Vec::new(); KIND_COUNT]
            }
        });
        RunLog { frames, call_ns, elapsed: t_begin.elapsed() }
    }

    /// 捕まえたカーソルを放し、元の前面ウィンドウに戻す。何度呼んでもよい。
    pub fn release(&mut self) {
        unsafe {
            if self.captured {
                self.captured = false;
                G.with(|g| g.captured.set(false));
                let rid = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: RIDEV_REMOVE, hwndTarget: std::ptr::null_mut() };
                RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32);
                ClipCursor(std::ptr::null());
                SetCursorPos(self.saved_cursor.x, self.saved_cursor.y);
                SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW));
            }
            ClipCursor(std::ptr::null());
            safety::release_all_keys();
            if !self.hwnd.is_null() {
                let was_fg = GetForegroundWindow() == self.hwnd;
                KillTimer(self.hwnd, TIMER_ID);
                RemovePropW(self.hwnd, PROP_NAME.as_ptr());
                ShowWindow(self.hwnd, SW_HIDE);
                // 自分が前面だった場合だけ、元の前面ウィンドウへ戻す
                if was_fg && !self.prev_foreground.is_null() && IsWindow(self.prev_foreground) != 0 {
                    SetForegroundWindow(self.prev_foreground);
                }
                DestroyWindow(self.hwnd);
                self.hwnd = std::ptr::null_mut();
            }
            if !self.timer.is_null() {
                CloseHandle(self.timer);
                self.timer = std::ptr::null_mut();
            }
            if !self.released {
                self.released = true;
                timeEndPeriod(1);
            }
        }
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_cycle_has_documented_mix() {
        let count = |k: Kind| KEY_CALL_CYCLE.iter().filter(|&&x| x == k).count();
        assert_eq!(count(Kind::GetKeyboardLayout), 9);
        assert_eq!(count(Kind::GetKeyState), 8);
        assert_eq!(count(Kind::GetCurrentInputMessageSource), 3);
        assert_eq!(count(Kind::GetGUIThreadInfo), 3);
        assert_eq!(count(Kind::SetTimer), 3);
        assert_eq!(count(Kind::GetKeyboardState), 2);
        assert_eq!(count(Kind::MapVirtualKeyEx), 1);
        assert_eq!(count(Kind::ToUnicodeEx), 1);
        assert_eq!(KIND_NAMES.len(), Kind::SetTimer as usize + 1);
    }
}
