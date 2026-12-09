//! コマンドライン引数の解釈 (純粋な処理)。

use crate::stats::Pacing;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// 受け手の数の並び (条件ごと)。
    pub counts: Vec<u32>,
    /// 1 条件の計測秒数。
    pub secs: f64,
    /// 計測前に入力だけ流す秒数。
    pub settle_secs: f64,
    /// 条件の間に置く秒数。
    pub gap_secs: f64,
    /// 1 フレームあたりのゲーム相当の CPU 仕事 (ms、busy spin)。
    pub work_ms: f64,
    /// 合成マウス移動の回数/秒。
    pub rate: u32,
    /// 合成マウス移動 1 回の移動量 (カウント)。
    pub step: i32,
    pub move_secs: f64,
    pub still_secs: f64,
    /// キーのタップ回数/秒 (0 で無効)。
    pub key_rate: f64,
    /// キーのメッセージ 1 件ごとの追加の win32k 呼び出し回数。
    pub key_calls: u32,
    /// マウスのメッセージ何件ごとに GetCursorInfo / SetCursor / GetAncestor を呼ぶか (0 で無効)。
    pub cursor_every: u32,
    /// フレームごとの追加の PeekMessage 回数。
    pub peek_extra: u32,
    pub real_input: bool,
    pub replay_mouse: Option<String>,
    pub replay_keys: Option<String>,
    /// 同梱の記録入力ではなく、一定パターンの合成入力を使う。
    pub synthetic: bool,
    /// 計測中、カーソルを 1x1 に閉じ込める (対照)。
    pub clip: bool,
    /// raw input を RIDEV_NOLEGACY で登録する (WM_MOUSEMOVE などの従来のマウスメッセージを受けない)。
    pub nolegacy: bool,
    pub pacing: Pacing,
    pub wake_scan: bool,
    pub wake_only: bool,
    pub wake_secs: f64,
    pub out: Option<String>,
    pub max_total_secs: f64,
    pub label: String,
    pub call_detail: bool,
    /// 前面に出られないとき、クリックを待つ秒数。
    pub fg_wait_secs: f64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            counts: vec![0, 5, 15, 0],
            secs: 30.0,
            settle_secs: 1.0,
            gap_secs: 3.0,
            work_ms: 11.0,
            rate: 1000,
            step: 6,
            move_secs: 5.0,
            still_secs: 3.0,
            key_rate: 8.0,
            key_calls: 60,
            cursor_every: 4,
            peek_extra: 10,
            real_input: false,
            replay_mouse: None,
            replay_keys: None,
            synthetic: false,
            clip: false,
            nolegacy: false,
            pacing: Pacing::Vsync,
            wake_scan: true,
            wake_only: false,
            wake_secs: 2.0,
            out: None,
            max_total_secs: 600.0,
            label: String::new(),
            call_detail: false,
            fg_wait_secs: 15.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    Help,
    /// 受け手 (子プロセス)。
    Subscriber { ready_event: String, stop_event: String, max_secs: f64 },
    Run(Config),
}

pub const MAX_SUBSCRIBERS: u32 = 200;

pub const HELP: &str = "\
cursor-herd-repro: カーソル移動の通知 (WinEvent) の受け手の数と、前面ウィンドウのフレーム落ちの関係を測る

使い方:
  cursor-herd-repro.exe                 既定の掃引 (受け手 0,5,15,0 個を各 30 秒、同梱の記録入力を再生)
  cursor-herd-repro.exe --counts 0,15 --secs 15
  cursor-herd-repro.exe --clip          対照: カーソルを 1x1 に閉じ込めて同じ掃引

実行中はテスト用ウィンドウが前面に出てカーソルを捕まえる。Esc でいつでも中断できる。
管理者権限は不要。他のプロセスには何もしない。

掃引:
  --counts A,B,...      受け手の数の並び (既定 0,5,15,0、各 0〜200)
  --secs S              1 条件の計測秒数 (既定 30。同梱の記録入力は約 41 秒ぶん)
  --settle S            計測前に入力だけ流す秒数 (既定 1)
  --gap S               条件の間に置く秒数 (既定 3)
  --max-total-secs S    全体の上限秒数。超えたら中断する (既定 600)
  --out PATH            CSV の保存先 (既定 cursor-herd-repro-<日時>.csv。既にあれば追記)
  --label TEXT          CSV の label 列に入れる文字列

ゲーム役:
  --work-ms MS          1 フレームの CPU 仕事 (busy spin、既定 11)
  --pacing vsync|limit  vsync = 16.67ms の境界に量子化 (既定)。limit = 遅れたら待たずに次へ
  --key-calls N         キーのメッセージ 1 件ごとの追加の win32k 呼び出し回数 (既定 60)
  --cursor-every N      マウスのメッセージ N 件ごとに GetCursorInfo/SetCursor/GetAncestor (既定 4、0 で無効)
  --peek-extra N        フレームごとの追加の PeekMessage 回数 (既定 10)
  --nolegacy            raw input を RIDEV_NOLEGACY で登録する (WM_MOUSEMOVE を受けない。カーソルは動き、通知も出る)
  --call-detail         win32k 呼び出しの種類別の時間も表示する

入力 (既定は同梱の記録入力の再生。人が 1000Hz のマウスで視点を振り、移動キーを押した約 41 秒ぶん):
  --synthetic           同梱の記録ではなく、下の一定パターンの合成入力を使う
  --clip                計測中、カーソルを 1x1 に閉じ込める (カーソル移動の通知が出なくなる。対照用)
  --rate HZ             合成マウス移動の回数/秒 (既定 1000、125〜8000)
  --step N              1 回の移動量 (既定 6)
  --move-secs S / --still-secs S   動かす秒数 / 止める秒数 (既定 5 / 3。still 0 で動かし続ける)
  --key-rate N          W/A/S/D のタップ回数/秒 (既定 8、0 で無効)
  --real-input          合成入力をしない。人が実マウスとキーボードで操作する
  --replay-mouse FILE   記録した軌跡を再生する (QPC ms, dx, dy のタブ区切り)
  --replay-keys FILE    記録したキーを再生する (QPC ms, スキャンコード, 0/1)。--replay-mouse と併用

元からいる受け手の推定:
  --no-wake-scan        推定を省く
  --wake-only           推定だけ行って終わる
  --wake-secs S         推定の各区間の秒数 (既定 2)
";

fn num<T: std::str::FromStr>(name: &str, v: Option<&String>) -> Result<T, String> {
    let v = v.ok_or_else(|| format!("{name} には値が要る"))?;
    v.parse::<T>().map_err(|_| format!("{name} の値を読めない: {v}"))
}

fn text(name: &str, v: Option<&String>) -> Result<String, String> {
    v.cloned().ok_or_else(|| format!("{name} には値が要る"))
}

pub fn parse_counts(s: &str) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let n: u32 = part.parse().map_err(|_| format!("--counts の値を読めない: {part}"))?;
        if n > MAX_SUBSCRIBERS {
            return Err(format!("--counts は 0〜{MAX_SUBSCRIBERS}: {n}"));
        }
        out.push(n);
    }
    if out.is_empty() {
        return Err("--counts が空".into());
    }
    Ok(out)
}

/// 引数 (プログラム名を除く) を解釈する。
pub fn parse(args: &[String]) -> Result<Mode, String> {
    if args.first().map(String::as_str) == Some("--subscriber") {
        return Ok(Mode::Subscriber {
            ready_event: text("--subscriber", args.get(1))?,
            stop_event: text("--subscriber", args.get(2))?,
            max_secs: num("--subscriber", args.get(3))?,
        });
    }
    let mut c = Config::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let v = args.get(i + 1);
        let mut takes_value = true;
        match a {
            "-h" | "--help" | "/?" => return Ok(Mode::Help),
            "--counts" => c.counts = parse_counts(&text(a, v)?)?,
            "--secs" => c.secs = num(a, v)?,
            "--settle" => c.settle_secs = num(a, v)?,
            "--gap" => c.gap_secs = num(a, v)?,
            "--work-ms" => c.work_ms = num(a, v)?,
            "--rate" => c.rate = num(a, v)?,
            "--step" => c.step = num(a, v)?,
            "--move-secs" => c.move_secs = num(a, v)?,
            "--still-secs" => c.still_secs = num(a, v)?,
            "--key-rate" => c.key_rate = num(a, v)?,
            "--key-calls" => c.key_calls = num(a, v)?,
            "--cursor-every" => c.cursor_every = num(a, v)?,
            "--peek-extra" => c.peek_extra = num(a, v)?,
            "--replay-mouse" => c.replay_mouse = Some(text(a, v)?),
            "--replay-keys" => c.replay_keys = Some(text(a, v)?),
            "--pacing" => {
                c.pacing = match text(a, v)?.as_str() {
                    "vsync" => Pacing::Vsync,
                    "limit" => Pacing::Limit,
                    other => return Err(format!("--pacing は vsync か limit: {other}")),
                }
            }
            "--wake-secs" => c.wake_secs = num(a, v)?,
            "--out" => c.out = Some(text(a, v)?),
            "--max-total-secs" => c.max_total_secs = num(a, v)?,
            "--label" => c.label = text(a, v)?,
            "--fg-wait-secs" => c.fg_wait_secs = num(a, v)?,
            "--synthetic" => {
                c.synthetic = true;
                takes_value = false;
            }
            "--nolegacy" => {
                c.nolegacy = true;
                takes_value = false;
            }
            "--clip" => {
                c.clip = true;
                takes_value = false;
            }
            "--real-input" => {
                c.real_input = true;
                takes_value = false;
            }
            "--no-wake-scan" => {
                c.wake_scan = false;
                takes_value = false;
            }
            "--wake-only" => {
                c.wake_only = true;
                takes_value = false;
            }
            "--call-detail" => {
                c.call_detail = true;
                takes_value = false;
            }
            other => return Err(format!("知らない引数: {other}")),
        }
        i += if takes_value { 2 } else { 1 };
    }
    validate(&c)?;
    Ok(Mode::Run(c))
}

fn validate(c: &Config) -> Result<(), String> {
    let in_range = |name: &str, v: f64, lo: f64, hi: f64| {
        if v.is_finite() && v >= lo && v <= hi {
            Ok(())
        } else {
            Err(format!("{name} は {lo}〜{hi}: {v}"))
        }
    };
    in_range("--rate", c.rate as f64, 125.0, 8000.0)?;
    in_range("--secs", c.secs, 1.0, 600.0)?;
    in_range("--settle", c.settle_secs, 0.0, 30.0)?;
    in_range("--gap", c.gap_secs, 0.0, 60.0)?;
    in_range("--work-ms", c.work_ms, 0.0, 100.0)?;
    in_range("--step", c.step as f64, 1.0, 200.0)?;
    in_range("--move-secs", c.move_secs, 0.1, 600.0)?;
    in_range("--still-secs", c.still_secs, 0.0, 600.0)?;
    in_range("--key-rate", c.key_rate, 0.0, 12.0)?;
    in_range("--key-calls", c.key_calls as f64, 0.0, 2000.0)?;
    in_range("--peek-extra", c.peek_extra as f64, 0.0, 1000.0)?;
    in_range("--wake-secs", c.wake_secs, 0.5, 10.0)?;
    in_range("--max-total-secs", c.max_total_secs, 5.0, 3600.0)?;
    in_range("--fg-wait-secs", c.fg_wait_secs, 0.0, 120.0)?;
    if c.replay_keys.is_some() && c.replay_mouse.is_none() {
        return Err("--replay-keys は --replay-mouse と併用する (時刻の基準がマウスの記録の先頭)".into());
    }
    if c.real_input && c.replay_mouse.is_some() {
        return Err("--real-input と --replay-mouse は同時に使えない".into());
    }
    Ok(())
}

/// 掃引全体の見込み秒数 (上限との比較用)。
pub fn planned_secs(c: &Config) -> f64 {
    let wake = if c.wake_scan || c.wake_only { c.wake_secs * 3.0 + 1.0 } else { 0.0 };
    if c.wake_only {
        return wake;
    }
    wake + c.counts.len() as f64 * (c.secs + c.settle_secs + c.gap_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn defaults() {
        let Mode::Run(c) = parse(&[]).unwrap() else { panic!() };
        assert_eq!(c.counts, vec![0, 5, 15, 0]);
        assert_eq!(c.secs, 30.0);
        assert_eq!(c.rate, 1000);
        assert_eq!(c.key_calls, 60);
        assert_eq!(c.pacing, Pacing::Vsync);
        assert!(c.wake_scan && !c.real_input);
    }

    #[test]
    fn values_and_flags() {
        let Mode::Run(c) = parse(&v(&[
            "--counts", "0, 15,30", "--secs", "12.5", "--real-input", "--rate", "4000", "--pacing", "limit",
            "--no-wake-scan", "--work-ms", "8.3", "--key-calls", "90",
        ]))
        .unwrap() else {
            panic!()
        };
        assert_eq!(c.counts, vec![0, 15, 30]);
        assert_eq!(c.secs, 12.5);
        assert!(c.real_input && !c.wake_scan);
        assert_eq!((c.rate, c.pacing, c.work_ms, c.key_calls), (4000, Pacing::Limit, 8.3, 90));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse(&v(&["--rate", "100"])).is_err());
        assert!(parse(&v(&["--rate", "9000"])).is_err());
        assert!(parse(&v(&["--counts", "0,500"])).is_err());
        assert!(parse(&v(&["--counts", ""])).is_err());
        assert!(parse(&v(&["--secs"])).is_err());
        assert!(parse(&v(&["--bogus"])).is_err());
        assert!(parse(&v(&["--pacing", "fast"])).is_err());
        assert!(parse(&v(&["--replay-keys", "k.txt"])).is_err());
        assert!(parse(&v(&["--real-input", "--replay-mouse", "m.txt"])).is_err());
    }

    #[test]
    fn subscriber_and_help() {
        assert_eq!(
            parse(&v(&["--subscriber", "r", "s", "30"])).unwrap(),
            Mode::Subscriber { ready_event: "r".into(), stop_event: "s".into(), max_secs: 30.0 }
        );
        assert!(parse(&v(&["--subscriber", "r"])).is_err());
        assert_eq!(parse(&v(&["--help"])).unwrap(), Mode::Help);
    }

    #[test]
    fn planned_time() {
        let c = Config::default();
        assert!((planned_secs(&c) - (7.0 + 4.0 * 34.0)).abs() < 1e-9);
        let c2 = Config { wake_only: true, ..Config::default() };
        assert!((planned_secs(&c2) - 7.0).abs() < 1e-9);
    }
}
