//! 結果の整形と、傾向の読み取り (純粋な処理)。

use crate::stats::{Dist, Summary};
use crate::subscriber::HerdReport;

/// 1 条件ぶんの結果。
#[derive(Clone, Debug, Default)]
pub struct CondResult {
    pub index: usize,
    pub n: u32,
    pub summary: Summary,
    /// win32k 呼び出し 1 回あたりの時間 (ns、全種類まとめて)。
    pub call: Dist,
    /// 種類別 (名前、分布)。
    pub per_kind: Vec<(String, Dist)>,
    pub herd: HerdReport,
    pub moves_sent: u64,
    pub moving_secs: f64,
    pub taps_sent: u64,
    /// カーソルがクライアント領域に閉じ込められた状態で終わったか。
    pub clip_ok: bool,
    pub aborted: bool,
}

impl CondResult {
    /// 動かしている間の合成マウス移動の回数/秒。
    pub fn inject_rate(&self) -> f64 {
        if self.moving_secs > 0.0 { self.moves_sent as f64 / self.moving_secs } else { 0.0 }
    }
    /// 計測区間全体での WM_INPUT の回数/秒。
    pub fn raw_rate(&self) -> f64 {
        let s = self.summary.total_ns as f64 / 1e9;
        if s > 0.0 { self.summary.raw_msgs_total as f64 / s } else { 0.0 }
    }
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}
fn us(ns: u64) -> f64 {
    ns as f64 / 1e3
}

pub const TABLE_HEADER: &str = "  N |  p50   p95   p99    max | work95 pump50 pump95 | late >33.4 stall stall50 | msg/f call/f | c50us  c95us  c99us | notif/s peak/s notif_total";

pub const TABLE_LEGEND: &str = "\
  N            = 受け手 (空の子プロセス) の数
  p50..max     = フレーム時間 ms (入力のあったフレームのみ。vsync 方式では 16.67ms の整数倍)
  work95       = メッセージ処理 + CPU 仕事の p95 ms (量子化されない値。受け手の影響はここに連続的に出る)
  pump50/95    = メッセージ処理時間の中央値 / p95 ms
  late         = 16.67ms の境界を逃したフレーム数
  >33.4        = フレーム時間が 33.4ms を超えたフレーム数
  stall        = 詰まり (2ms 以上の余裕が無いまま 33.4ms を超えて続いた回数)、stall50 は 50.1ms 超 (3 フレーム分を超えたもの)
  msg/f call/f = 入力のあったフレーム 1 枚あたりのメッセージ数 / 計測対象の win32k 呼び出し回数
  c50..c99us   = win32k 呼び出し 1 回あたりの時間 us
  notif/s      = 受け手 1 個が 1 秒あたりに受けたカーソル通知 (登録していた時間の平均。静止区間を含む)
  peak/s       = 受け手 1 個が受けたカーソル通知の、最も多かった 1 秒の数 (動かしている間の通知レートの目安)
  notif_total  = 全部の受け手が受けたカーソル通知の合計";

pub fn table_row(r: &CondResult) -> String {
    let s = &r.summary;
    format!(
        "{:>3} | {:>5.1} {:>5.1} {:>5.1} {:>6.1} | {:>6.2} {:>6.2} {:>6.2} | {:>4} {:>5} {:>5} {:>7} | {:>5.1} {:>6.1} | {:>5.1} {:>6.1} {:>6.1} | {:>7.0} {:>6.0} {:>11}{}",
        r.n,
        ms(s.frame.median),
        ms(s.frame.p95),
        ms(s.frame.p99),
        ms(s.frame.max),
        ms(s.work.p95),
        ms(s.pump.median),
        ms(s.pump.p95),
        s.late,
        s.over33,
        s.stalls33,
        s.stalls50,
        s.msgs_per_active_frame,
        s.calls_per_active_frame,
        us(r.call.median),
        us(r.call.p95),
        us(r.call.p99),
        r.herd.cursor_per_sub_per_sec,
        r.herd.peak_per_sub_per_sec,
        r.herd.cursor_events_total,
        if r.aborted { "  (中断)" } else { "" },
    )
}

pub fn input_row(r: &CondResult) -> String {
    format!(
        "{:>3} | 合成移動 {:>7} 回 / 動かした {:>5.1} 秒 = {:>6.0} 回/秒 | WM_INPUT {:>7} 件 ({:>6.0} 件/秒、静止区間を含む) | キー: タップ {:>4} 回、メッセージ {:>4} 件 | 受け手 {}/{} 個が報告 | 閉じ込め {}",
        r.n,
        r.moves_sent,
        r.moving_secs,
        r.inject_rate(),
        r.summary.raw_msgs_total,
        r.raw_rate(),
        r.taps_sent,
        r.summary.key_msgs_total,
        r.herd.reported,
        r.herd.requested,
        if r.clip_ok { "有効" } else { "外れていた" },
    )
}

pub fn kind_rows(r: &CondResult) -> Vec<String> {
    r.per_kind
        .iter()
        .filter(|(_, d)| d.n > 0)
        .map(|(name, d)| {
            format!(
                "      {:<30} {:>8} 回  中央値 {:>7.1}us  p95 {:>7.1}us  p99 {:>7.1}us  最大 {:>8.1}us",
                name,
                d.n,
                us(d.median),
                us(d.p95),
                us(d.p99),
                us(d.max)
            )
        })
        .collect()
}

pub const CSV_HEADER: &str = "time,label,os_build,cpu,logical_cores,uptime_h,index,n_subscribers,frames,active_frames,total_s,\
frame_p50_ms,frame_p95_ms,frame_p99_ms,frame_max_ms,work_p50_ms,work_p95_ms,work_p99_ms,work_max_ms,\
pump_p50_ms,pump_p95_ms,pump_p99_ms,pump_max_ms,late,over33,stalls33,stalls50,msgs_per_frame,mouse_msgs_per_frame,calls_per_frame,\
call_p50_us,call_p95_us,call_p99_us,call_max_us,moves_sent,moving_s,inject_per_s,wm_input,wm_input_per_s,key_taps,key_msgs,\
subs_reported,notif_total,cursor_notif_total,cursor_notif_per_sub_per_s,cursor_notif_peak_per_sub_per_s,clip_ok,aborted,settings";

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

pub struct CsvContext<'a> {
    pub time: &'a str,
    pub label: &'a str,
    pub os_build: &'a str,
    pub cpu: &'a str,
    pub logical_cores: u32,
    pub uptime_hours: f64,
    pub settings: &'a str,
}

pub fn csv_row(c: &CsvContext, r: &CondResult) -> String {
    let s = &r.summary;
    let d = |d: &Dist| format!("{:.3},{:.3},{:.3},{:.3}", ms(d.median), ms(d.p95), ms(d.p99), ms(d.max));
    format!(
        "{},{},{},{},{},{:.1},{},{},{},{},{:.2},{},{},{},{},{},{},{},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{},{:.2},{:.1},{},{:.1},{},{},{},{},{},{:.1},{:.1},{},{},{}",
        csv_escape(c.time),
        csv_escape(c.label),
        csv_escape(c.os_build),
        csv_escape(c.cpu),
        c.logical_cores,
        c.uptime_hours,
        r.index,
        r.n,
        s.frames,
        s.active_frames,
        s.total_ns as f64 / 1e9,
        d(&s.frame),
        d(&s.work),
        d(&s.pump),
        s.late,
        s.over33,
        s.stalls33,
        s.stalls50,
        s.msgs_per_active_frame,
        s.mouse_msgs_per_active_frame,
        s.calls_per_active_frame,
        us(r.call.median),
        us(r.call.p95),
        us(r.call.p99),
        us(r.call.max),
        r.moves_sent,
        r.moving_secs,
        r.inject_rate(),
        s.raw_msgs_total,
        r.raw_rate(),
        r.taps_sent,
        s.key_msgs_total,
        r.herd.reported,
        r.herd.events_total,
        r.herd.cursor_events_total,
        r.herd.cursor_per_sub_per_sec,
        r.herd.peak_per_sub_per_sec,
        r.clip_ok,
        r.aborted,
        csv_escape(c.settings),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trend {
    /// どの隣どうしも増えている。
    Increasing,
    /// 減ってはいないが、同じ値の所がある。
    NonDecreasing,
    /// 途中で減っている。
    NotMonotonic,
    /// 比べるものが足りない。
    TooFew,
}

pub fn trend(values: &[f64]) -> Trend {
    if values.len() < 2 {
        return Trend::TooFew;
    }
    if values.windows(2).all(|w| w[1] > w[0]) {
        Trend::Increasing
    } else if values.windows(2).all(|w| w[1] >= w[0]) {
        Trend::NonDecreasing
    } else {
        Trend::NotMonotonic
    }
}

/// 掃引の並びを「受け手が増えていく前半」と「最初と同じ数に戻した最後の 1 回」に分ける。
/// 戻り値は (前半の添字, 戻しの添字)。前半は、受け手の数が直前より増えている間だけ続く。
pub fn split_sweep(counts: &[u32]) -> (Vec<usize>, Option<usize>) {
    let mut ramp = Vec::new();
    for (i, &n) in counts.iter().enumerate() {
        match ramp.last() {
            None => ramp.push(i),
            Some(&j) if n > counts[j] => ramp.push(i),
            _ => break,
        }
    }
    let last = counts.len().saturating_sub(1);
    let back = (counts.len() >= 2 && !ramp.contains(&last) && counts[last] == counts[0]).then_some(last);
    (ramp, back)
}

/// 1 つの指標について、受け手の数に沿った動きを 1 行で述べる (観察の記述であり、原因の判定ではない)。
pub fn describe_metric(name: &str, unit: &str, counts: &[u32], values: &[f64]) -> String {
    let (ramp, back) = split_sweep(counts);
    let vals: Vec<f64> = ramp.iter().map(|&i| values[i]).collect();
    let seq = ramp
        .iter()
        .map(|&i| format!("N={} で {:.2}{}", counts[i], values[i], unit))
        .collect::<Vec<_>>()
        .join(" → ");
    let t = match trend(&vals) {
        Trend::Increasing => "受け手の数に沿って増えた",
        Trend::NonDecreasing => "減ってはいないが、差の出ていない所がある",
        Trend::NotMonotonic => "受け手の数に沿っていない",
        Trend::TooFew => "比べる条件が足りない",
    };
    let back_text = match back {
        Some(b) if vals.len() >= 2 => {
            let (first, peak, v) = (vals[0], vals[vals.len() - 1], values[b]);
            let state = if peak <= first {
                "最初と最大に差が無いので、戻ったかどうかは言えない"
            } else if v <= first + (peak - first) * 0.25 {
                "最初の水準の近くまで戻った"
            } else if v < peak {
                "下がったが、最初の水準までは戻っていない"
            } else {
                "戻っていない"
            };
            format!("。最後の N={} は {:.2}{} ({})", counts[b], v, unit, state)
        }
        _ => String::new(),
    };
    format!("  {name}: {seq} ({t}){back_text}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trends() {
        assert_eq!(trend(&[1.0, 2.0, 3.0]), Trend::Increasing);
        assert_eq!(trend(&[1.0, 1.0, 3.0]), Trend::NonDecreasing);
        assert_eq!(trend(&[1.0, 3.0, 2.0]), Trend::NotMonotonic);
        assert_eq!(trend(&[1.0]), Trend::TooFew);
    }

    #[test]
    fn sweep_split() {
        assert_eq!(split_sweep(&[0, 5, 10, 20, 0]), (vec![0, 1, 2, 3], Some(4)));
        assert_eq!(split_sweep(&[0, 15]), (vec![0, 1], None));
        assert_eq!(split_sweep(&[0, 15, 5]), (vec![0, 1], None));
        assert_eq!(split_sweep(&[0, 0]), (vec![0], Some(1)));
        assert_eq!(split_sweep(&[7]), (vec![0], None));
        assert_eq!(split_sweep(&[]), (vec![], None));
    }

    #[test]
    fn description_mentions_trend_and_return() {
        let c = [0, 5, 10, 20, 0];
        let s = describe_metric("work p95", "ms", &c, &[6.0, 7.0, 9.0, 14.0, 6.2]);
        assert!(s.contains("受け手の数に沿って増えた"), "{s}");
        assert!(s.contains("最初の水準の近くまで戻った"), "{s}");
        let s = describe_metric("late", "回", &c, &[0.0, 3.0, 1.0, 9.0, 8.0]);
        assert!(s.contains("受け手の数に沿っていない"), "{s}");
        assert!(s.contains("最初の水準までは戻っていない"), "{s}");
        let s = describe_metric("late", "回", &c, &[0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(s.contains("差の出ていない所がある"), "{s}");
        assert!(s.contains("戻ったかどうかは言えない"), "{s}");
        let s = describe_metric("late", "回", &[0, 15], &[0.0, 4.0]);
        assert!(!s.contains("最後の"), "{s}");
    }

    #[test]
    fn csv_row_has_same_number_of_fields_as_header() {
        let ctx = CsvContext {
            time: "2026-12-08 20:00:00",
            label: "a,b",
            os_build: "10.0.26300",
            cpu: "AMD Ryzen 9 5900X 12-Core Processor",
            logical_cores: 24,
            uptime_hours: 1.5,
            settings: "rate=1000 work=5",
        };
        let row = csv_row(&ctx, &CondResult::default());
        // label は引用符で囲まれるので、その中のカンマ 1 個を差し引く
        assert_eq!(row.matches(',').count() - 1, CSV_HEADER.matches(',').count());
        assert!(row.contains("\"a,b\""));
    }

    #[test]
    fn rates() {
        let mut r = CondResult { moves_sent: 5000, moving_secs: 5.0, ..Default::default() };
        r.summary.raw_msgs_total = 4000;
        r.summary.total_ns = 8_000_000_000;
        assert_eq!(r.inject_rate(), 1000.0);
        assert_eq!(r.raw_rate(), 500.0);
        assert_eq!(CondResult::default().inject_rate(), 0.0);
    }
}
