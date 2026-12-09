//! 合成入力 (SendInput)。相対マウス移動とキーのタップ、記録の再生。
//! どのスレッドも、送る直前に「前面が自分のウィンドウか」を確かめ、違えば即座に止まる。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::safety::{self, FOCUS_LOST};
use crate::trace::{KeyEvent, SubMove};

/// 計測区間の中だけ数える (ゲーム役のスレッドが切り替える)。
pub static MEASURING: AtomicBool = AtomicBool::new(false);
/// 計測区間の中で送ったマウス移動の回数。
pub static MOVES_SENT: AtomicU64 = AtomicU64::new(0);
/// 計測区間の中で「動かす」状態だった時間 (ns)。
pub static MOVING_NS: AtomicU64 = AtomicU64::new(0);
/// 計測区間の中で送ったキーのタップ数。
pub static TAPS_SENT: AtomicU64 = AtomicU64::new(0);

pub fn reset_counters() {
    MOVES_SENT.store(0, Ordering::SeqCst);
    MOVING_NS.store(0, Ordering::SeqCst);
    TAPS_SENT.store(0, Ordering::SeqCst);
}

#[derive(Clone, Debug)]
pub enum MousePlan {
    None,
    /// 一定の往復 (0.4 秒ごとに向きを反転)。still_secs が 0 なら動かし続ける。
    Pattern { rate: u32, step: i32, move_secs: f64, still_secs: f64 },
    /// 記録の再生。
    Replay(Arc<Vec<SubMove>>),
}

#[derive(Clone, Debug)]
pub enum KeyPlan {
    None,
    /// W/A/S/D を順番にタップ (押下 40ms)。
    Taps { per_sec: f64 },
    Replay(Arc<Vec<KeyEvent>>),
}

/// 一定の往復パターンで、経過時間から「動かす区間かどうか」を決める (純粋な処理)。
pub fn pattern_is_moving(elapsed_secs: f64, move_secs: f64, still_secs: f64) -> bool {
    if still_secs <= 0.0 {
        return true;
    }
    elapsed_secs % (move_secs + still_secs) < move_secs
}

/// 一定の往復パターンの向き。0.4 秒ごとに反転する (純粋な処理)。
pub fn pattern_dx(elapsed_secs: f64, step: i32) -> i32 {
    if ((elapsed_secs / 0.4) as i64) % 2 == 0 { step } else { -step }
}

fn send_move(dx: i32, dy: i32) {
    let inp = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0 },
        },
    };
    unsafe { SendInput(1, &inp, size_of::<INPUT>() as i32) };
}

/// 前面が自分のウィンドウか。違えば合成入力を止める印を立てる。
fn foreground_ok(hwnd: usize) -> bool {
    if FOCUS_LOST.load(Ordering::Relaxed) {
        return false;
    }
    if unsafe { GetForegroundWindow() } as usize != hwnd {
        FOCUS_LOST.store(true, Ordering::SeqCst);
        return false;
    }
    true
}

fn should_stop(stop: &AtomicBool) -> bool {
    stop.load(Ordering::Relaxed) || safety::aborted() || FOCUS_LOST.load(Ordering::Relaxed)
}

/// due まで待つ。遠ければ 1ms 眠り、近ければ回して待つ。止める印が立ったら false。
fn wait_until(due: Instant, stop: &AtomicBool) -> bool {
    loop {
        if should_stop(stop) {
            return false;
        }
        let now = Instant::now();
        if now >= due {
            return true;
        }
        if due - now > Duration::from_millis(2) {
            std::thread::sleep(Duration::from_millis(1));
        } else {
            for _ in 0..40 {
                std::hint::spin_loop();
            }
        }
    }
}

fn mouse_pattern(hwnd: usize, rate: u32, step: i32, move_secs: f64, still_secs: f64, stop: Arc<AtomicBool>) {
    let per = Duration::from_nanos(1_000_000_000 / rate as u64);
    let t0 = Instant::now();
    let mut next = t0;
    let mut prev: Option<Instant> = None;
    while !should_stop(&stop) {
        let now = Instant::now();
        let el = (now - t0).as_secs_f64();
        if !pattern_is_moving(el, move_secs, still_secs) {
            next = now;
            prev = None;
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        if MEASURING.load(Ordering::Relaxed) {
            if let Some(p) = prev {
                MOVING_NS.fetch_add((now - p).as_nanos() as u64, Ordering::Relaxed);
            }
            prev = Some(now);
        } else {
            prev = None;
        }
        if now >= next {
            if !foreground_ok(hwnd) {
                break;
            }
            send_move(pattern_dx(el, step), 0);
            if MEASURING.load(Ordering::Relaxed) {
                MOVES_SENT.fetch_add(1, Ordering::Relaxed);
            }
            next += per;
            // 大きく遅れたら追いかけない
            if now > next + Duration::from_millis(100) {
                next = now;
            }
        } else if next - now > Duration::from_millis(2) {
            std::thread::sleep(Duration::from_millis(1));
        } else {
            for _ in 0..40 {
                std::hint::spin_loop();
            }
        }
    }
}

fn mouse_replay(hwnd: usize, moves: Arc<Vec<SubMove>>, stop: Arc<AtomicBool>) {
    let t0 = Instant::now();
    let mut prev_due = 0.0f64;
    for m in moves.iter() {
        if !wait_until(t0 + Duration::from_secs_f64(m.due_ms / 1000.0), &stop) || !foreground_ok(hwnd) {
            break;
        }
        send_move(m.dx, m.dy);
        if MEASURING.load(Ordering::Relaxed) {
            MOVES_SENT.fetch_add(1, Ordering::Relaxed);
            // 記録上 50ms 以内に続く移動を「動かしている時間」に数える
            let dt = m.due_ms - prev_due;
            if dt > 0.0 && dt <= 50.0 {
                MOVING_NS.fetch_add((dt * 1e6) as u64, Ordering::Relaxed);
            }
        }
        prev_due = m.due_ms;
    }
}

/// W A S D のスキャンコード。
const TAP_KEYS: [u16; 4] = [0x11, 0x1E, 0x1F, 0x20];

fn key_taps(hwnd: usize, per_sec: f64, stop: Arc<AtomicBool>) {
    let period = Duration::from_secs_f64((1.0 / per_sec).max(0.05));
    let hold = Duration::from_millis(40);
    let mut n = 0usize;
    let mut due = Instant::now();
    while wait_until(due, &stop) && foreground_ok(hwnd) {
        let k = TAP_KEYS[n % TAP_KEYS.len()];
        n += 1;
        safety::send_scan(k, false);
        std::thread::sleep(hold);
        safety::send_scan(k, true); // 解放は前面かどうかに関わらず送る
        if MEASURING.load(Ordering::Relaxed) {
            TAPS_SENT.fetch_add(1, Ordering::Relaxed);
        }
        due += period;
        if Instant::now() > due + period {
            due = Instant::now();
        }
    }
}

fn key_replay(hwnd: usize, events: Arc<Vec<KeyEvent>>, stop: Arc<AtomicBool>) {
    let t0 = Instant::now();
    for e in events.iter() {
        if !wait_until(t0 + Duration::from_secs_f64(e.due_ms / 1000.0), &stop) || !foreground_ok(hwnd) {
            break;
        }
        safety::send_scan(e.scan, e.up);
        if !e.up && MEASURING.load(Ordering::Relaxed) {
            TAPS_SENT.fetch_add(1, Ordering::Relaxed);
        }
    }
    safety::release_all_keys();
}

/// 動作中の合成入力。drop で止まり、押下中のキーを解放する。
pub struct Injector {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Injector {
    pub fn start(hwnd: usize, mouse: MousePlan, keys: KeyPlan) -> Injector {
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        match mouse {
            MousePlan::None => {}
            MousePlan::Pattern { rate, step, move_secs, still_secs } => {
                let s = stop.clone();
                threads.push(std::thread::spawn(move || mouse_pattern(hwnd, rate, step, move_secs, still_secs, s)));
            }
            MousePlan::Replay(m) => {
                let s = stop.clone();
                threads.push(std::thread::spawn(move || mouse_replay(hwnd, m, s)));
            }
        }
        match keys {
            KeyPlan::None => {}
            KeyPlan::Taps { per_sec } => {
                let s = stop.clone();
                threads.push(std::thread::spawn(move || key_taps(hwnd, per_sec, s)));
            }
            KeyPlan::Replay(k) => {
                let s = stop.clone();
                threads.push(std::thread::spawn(move || key_replay(hwnd, k, s)));
            }
        }
        Injector { stop, threads }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        safety::release_all_keys();
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_still_cycle() {
        assert!(pattern_is_moving(0.0, 5.0, 3.0));
        assert!(pattern_is_moving(4.99, 5.0, 3.0));
        assert!(!pattern_is_moving(5.0, 5.0, 3.0));
        assert!(!pattern_is_moving(7.99, 5.0, 3.0));
        assert!(pattern_is_moving(8.0, 5.0, 3.0));
        assert!(pattern_is_moving(123.0, 5.0, 0.0));
    }

    #[test]
    fn direction_flips_every_400ms() {
        assert_eq!(pattern_dx(0.0, 6), 6);
        assert_eq!(pattern_dx(0.39, 6), 6);
        assert_eq!(pattern_dx(0.41, 6), -6);
        assert_eq!(pattern_dx(0.81, 6), 6);
    }
}
