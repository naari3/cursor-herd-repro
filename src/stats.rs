//! 集計ロジック (API 呼び出しを含まない純粋な計算)。

/// 1 フレームぶんの記録。時間はすべてナノ秒。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameRec {
    /// フレーム時間 (このフレームの開始から次のフレームの開始まで)。
    /// vsync 方式では 16.67ms の整数倍 (予定された境界どうしの差)。
    pub frame_ns: u64,
    /// メッセージ処理 (取り出し + ウィンドウプロシージャ + 中央戻し) にかかった時間。
    pub pump_ns: u64,
    /// メッセージ処理 + ゲーム相当の CPU 仕事の合計。
    pub work_ns: u64,
    /// 次のフレーム開始までの余裕 (待ち時間)。間に合わなかった分は含まない。
    pub slack_ns: u64,
    /// このフレームで取り出したメッセージ数 (全種類)。
    pub msgs: u32,
    /// マウスのメッセージ数 (WM_INPUT + WM_MOUSEMOVE)。
    pub mouse_msgs: u32,
    /// WM_INPUT の数。
    pub raw_msgs: u32,
    /// キーのメッセージ数。
    pub key_msgs: u32,
    /// 計測対象の win32k 呼び出し回数。
    pub calls: u32,
}

/// 小さい順に並んだ列から分位点を取る (floor((n-1)*p) 番目。既存の PowerShell 集計と同じ取り方)。
pub fn percentile_sorted(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * p.clamp(0.0, 1.0)).floor() as usize;
    sorted[idx]
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Dist {
    pub n: usize,
    pub median: u64,
    pub p95: u64,
    pub p99: u64,
    pub max: u64,
}

pub fn dist(values: &mut [u64]) -> Dist {
    values.sort_unstable();
    Dist {
        n: values.len(),
        median: percentile_sorted(values, 0.5),
        p95: percentile_sorted(values, 0.95),
        p99: percentile_sorted(values, 0.99),
        max: values.last().copied().unwrap_or(0),
    }
}

/// 余裕のある待ち (slack >= slack_thr) が入ったフレームの終わりを区切りとし、
/// 区切りどうしの間隔を返す。README #105 の「詰まり」と同じ考え方:
/// 余裕の無いフレームが続くと区切りが出ないので、間隔が長くなる。
pub fn slack_intervals(frames: &[FrameRec], slack_thr_ns: u64) -> Vec<u64> {
    let mut out = Vec::new();
    let mut acc: u64 = 0;
    let mut seen_boundary = false;
    for f in frames {
        acc += f.frame_ns;
        if f.slack_ns >= slack_thr_ns {
            // 最初の区切りより前の部分は、始点が区切りではないので捨てる
            if seen_boundary {
                out.push(acc);
            }
            seen_boundary = true;
            acc = 0;
        }
    }
    out
}

pub const MS: u64 = 1_000_000;
/// 33.4ms (60Hz の 2 フレーム分を少し超える値。PresentMon 側の集計と同じしきい値)。
pub const OVER33_NS: u64 = 33_400_000;
/// 50.1ms (3 フレーム分を少し超える値。量子化されたフレーム時間でちょうど 3 周期の場合を含めないため)。
pub const OVER50_NS: u64 = 50_100_000;
pub const SLACK_THR_NS: u64 = 2 * MS;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub frames: usize,
    /// マウスかキーのメッセージが 1 件以上あったフレーム数。
    pub active_frames: usize,
    /// フレーム時間の分布 (入力ありのフレームのみ)。
    pub frame: Dist,
    /// メッセージ処理 + CPU 仕事の分布 (入力ありのフレームのみ)。
    pub work: Dist,
    /// メッセージ処理時間の分布 (入力ありのフレームのみ)。
    pub pump: Dist,
    /// 境界を 1 回以上逃したフレーム数 (フレーム時間が 1.5 周期以上、全フレーム対象)。
    pub late: usize,
    /// フレーム時間が 33.4ms を超えたフレーム数 (全フレーム対象)。
    pub over33: usize,
    /// 余裕の無い状態が 33.4ms を超えて続いた回数 (詰まり)。
    pub stalls33: usize,
    /// 同じく 50.1ms 超 (3 フレーム分を超えて続いた回数)。
    pub stalls50: usize,
    /// 入力ありのフレーム 1 枚あたりの平均メッセージ数。
    pub msgs_per_active_frame: f64,
    pub mouse_msgs_per_active_frame: f64,
    pub key_msgs_total: u64,
    pub raw_msgs_total: u64,
    pub calls_per_active_frame: f64,
    /// 計測した区間の長さ (フレーム時間の合計)。
    pub total_ns: u64,
}

pub fn summarize(frames: &[FrameRec], period_ns: u64) -> Summary {
    let active: Vec<&FrameRec> = frames
        .iter()
        .filter(|f| f.mouse_msgs + f.key_msgs > 0)
        .collect();
    let mut ft: Vec<u64> = active.iter().map(|f| f.frame_ns).collect();
    let mut wk: Vec<u64> = active.iter().map(|f| f.work_ns).collect();
    let mut pm: Vec<u64> = active.iter().map(|f| f.pump_ns).collect();
    let intervals = slack_intervals(frames, SLACK_THR_NS);
    let n_active = active.len().max(1) as f64;
    Summary {
        frames: frames.len(),
        active_frames: active.len(),
        frame: dist(&mut ft),
        work: dist(&mut wk),
        pump: dist(&mut pm),
        late: frames
            .iter()
            .filter(|f| f.frame_ns >= period_ns + period_ns / 2)
            .count(),
        over33: frames.iter().filter(|f| f.frame_ns > OVER33_NS).count(),
        stalls33: intervals.iter().filter(|&&v| v > OVER33_NS).count(),
        stalls50: intervals.iter().filter(|&&v| v > OVER50_NS).count(),
        msgs_per_active_frame: active.iter().map(|f| f.msgs as f64).sum::<f64>() / n_active,
        mouse_msgs_per_active_frame: active.iter().map(|f| f.mouse_msgs as f64).sum::<f64>()
            / n_active,
        key_msgs_total: frames.iter().map(|f| f.key_msgs as u64).sum(),
        raw_msgs_total: frames.iter().map(|f| f.raw_msgs as u64).sum(),
        calls_per_active_frame: active.iter().map(|f| f.calls as f64).sum::<f64>() / n_active,
        total_ns: frames.iter().map(|f| f.frame_ns).sum(),
    }
}

/// フレームの進め方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pacing {
    /// 16.67ms の境界に量子化する。間に合わなければ次の境界まで待つ (vsync 相当)。
    Vsync,
    /// 間に合わなければ待たずに次のフレームを始める (フレーム上限だけの場合に相当)。
    Limit,
}

/// 仕事が終わった時刻から、次のフレームの開始時刻を決める。
/// 戻り値は (次の開始時刻, 余裕)。時刻は任意の起点からのナノ秒。
pub fn next_frame_start(start_ns: u64, work_end_ns: u64, period_ns: u64, pacing: Pacing) -> (u64, u64) {
    let target = start_ns + period_ns;
    if work_end_ns <= target {
        return (target, target - work_end_ns);
    }
    match pacing {
        Pacing::Limit => (work_end_ns, 0),
        Pacing::Vsync => {
            let over = work_end_ns - start_ns;
            // 仕事の終わりより後で最初に来る境界
            let k = over.div_ceil(period_ns);
            let next = start_ns + k * period_ns;
            (next, next - work_end_ns)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: u64 = 16_666_667;

    fn fr(frame_ms: f64, slack_ms: f64, mouse: u32) -> FrameRec {
        FrameRec {
            frame_ns: (frame_ms * 1e6) as u64,
            slack_ns: (slack_ms * 1e6) as u64,
            pump_ns: 1_000_000,
            work_ns: 6_000_000,
            msgs: mouse,
            mouse_msgs: mouse,
            raw_msgs: mouse,
            key_msgs: 0,
            calls: mouse * 3,
        }
    }

    #[test]
    fn percentile_matches_floor_rule() {
        let v: Vec<u64> = (1..=100).collect();
        assert_eq!(percentile_sorted(&v, 0.5), 50);
        assert_eq!(percentile_sorted(&v, 0.95), 95);
        assert_eq!(percentile_sorted(&v, 0.99), 99);
        assert_eq!(percentile_sorted(&v, 1.0), 100);
        assert_eq!(percentile_sorted(&[], 0.5), 0);
        assert_eq!(percentile_sorted(&[7], 0.99), 7);
    }

    #[test]
    fn dist_sorts_input() {
        let mut v = vec![5, 1, 9, 3];
        let d = dist(&mut v);
        assert_eq!((d.n, d.median, d.max), (4, 3, 9));
    }

    #[test]
    fn next_start_on_time() {
        assert_eq!(next_frame_start(0, 6_000_000, P, Pacing::Vsync), (P, P - 6_000_000));
        assert_eq!(next_frame_start(0, 6_000_000, P, Pacing::Limit), (P, P - 6_000_000));
    }

    #[test]
    fn next_start_late_vsync_waits_for_next_boundary() {
        let (next, slack) = next_frame_start(0, 20_000_000, P, Pacing::Vsync);
        assert_eq!(next, 2 * P);
        assert_eq!(slack, 2 * P - 20_000_000);
        // 2 周期を超えたら 3 周期目の境界
        let (next, _) = next_frame_start(1000, 1000 + 2 * P + 1, P, Pacing::Vsync);
        assert_eq!(next, 1000 + 3 * P);
        // ちょうど境界に終わった場合はその境界
        let (next, slack) = next_frame_start(0, 2 * P, P, Pacing::Vsync);
        assert_eq!((next, slack), (2 * P, 0));
    }

    #[test]
    fn next_start_late_limit_starts_immediately() {
        assert_eq!(next_frame_start(0, 20_000_000, P, Pacing::Limit), (20_000_000, 0));
    }

    #[test]
    fn stalls_need_consecutive_frames_without_slack() {
        // 余裕あり 4 枚: 間隔はすべて 1 周期
        let ok = vec![fr(16.667, 9.0, 17); 4];
        assert_eq!(slack_intervals(&ok, SLACK_THR_NS), vec![16_667_000; 3]);
        // 余裕なしが 1 枚はさまる: 間隔 33.33ms、33.4ms は超えない
        let one = vec![fr(16.667, 9.0, 17), fr(16.667, 0.5, 17), fr(16.667, 9.0, 17)];
        let s = summarize(&one, P);
        assert_eq!((s.stalls33, s.stalls50), (0, 0));
        // 余裕なしが 2 枚続く: 間隔 50ms で詰まり 1 回 (50ms 超には数えない)
        let two = vec![
            fr(16.667, 9.0, 17),
            fr(16.667, 0.0, 17),
            fr(16.667, 1.0, 17),
            fr(16.667, 9.0, 17),
        ];
        let s = summarize(&two, P);
        assert_eq!((s.stalls33, s.stalls50), (1, 0));
        // 境界を逃したフレーム (33.33ms) の後も余裕が無い: 間隔 66.7ms
        let miss = vec![
            fr(16.667, 9.0, 17),
            fr(33.333, 0.3, 40),
            fr(16.667, 1.9, 17),
            fr(16.667, 9.0, 17),
        ];
        let s = summarize(&miss, P);
        assert_eq!((s.stalls33, s.stalls50, s.late, s.over33), (1, 1, 1, 0));
    }

    #[test]
    fn leading_part_before_first_boundary_is_dropped() {
        let v = vec![fr(50.0, 0.0, 1), fr(16.667, 9.0, 1), fr(16.667, 9.0, 1)];
        assert_eq!(slack_intervals(&v, SLACK_THR_NS), vec![16_667_000]);
    }

    #[test]
    fn summary_uses_active_frames_for_distributions() {
        let mut v = vec![fr(16.667, 9.0, 0); 10]; // 入力なし
        v.push(fr(50.0, 5.0, 30));
        v.push(fr(16.667, 9.0, 10));
        let s = summarize(&v, P);
        assert_eq!(s.frames, 12);
        assert_eq!(s.active_frames, 2);
        assert_eq!(s.frame.max, 50_000_000);
        assert_eq!(s.over33, 1);
        assert_eq!(s.late, 1);
        assert!((s.msgs_per_active_frame - 20.0).abs() < 1e-9);
        assert!((s.calls_per_active_frame - 60.0).abs() < 1e-9);
        assert_eq!(s.raw_msgs_total, 40);
    }

    #[test]
    fn empty_summary_does_not_panic() {
        let s = summarize(&[], P);
        assert_eq!(s.frames, 0);
        assert_eq!(s.frame.p95, 0);
    }
}
