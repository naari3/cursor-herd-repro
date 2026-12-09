//! 記録した軌跡 (mousetrace / keytrace) の読み込みと、再生用の展開。
//! 形式は diagnostics の measure-mc-input-ab.ps1 -RecordMouse が出すもの。
//!   mousetrace: QPC ms <TAB> dx <TAB> dy   (約 140 行/秒、移動量は合算済み)
//!   keytrace:   QPC ms <TAB> スキャンコード <TAB> 0=押下 / 1=解放

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MouseSample {
    pub t_ms: f64,
    pub dx: i32,
    pub dy: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeySample {
    pub t_ms: f64,
    pub scan: u16,
    pub up: bool,
}

/// 再生時に送る 1 回分の移動。due_ms は再生開始からの時刻。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubMove {
    pub due_ms: f64,
    pub dx: i32,
    pub dy: i32,
}

/// 再生時に送る 1 回分のキー操作。due_ms は再生開始からの時刻。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyEvent {
    pub due_ms: f64,
    pub scan: u16,
    pub up: bool,
}

pub fn parse_mouse_trace(text: &str) -> Result<Vec<MouseSample>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut it = line.split('\t');
        let err = || format!("mousetrace {} 行目を読めない: {line}", i + 1);
        let t = it.next().and_then(|s| s.trim().parse::<f64>().ok()).ok_or_else(err)?;
        let dx = it.next().and_then(|s| s.trim().parse::<i32>().ok()).ok_or_else(err)?;
        let dy = it.next().and_then(|s| s.trim().parse::<i32>().ok()).ok_or_else(err)?;
        out.push(MouseSample { t_ms: t, dx, dy });
    }
    Ok(out)
}

pub fn parse_key_trace(text: &str) -> Result<Vec<KeySample>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut it = line.split('\t');
        let err = || format!("keytrace {} 行目を読めない: {line}", i + 1);
        let t = it.next().and_then(|s| s.trim().parse::<f64>().ok()).ok_or_else(err)?;
        let scan = it.next().and_then(|s| s.trim().parse::<u16>().ok()).ok_or_else(err)?;
        let up = it.next().and_then(|s| s.trim().parse::<u8>().ok()).ok_or_else(err)?;
        out.push(KeySample { t_ms: t, scan, up: up == 1 });
    }
    Ok(out)
}

/// 記録 (約 140 回/秒の合算値) を 1ms 刻みの移動に展開する (McDrive.StartReplay と同じ規則)。
/// - 各行の移動量を、直前の行からの間隔 dt に 1ms 刻みで均等に割り振る (端数は後ろへ寄せる)
/// - 間隔が 50ms を超える部分は静止として扱い、その行の移動量は末尾で 1 回にまとめて送る
/// - 0 の移動は送らない
/// - limit_ms を超えたところで打ち切る
pub fn expand_mouse_trace(samples: &[MouseSample], limit_ms: f64) -> Vec<SubMove> {
    let mut out = Vec::new();
    if samples.len() < 2 {
        return out;
    }
    let base = samples[0].t_ms;
    for i in 1..samples.len() {
        let dt = samples[i].t_ms - samples[i - 1].t_ms;
        let t_start = samples[i - 1].t_ms - base;
        if samples[i].t_ms - base > limit_ms {
            break;
        }
        let gap = dt > 50.0;
        let k = if gap { 1 } else { (dt.round() as i64).max(1) };
        let seg_start = if gap { samples[i].t_ms - base - 1.0 } else { t_start };
        let span = if gap { 1.0 } else { dt };
        let (mut rem_x, mut rem_y) = (samples[i].dx, samples[i].dy);
        for j in 0..k {
            let due = seg_start + (j + 1) as f64 * span / k as f64;
            let left = (k - j) as i32;
            let (sx, sy) = (rem_x / left, rem_y / left);
            rem_x -= sx;
            rem_y -= sy;
            if sx == 0 && sy == 0 {
                continue;
            }
            out.push(SubMove { due_ms: due, dx: sx, dy: sy });
        }
    }
    out
}

/// キーの記録を、マウス記録の先頭時刻 (base_ms) からの相対時刻に直す。
/// 基準より前のものは捨て、limit_ms を超えたところで打ち切る。
pub fn schedule_keys(keys: &[KeySample], base_ms: f64, limit_ms: f64) -> Vec<KeyEvent> {
    let mut out = Vec::new();
    for k in keys {
        let rel = k.t_ms - base_ms;
        if rel < 0.0 {
            continue;
        }
        if rel > limit_ms {
            break;
        }
        out.push(KeyEvent { due_ms: rel, scan: k.scan, up: k.up });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tab_separated_lines() {
        let m = parse_mouse_trace("700896419.256\t1\t-1\r\n700896431.737\t314\t-277\n\n").unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[1], MouseSample { t_ms: 700896431.737, dx: 314, dy: -277 });
        let k = parse_key_trace("700898020.538\t29\t0\n700898274.354\t17\t1\n").unwrap();
        assert_eq!(k[0], KeySample { t_ms: 700898020.538, scan: 29, up: false });
        assert!(k[1].up);
        assert!(parse_mouse_trace("abc\t1\t2").is_err());
        assert!(parse_key_trace("1.0\t17").is_err());
    }

    #[test]
    fn expansion_preserves_total_and_spreads_over_interval() {
        let s = vec![
            MouseSample { t_ms: 1000.0, dx: 1, dy: -1 },
            MouseSample { t_ms: 1010.0, dx: 103, dy: -47 },
            MouseSample { t_ms: 1017.4, dx: 20, dy: 0 },
        ];
        let out = expand_mouse_trace(&s, 10_000.0);
        // 先頭の行は基準なので送らない。2 行目は 10 分割、3 行目は 7 分割
        assert_eq!(out.len(), 17);
        assert_eq!(out.iter().map(|m| m.dx).sum::<i32>(), 123);
        assert_eq!(out.iter().map(|m| m.dy).sum::<i32>(), -47);
        assert!((out[0].due_ms - 1.0).abs() < 1e-9);
        assert!((out[9].due_ms - 10.0).abs() < 1e-9);
        assert!((out[16].due_ms - 17.4).abs() < 1e-9);
        assert!(out.windows(2).all(|w| w[0].due_ms <= w[1].due_ms));
    }

    #[test]
    fn long_gap_is_stillness_then_one_move() {
        let s = vec![
            MouseSample { t_ms: 0.0, dx: 0, dy: 0 },
            MouseSample { t_ms: 300.0, dx: 9, dy: 3 },
        ];
        let out = expand_mouse_trace(&s, 10_000.0);
        assert_eq!(out, vec![SubMove { due_ms: 300.0, dx: 9, dy: 3 }]);
    }

    #[test]
    fn zero_sub_moves_are_skipped_and_limit_applies() {
        let s = vec![
            MouseSample { t_ms: 0.0, dx: 0, dy: 0 },
            MouseSample { t_ms: 10.0, dx: 3, dy: 0 },
            MouseSample { t_ms: 20.0, dx: 100, dy: 0 },
        ];
        let out = expand_mouse_trace(&s, 15.0);
        // 3 を 10 分割: 最後の 3 回だけ 1 ずつ。2 行目以降は上限で打ち切り
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(|m| m.dx == 1));
        assert!(expand_mouse_trace(&s[..1], 100.0).is_empty());
    }

    #[test]
    fn keys_are_rebased_and_limited() {
        let k = vec![
            KeySample { t_ms: 90.0, scan: 17, up: false },
            KeySample { t_ms: 150.0, scan: 17, up: false },
            KeySample { t_ms: 190.0, scan: 17, up: true },
            KeySample { t_ms: 900.0, scan: 30, up: false },
        ];
        let out = schedule_keys(&k, 100.0, 500.0);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], KeyEvent { due_ms: 50.0, scan: 17, up: false });
        assert!(out[1].up);
    }
}
