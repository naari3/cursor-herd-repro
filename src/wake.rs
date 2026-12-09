//! 「この PC に元からいる受け手」の推定。
//! プロセスごとのコンテキストスイッチ数を 静止 / 移動あり / 移動あり + カーソルを 1x1 に閉じ込め の
//! 3 区間で比べる (diagnostics の measure-wake-on-mouse.ps1 と同じ考え方)。
//! このファイルの前半は純粋な処理 (バッファの解釈と分類)、API 呼び出しは末尾の snapshot だけ。

use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub struct ProcSnap {
    pub pid: u32,
    pub name: String,
    pub threads: u32,
    /// 全スレッドのコンテキストスイッチ数の合計。
    pub ctx_switches: u64,
}

fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}
fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}
fn rd_u64(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(off..off + 8)?.try_into().ok()?))
}

// SYSTEM_PROCESS_INFORMATION (x64) の位置
const OFF_NEXT: usize = 0x00;
const OFF_NTHREADS: usize = 0x04;
const OFF_NAME_LEN: usize = 0x38;
const OFF_NAME_PTR: usize = 0x40;
const OFF_PID: usize = 0x50;
const OFF_THREADS: usize = 0x100;
const THREAD_SIZE: usize = 0x50;
const OFF_THREAD_CTX: usize = 0x40;

/// NtQuerySystemInformation(SystemProcessInformation) のバッファ (x64) を解釈する。
/// base_addr はバッファ先頭のアドレス (名前のポインタがバッファ内を指す絶対アドレスのため)。
pub fn parse_process_info(buf: &[u8], base_addr: u64) -> Vec<ProcSnap> {
    let mut out = Vec::new();
    let mut off = 0usize;
    loop {
        let (Some(next), Some(nthr), Some(pid)) =
            (rd_u32(buf, off + OFF_NEXT), rd_u32(buf, off + OFF_NTHREADS), rd_u64(buf, off + OFF_PID))
        else {
            break;
        };
        let mut sum = 0u64;
        for i in 0..nthr as usize {
            match rd_u32(buf, off + OFF_THREADS + i * THREAD_SIZE + OFF_THREAD_CTX) {
                Some(v) => sum += v as u64,
                None => break,
            }
        }
        let name_len = rd_u16(buf, off + OFF_NAME_LEN).unwrap_or(0) as usize;
        let name_ptr = rd_u64(buf, off + OFF_NAME_PTR).unwrap_or(0);
        let name = if name_ptr >= base_addr && name_len > 0 {
            let s = (name_ptr - base_addr) as usize;
            match buf.get(s..s + name_len) {
                Some(bytes) => {
                    let u: Vec<u16> =
                        bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    String::from_utf16_lossy(&u)
                }
                None => String::new(),
            }
        } else if pid == 0 {
            "Idle".to_string()
        } else {
            String::new()
        };
        out.push(ProcSnap { pid: pid as u32, name, threads: nthr, ctx_switches: sum });
        if next == 0 {
            break;
        }
        off += next as usize;
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeClass {
    /// カーソル位置の変化で起きる (通知の受け手と思われる)。
    CursorPos,
    /// 入力そのもので起きる (低レベルフックや raw input と思われる)。
    Input,
    /// 目立った増加なし。
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WakeRow {
    pub pid: u32,
    pub name: String,
    pub quiet_per_sec: f64,
    pub moving_per_sec: f64,
    pub clipped_per_sec: f64,
    pub class: WakeClass,
}

impl WakeRow {
    pub fn delta_moving(&self) -> f64 {
        self.moving_per_sec - self.quiet_per_sec
    }
}

/// 静止時からの増加 (回/秒) で分類する。thr は「増えた」とみなす下限。
/// 閉じ込めても増加の半分以上が残るものは「入力そのもの」、消えるものは「カーソル位置」。
pub fn classify(delta_moving: f64, delta_clipped: f64, thr: f64) -> WakeClass {
    if delta_moving >= thr {
        if delta_clipped >= delta_moving * 0.5 {
            WakeClass::Input
        } else {
            WakeClass::CursorPos
        }
    } else if delta_clipped >= thr {
        WakeClass::Input
    } else {
        WakeClass::None
    }
}

/// 「増えた」とみなす下限: 移動 1 回につき 0.2 回以上、かつ 50 回/秒以上。
pub fn wake_threshold(moves_per_sec: f64) -> f64 {
    (moves_per_sec * 0.2).max(50.0)
}

/// 4 つのスナップショット (静止の前後、移動ありの後、閉じ込めの後) から行を作る。
/// 全部のスナップショットに居るプロセスだけを対象にし、移動ありの増加が大きい順に並べる。
pub fn build_rows(
    s0: &[ProcSnap],
    s1: &[ProcSnap],
    s2: &[ProcSnap],
    s3: &[ProcSnap],
    secs: (f64, f64, f64),
    moves_per_sec: f64,
    exclude_pids: &[u32],
) -> Vec<WakeRow> {
    let map = |s: &[ProcSnap]| -> HashMap<u32, u64> { s.iter().map(|p| (p.pid, p.ctx_switches)).collect() };
    let (m0, m1, m2) = (map(s0), map(s1), map(s2));
    let thr = wake_threshold(moves_per_sec);
    let mut rows = Vec::new();
    for p in s3 {
        // PID 0 (Idle) は空いている CPU の切り替えを数えているだけなので対象外
        if p.pid == 0 || exclude_pids.contains(&p.pid) {
            continue;
        }
        let (Some(&a), Some(&b), Some(&c)) = (m0.get(&p.pid), m1.get(&p.pid), m2.get(&p.pid)) else {
            continue;
        };
        let rate = |from: u64, to: u64, s: f64| (to as f64 - from as f64) / s.max(1e-6);
        let quiet = rate(a, b, secs.0);
        let moving = rate(b, c, secs.1);
        let clipped = rate(c, p.ctx_switches, secs.2);
        rows.push(WakeRow {
            pid: p.pid,
            name: p.name.clone(),
            quiet_per_sec: quiet,
            moving_per_sec: moving,
            clipped_per_sec: clipped,
            // 元から忙しいプロセスは数秒の差分でも大きく揺れるので、静止時の 10% を超える増加だけを見る
            class: classify(moving - quiet, clipped - quiet, thr.max(quiet * 0.1)),
        });
    }
    rows.sort_by(|x, y| y.delta_moving().partial_cmp(&x.delta_moving()).unwrap_or(std::cmp::Ordering::Equal));
    rows
}

/// OS 自身のプロセス (入力の配送や画面合成で必ず動くもの)。受け手の数には数えない。
pub fn is_system_process(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "idle" | "system" | "csrss.exe" | "dwm.exe" | "")
}

/// 受け手と思われるプロセスの数 (OS 自身のプロセスを除く)。
pub fn count_subscribers(rows: &[WakeRow]) -> usize {
    rows.iter().filter(|r| r.class == WakeClass::CursorPos && !is_system_process(&r.name)).count()
}

// ---- ここから API 呼び出し ----

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQuerySystemInformation(class: u32, buf: *mut core::ffi::c_void, len: u32, ret_len: *mut u32) -> i32;
}

const SYSTEM_PROCESS_INFORMATION: u32 = 5;
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC0000004u32 as i32;

/// 全プロセスのコンテキストスイッチ数を取る。管理者権限は不要。
#[cfg(target_pointer_width = "64")]
pub fn snapshot() -> Result<Vec<ProcSnap>, String> {
    let mut len: usize = 0x40_0000;
    loop {
        // 8 バイト境界に揃えるため u64 で確保する
        let mut buf: Vec<u64> = vec![0; len / 8];
        let mut ret: u32 = 0;
        let st = unsafe {
            NtQuerySystemInformation(SYSTEM_PROCESS_INFORMATION, buf.as_mut_ptr().cast(), (buf.len() * 8) as u32, &mut ret)
        };
        if st == 0 {
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), buf.len() * 8) };
            return Ok(parse_process_info(bytes, buf.as_ptr() as u64));
        }
        if st != STATUS_INFO_LENGTH_MISMATCH || len > 0x1000_0000 {
            return Err(format!("NtQuerySystemInformation が失敗した: 0x{:08X}", st as u32));
        }
        len = ret as usize + 0x10_0000;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 試験用のバッファを組み立てる。
    fn entry(pid: u64, name: &str, ctx: &[u32], last: bool, base: u64, at: usize) -> Vec<u8> {
        let name16: Vec<u8> = name.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        let threads_end = OFF_THREADS + ctx.len() * THREAD_SIZE;
        let total = (threads_end + name16.len() + 2 + 7) & !7;
        let mut b = vec![0u8; total];
        if !last {
            b[0..4].copy_from_slice(&(total as u32).to_le_bytes());
        }
        b[4..8].copy_from_slice(&(ctx.len() as u32).to_le_bytes());
        b[OFF_NAME_LEN..OFF_NAME_LEN + 2].copy_from_slice(&(name16.len() as u16).to_le_bytes());
        if !name.is_empty() {
            let ptr = base + (at + threads_end) as u64;
            b[OFF_NAME_PTR..OFF_NAME_PTR + 8].copy_from_slice(&ptr.to_le_bytes());
            b[threads_end..threads_end + name16.len()].copy_from_slice(&name16);
        }
        b[OFF_PID..OFF_PID + 8].copy_from_slice(&pid.to_le_bytes());
        for (i, c) in ctx.iter().enumerate() {
            let o = OFF_THREADS + i * THREAD_SIZE + OFF_THREAD_CTX;
            b[o..o + 4].copy_from_slice(&c.to_le_bytes());
        }
        b
    }

    #[test]
    fn parses_synthetic_buffer() {
        let base = 0x7000_0000u64;
        let mut buf = entry(0, "", &[10, 20], false, base, 0);
        let at = buf.len();
        buf.extend(entry(1234, "slack.exe", &[100, 200, 4_000_000_000], false, base, at));
        let at = buf.len();
        buf.extend(entry(5678, "受け手.exe", &[], true, base, at));
        let v = parse_process_info(&buf, base);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0], ProcSnap { pid: 0, name: "Idle".into(), threads: 2, ctx_switches: 30 });
        assert_eq!(v[1].name, "slack.exe");
        assert_eq!(v[1].ctx_switches, 4_000_000_300);
        assert_eq!((v[2].pid, v[2].name.as_str(), v[2].ctx_switches), (5678, "受け手.exe", 0));
    }

    #[test]
    fn truncated_buffer_does_not_panic() {
        let base = 0x1000u64;
        let buf = entry(42, "a.exe", &[1, 2, 3], true, base, 0);
        for cut in [0, 8, 0x60, OFF_THREADS + 10, buf.len() - 1] {
            let _ = parse_process_info(&buf[..cut], base);
        }
        assert!(parse_process_info(&[], base).is_empty());
    }

    #[test]
    fn classification() {
        let thr = wake_threshold(1000.0);
        assert_eq!(thr, 200.0);
        assert_eq!(wake_threshold(125.0), 50.0);
        // 移動で増え、閉じ込めると消える: 通知の受け手
        assert_eq!(classify(2400.0, 30.0, thr), WakeClass::CursorPos);
        // 閉じ込めても残る: 入力そのもの
        assert_eq!(classify(2400.0, 2300.0, thr), WakeClass::Input);
        assert_eq!(classify(2400.0, 1200.0, thr), WakeClass::Input);
        // 閉じ込めたときだけ増える場合も入力側
        assert_eq!(classify(10.0, 900.0, thr), WakeClass::Input);
        assert_eq!(classify(150.0, 10.0, thr), WakeClass::None);
        assert_eq!(classify(-500.0, -400.0, thr), WakeClass::None);
    }

    fn snap(v: &[(u32, &str, u64)]) -> Vec<ProcSnap> {
        v.iter().map(|&(pid, n, c)| ProcSnap { pid, name: n.into(), threads: 1, ctx_switches: c }).collect()
    }

    #[test]
    fn rows_are_built_sorted_and_counted() {
        let s0 = snap(&[(1, "sub.exe", 0), (2, "hook.exe", 0), (3, "idle.exe", 0), (4, "dwm.exe", 0), (9, "self.exe", 0)]);
        let s1 = snap(&[(1, "sub.exe", 20), (2, "hook.exe", 20), (3, "idle.exe", 20), (4, "dwm.exe", 200), (9, "self.exe", 0)]);
        let s2 = snap(&[(1, "sub.exe", 5020), (2, "hook.exe", 2020), (3, "idle.exe", 40), (4, "dwm.exe", 4200), (9, "self.exe", 90000), (7, "new.exe", 5)]);
        let s3 = snap(&[(1, "sub.exe", 5060), (2, "hook.exe", 4020), (3, "idle.exe", 60), (4, "dwm.exe", 4400), (9, "self.exe", 180000), (7, "new.exe", 9)]);
        let rows = build_rows(&s0, &s1, &s2, &s3, (2.0, 2.0, 2.0), 1000.0, &[9]);
        // 途中で現れた new.exe と除外した self.exe は入らない
        assert_eq!(rows.iter().map(|r| r.pid).collect::<Vec<_>>(), vec![1, 4, 2, 3]);
        assert_eq!(rows[0].class, WakeClass::CursorPos);
        assert!((rows[0].delta_moving() - 2490.0).abs() < 1e-9);
        assert_eq!(rows[1].class, WakeClass::CursorPos); // dwm は分類上は位置側だが数えない
        assert_eq!(rows[2].class, WakeClass::Input);
        assert_eq!(rows[3].class, WakeClass::None);
        assert_eq!(count_subscribers(&rows), 1);
    }

    #[test]
    fn busy_process_needs_relative_increase() {
        // 静止時 40000 回/秒のプロセスが +700 回/秒: 揺れの範囲として扱う
        let s0 = snap(&[(1, "busy.exe", 0)]);
        let s1 = snap(&[(1, "busy.exe", 80_000)]);
        let s2 = snap(&[(1, "busy.exe", 161_400)]);
        let s3 = snap(&[(1, "busy.exe", 241_400)]);
        let rows = build_rows(&s0, &s1, &s2, &s3, (2.0, 2.0, 2.0), 1000.0, &[]);
        assert_eq!(rows[0].class, WakeClass::None);
    }

    #[test]
    fn real_snapshot_contains_this_process() {
        let v = snapshot().unwrap();
        let me = std::process::id();
        let p = v.iter().find(|p| p.pid == me).expect("自分のプロセスが見つからない");
        assert!(p.threads >= 1);
        assert!(p.name.to_ascii_lowercase().ends_with(".exe"));
        assert!(v.len() > 10);
    }
}
