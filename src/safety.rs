//! 後始末と中断。どの経路で終わっても (正常終了、Esc、ウィンドウを閉じる、パニック、Ctrl+C、時間切れ)
//! ClipCursor の解除、押下中のキーの解放、子プロセスの終了が行われるようにする。

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, SendInput,
};
use windows_sys::Win32::UI::WindowsAndMessaging::ClipCursor;

/// 中断の要求 (Esc、ウィンドウを閉じる、Ctrl+C、時間切れ)。
pub static ABORT: AtomicBool = AtomicBool::new(false);
/// 自分のウィンドウが前面でなくなった。合成入力は即座に止める。
pub static FOCUS_LOST: AtomicBool = AtomicBool::new(false);
/// メインの処理が後始末まで終わった。
pub static DONE: AtomicBool = AtomicBool::new(false);

/// 中断の理由 (最初に立ったものを残す)。
static ABORT_REASON: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbortReason {
    None = 0,
    Esc = 1,
    WindowClosed = 2,
    CtrlC = 3,
    Timeout = 4,
    FocusLost = 5,
}

pub fn request_abort(reason: AbortReason) {
    let _ = ABORT_REASON.compare_exchange(0, reason as u8, Ordering::SeqCst, Ordering::SeqCst);
    ABORT.store(true, Ordering::SeqCst);
}

pub fn abort_reason() -> AbortReason {
    match ABORT_REASON.load(Ordering::SeqCst) {
        1 => AbortReason::Esc,
        2 => AbortReason::WindowClosed,
        3 => AbortReason::CtrlC,
        4 => AbortReason::Timeout,
        5 => AbortReason::FocusLost,
        _ => AbortReason::None,
    }
}

pub fn aborted() -> bool {
    ABORT.load(Ordering::Relaxed)
}

/// 合成入力で押下中のキー (スキャンコードで引く)。後始末で解放する。
static KEYS_DOWN: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];

/// 子プロセスを入れるジョブ。親がどう終わっても子が残らないようにする。
static JOB: AtomicIsize = AtomicIsize::new(0);

fn key_input(scan: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: scan,
                dwFlags: KEYEVENTF_SCANCODE | if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// スキャンコード指定でキーを送り、押下中かどうかを記録する。
pub fn send_scan(scan: u16, up: bool) {
    let inp = key_input(scan, up);
    if let Some(slot) = KEYS_DOWN.get(scan as usize) {
        // 押下は「送る前」に記録する (送った直後に中断されても解放されるように)
        if !up {
            slot.store(true, Ordering::SeqCst);
        }
    }
    unsafe { SendInput(1, &inp, size_of::<INPUT>() as i32) };
    if up {
        if let Some(slot) = KEYS_DOWN.get(scan as usize) {
            slot.store(false, Ordering::SeqCst);
        }
    }
}

/// 押下中のキーを全部解放する。
pub fn release_all_keys() {
    for (scan, slot) in KEYS_DOWN.iter().enumerate() {
        if slot.swap(false, Ordering::SeqCst) {
            let inp = key_input(scan as u16, true);
            unsafe { SendInput(1, &inp, size_of::<INPUT>() as i32) };
        }
    }
}

/// ジョブを作る。失敗しても続行できる (子は個別にも終了させる)。
pub fn init_job() -> bool {
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return false;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok == 0 {
            CloseHandle(job);
            return false;
        }
        JOB.store(job as isize, Ordering::SeqCst);
        true
    }
}

/// 子プロセスをジョブに入れる。
pub fn assign_to_job(process: HANDLE) -> bool {
    let job = JOB.load(Ordering::SeqCst);
    if job == 0 {
        return false;
    }
    unsafe { AssignProcessToJobObject(job as HANDLE, process) != 0 }
}

/// ジョブ内の子プロセスを全部終了させる。
pub fn kill_children() {
    let job = JOB.load(Ordering::SeqCst);
    if job != 0 {
        unsafe { TerminateJobObject(job as HANDLE, 1) };
    }
}

/// どのスレッドからでも呼べる後始末 (何度呼んでもよい)。
/// カーソルの再表示はウィンドウ側の後始末で行う (このプログラムは ShowCursor の回数を変えず、
/// WM_SETCURSOR で消しているだけなので、プロセスが消えれば他のウィンドウの上で元に戻る)。
pub fn emergency_cleanup() {
    unsafe { ClipCursor(std::ptr::null()) };
    release_all_keys();
    kill_children();
}

unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> i32 {
    request_abort(AbortReason::CtrlC);
    FOCUS_LOST.store(true, Ordering::SeqCst); // 合成入力を止める
    emergency_cleanup();
    // メインの処理が結果を出して終わるのを少し待つ
    for _ in 0..40 {
        if DONE.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    emergency_cleanup();
    1
}

/// Ctrl+C / コンソールを閉じる操作、パニック、時間切れに備える。
pub fn install(max_total_secs: f64) {
    unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), 1) };

    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        FOCUS_LOST.store(true, Ordering::SeqCst);
        emergency_cleanup();
        prev(info);
    }));

    // 全体の上限時間。まず中断を要求し、それでも終わらなければ後始末をして強制終了する。
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs_f64(max_total_secs));
        if DONE.load(Ordering::SeqCst) {
            return;
        }
        request_abort(AbortReason::Timeout);
        std::thread::sleep(Duration::from_secs(8));
        if !DONE.load(Ordering::SeqCst) {
            FOCUS_LOST.store(true, Ordering::SeqCst);
            emergency_cleanup();
            eprintln!("上限時間を過ぎても終わらなかったので強制終了する");
            std::process::exit(3);
        }
    });
}
