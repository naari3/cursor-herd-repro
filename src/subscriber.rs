//! 受け手 (群れ役)。同じ exe を --subscriber つきで起動した子プロセス。
//! EVENT_OBJECT_LOCATIONCHANGE だけを WINEVENT_OUTOFCONTEXT で全プロセス対象に受け、
//! メッセージポンプを回す。コールバックは回数を数えるだけ。

use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForSingleObject,
};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_LOCATIONCHANGE, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    OBJID_CURSOR, PM_REMOVE, PeekMessageW, QS_ALLINPUT, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

use crate::safety;

const SYNCHRONIZE: u32 = 0x0010_0000;

static EVENTS: AtomicU64 = AtomicU64::new(0);
static CURSOR_EVENTS: AtomicU64 = AtomicU64::new(0);
// 1 秒ごとの区切りで数えたカーソル通知 (最大の 1 秒を報告する)。コールバックは登録したスレッドでしか動かない。
static BUCKET_SEC: AtomicU64 = AtomicU64::new(0);
static BUCKET_COUNT: AtomicU64 = AtomicU64::new(0);
static BUCKET_PEAK: AtomicU64 = AtomicU64::new(0);

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    EVENTS.fetch_add(1, Ordering::Relaxed);
    if id_object == OBJID_CURSOR {
        CURSOR_EVENTS.fetch_add(1, Ordering::Relaxed);
        let sec = unsafe { GetTickCount64() } / 1000;
        if BUCKET_SEC.swap(sec, Ordering::Relaxed) != sec {
            let done = BUCKET_COUNT.swap(0, Ordering::Relaxed);
            BUCKET_PEAK.fetch_max(done, Ordering::Relaxed);
        }
        BUCKET_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 子プロセス側の本体。stop のイベントが立つか max_secs が過ぎたら終わる。
/// 終了時に「events=<全通知> cursor=<カーソルの通知> ms=<登録していた時間> peak=<カーソル通知が最も多かった 1 秒の数>」を
/// 標準出力に 1 行書く。
pub fn run_child(ready_event: &str, stop_event: &str, max_secs: f64) -> i32 {
    unsafe {
        let stop = OpenEventW(SYNCHRONIZE, 0, wide(stop_event).as_ptr());
        let ready = OpenEventW(EVENT_MODIFY_STATE, 0, wide(ready_event).as_ptr());
        if stop.is_null() || ready.is_null() {
            eprintln!("subscriber: イベントを開けない");
            return 2;
        }
        let hook = SetWinEventHook(
            EVENT_OBJECT_LOCATIONCHANGE,
            EVENT_OBJECT_LOCATIONCHANGE,
            std::ptr::null_mut(),
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        if hook.is_null() {
            eprintln!("subscriber: SetWinEventHook が失敗した");
            return 3;
        }
        let hooked_at = Instant::now();
        SetEvent(ready);
        let deadline = hooked_at + Duration::from_secs_f64(max_secs);
        let mut msg: MSG = std::mem::zeroed();
        while Instant::now() < deadline {
            let r = MsgWaitForMultipleObjectsEx(1, &stop, 200, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            if r == WAIT_OBJECT_0 {
                break;
            }
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
        }
        let ms = hooked_at.elapsed().as_millis();
        UnhookWinEvent(hook);
        BUCKET_PEAK.fetch_max(BUCKET_COUNT.load(Ordering::Relaxed), Ordering::Relaxed);
        println!(
            "events={} cursor={} ms={} peak={}",
            EVENTS.load(Ordering::Relaxed),
            CURSOR_EVENTS.load(Ordering::Relaxed),
            ms,
            BUCKET_PEAK.load(Ordering::Relaxed)
        );
        CloseHandle(stop);
        CloseHandle(ready);
    }
    0
}

/// 子 1 個が報告した値。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SubReport {
    pub events: u64,
    pub cursor_events: u64,
    pub hooked_ms: u64,
    /// カーソル通知が最も多かった 1 秒の数。
    pub peak_per_sec: u64,
}

/// 子の出力 1 行を読む (純粋な処理)。
pub fn parse_report(line: &str) -> Option<SubReport> {
    let mut r = SubReport::default();
    let mut seen = 0;
    for tok in line.split_whitespace() {
        let (k, v) = tok.split_once('=')?;
        let v: u64 = v.parse().ok()?;
        match k {
            "events" => r.events = v,
            "cursor" => r.cursor_events = v,
            "ms" => r.hooked_ms = v,
            "peak" => {
                r.peak_per_sec = v;
                continue;
            }
            _ => continue,
        }
        seen += 1;
    }
    (seen == 3).then_some(r)
}

/// 子の報告の集計。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HerdReport {
    pub requested: u32,
    /// 報告を返した子の数。
    pub reported: u32,
    pub events_total: u64,
    pub cursor_events_total: u64,
    /// 子 1 個あたり、登録していた 1 秒あたりのカーソル通知数。
    pub cursor_per_sub_per_sec: f64,
    /// 子 1 個あたり、カーソル通知が最も多かった 1 秒の数 (子の平均)。動かしている間の通知レートの目安。
    pub peak_per_sub_per_sec: f64,
}

pub fn aggregate(requested: u32, reports: &[SubReport]) -> HerdReport {
    let rate_sum: f64 = reports
        .iter()
        .filter(|r| r.hooked_ms > 0)
        .map(|r| r.cursor_events as f64 * 1000.0 / r.hooked_ms as f64)
        .sum();
    HerdReport {
        requested,
        reported: reports.len() as u32,
        events_total: reports.iter().map(|r| r.events).sum(),
        cursor_events_total: reports.iter().map(|r| r.cursor_events).sum(),
        cursor_per_sub_per_sec: if reports.is_empty() { 0.0 } else { rate_sum / reports.len() as f64 },
        peak_per_sub_per_sec: if reports.is_empty() {
            0.0
        } else {
            reports.iter().map(|r| r.peak_per_sec as f64).sum::<f64>() / reports.len() as f64
        },
    }
}

/// 親が持つ子の群れ。
pub struct Herd {
    children: Vec<Child>,
    stop: HANDLE,
    requested: u32,
}

static HERD_SEQ: AtomicU64 = AtomicU64::new(0);

impl Herd {
    /// 子を n 個起動し、全部がフックを登録し終えるまで待つ。
    pub fn spawn(n: u32, child_max_secs: f64, ready_timeout: Duration) -> Result<Herd, String> {
        let seq = HERD_SEQ.fetch_add(1, Ordering::SeqCst);
        let prefix = format!("Local\\cursor-herd-repro-{}-{}", std::process::id(), seq);
        let stop_name = format!("{prefix}-stop");
        let stop = unsafe { CreateEventW(std::ptr::null(), 1, 0, wide(&stop_name).as_ptr()) };
        if stop.is_null() {
            return Err("停止用のイベントを作れない".into());
        }
        let mut herd = Herd { children: Vec::new(), stop, requested: n };
        if n == 0 {
            return Ok(herd);
        }
        let exe = std::env::current_exe().map_err(|e| format!("自分の exe の場所がわからない: {e}"))?;
        let mut ready_handles: Vec<HANDLE> = Vec::new();
        let mut result = Ok(());
        for i in 0..n {
            let ready_name = format!("{prefix}-ready-{i}");
            let ready = unsafe { CreateEventW(std::ptr::null(), 1, 0, wide(&ready_name).as_ptr()) };
            if ready.is_null() {
                result = Err("ready 用のイベントを作れない".to_string());
                break;
            }
            ready_handles.push(ready);
            let child = Command::new(&exe)
                .arg("--subscriber")
                .arg(&ready_name)
                .arg(&stop_name)
                .arg(format!("{child_max_secs}"))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            match child {
                Ok(c) => {
                    safety::assign_to_job(c.as_raw_handle() as HANDLE);
                    herd.children.push(c);
                }
                Err(e) => {
                    result = Err(format!("子プロセスを起動できない: {e}"));
                    break;
                }
            }
        }
        if result.is_ok() {
            let deadline = Instant::now() + ready_timeout;
            for (i, &h) in ready_handles.iter().enumerate() {
                let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
                if unsafe { WaitForSingleObject(h, left) } != WAIT_OBJECT_0 {
                    result = Err(format!("子 {i} がフックの登録を {:.0} 秒以内に知らせてこない", ready_timeout.as_secs_f64()));
                    break;
                }
            }
        }
        for h in ready_handles {
            unsafe { CloseHandle(h) };
        }
        match result {
            Ok(()) => Ok(herd),
            Err(e) => {
                herd.stop_and_collect();
                Err(e)
            }
        }
    }

    /// 子を止めて報告を集める。応答しない子は強制終了する。
    pub fn stop_and_collect(&mut self) -> HerdReport {
        unsafe { SetEvent(self.stop) };
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut reports = Vec::new();
        for mut c in self.children.drain(..) {
            loop {
                match c.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                    _ => {
                        let _ = c.kill();
                        let _ = c.wait();
                        break;
                    }
                }
            }
            let mut out = String::new();
            if let Some(mut so) = c.stdout.take() {
                let _ = so.read_to_string(&mut out);
            }
            if let Some(r) = out.lines().find_map(parse_report) {
                reports.push(r);
            }
        }
        aggregate(self.requested, &reports)
    }
}

impl Drop for Herd {
    fn drop(&mut self) {
        if !self.children.is_empty() {
            self.stop_and_collect();
        }
        unsafe { CloseHandle(self.stop) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_line() {
        assert_eq!(
            parse_report("events=1200 cursor=1100 ms=2000 peak=640"),
            Some(SubReport { events: 1200, cursor_events: 1100, hooked_ms: 2000, peak_per_sec: 640 })
        );
        assert_eq!(parse_report("events=1 cursor=1 ms=5").map(|r| r.peak_per_sec), Some(0));
        assert_eq!(parse_report("events=1 cursor=1"), None);
        assert_eq!(parse_report("events=x cursor=1 ms=2"), None);
        assert_eq!(parse_report(""), None);
    }

    #[test]
    fn aggregation() {
        let r = aggregate(
            3,
            &[
                SubReport { events: 2100, cursor_events: 2000, hooked_ms: 2000, peak_per_sec: 900 },
                SubReport { events: 4000, cursor_events: 4000, hooked_ms: 2000, peak_per_sec: 1000 },
            ],
        );
        assert!((r.peak_per_sub_per_sec - 950.0).abs() < 1e-9);
        assert_eq!((r.requested, r.reported), (3, 2));
        assert_eq!((r.events_total, r.cursor_events_total), (6100, 6000));
        assert!((r.cursor_per_sub_per_sec - 1500.0).abs() < 1e-9);
        assert_eq!(aggregate(0, &[]).cursor_per_sub_per_sec, 0.0);
    }
}
