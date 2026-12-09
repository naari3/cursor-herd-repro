//! cursor-herd-repro
//!
//! カーソル移動の通知 (EVENT_OBJECT_LOCATIONCHANGE) を受けるプロセスの数と、
//! 前面でマウス入力を処理しているウィンドウのフレーム落ちの関係を、Minecraft なしで測る。
//! 同じ exe が「測る側 (ゲーム役)」と「受け手 (群れ役、--subscriber)」の両方を兼ねる。

mod args;
mod env;
mod game;
mod input;
mod report;
mod safety;
mod stats;
mod subscriber;
mod trace;
mod wake;

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use args::{Config, Mode};
use game::{Game, GameCfg, KIND_COUNT, KIND_NAMES};
use input::{Injector, KeyPlan, MousePlan};
use report::CondResult;
use safety::AbortReason;
use stats::Pacing;

const PERIOD_NS: u64 = 16_666_667;

/// 画面に出しつつ、あとでテキストとして保存するためにためる。
struct Out {
    buf: String,
}

impl Out {
    fn line(&mut self, s: impl AsRef<str>) {
        println!("{}", s.as_ref());
        let _ = writeln!(self.buf, "{}", s.as_ref());
        let _ = std::io::stdout().flush();
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = match args::parse(&argv) {
        Ok(Mode::Help) => {
            println!("{}", args::HELP);
            0
        }
        Ok(Mode::Subscriber { ready_event, stop_event, max_secs }) => {
            subscriber::run_child(&ready_event, &stop_event, max_secs)
        }
        Ok(Mode::Run(cfg)) => {
            let standalone = launched_standalone();
            let code = run(cfg);
            safety::DONE.store(true, Ordering::SeqCst);
            if standalone {
                println!("\nEnter で閉じる");
                let _ = std::io::stdin().read_line(&mut String::new());
            }
            code
        }
        Err(e) => {
            eprintln!("引数の誤り: {e}\n--help で使い方を表示する");
            2
        }
    };
    std::process::exit(code);
}

/// エクスプローラーから直接起動された (コンソールに自分しか居ない) かどうか。
fn launched_standalone() -> bool {
    let mut list = [0u32; 4];
    unsafe { windows_sys::Win32::System::Console::GetConsoleProcessList(list.as_mut_ptr(), 4) == 1 }
}

fn settings_text(c: &Config) -> String {
    let input = if c.real_input {
        "real".to_string()
    } else if c.replay_mouse.is_some() {
        format!("replay keys={}", c.replay_keys.is_some())
    } else if !c.synthetic {
        "embedded-replay".to_string()
    } else {
        format!(
            "synthetic rate={} step={} move={} still={} key_rate={}",
            c.rate, c.step, c.move_secs, c.still_secs, c.key_rate
        )
    };
    format!(
        "secs={} settle={} work_ms={} pacing={} key_calls={} cursor_every={} peek_extra={} input=[{}] clip={} nolegacy={}",
        c.secs,
        c.settle_secs,
        c.work_ms,
        if c.pacing == Pacing::Vsync { "vsync" } else { "limit" },
        c.key_calls,
        c.cursor_every,
        c.peek_extra,
        input,
        c.clip,
        c.nolegacy
    )
}

struct Plans {
    mouse: MousePlan,
    keys: KeyPlan,
}

fn build_plans(c: &Config) -> Result<Plans, String> {
    if c.real_input {
        return Ok(Plans { mouse: MousePlan::None, keys: KeyPlan::None });
    }
    if let Some(path) = &c.replay_mouse {
        let limit_ms = (c.secs + c.settle_secs) * 1000.0;
        let text = std::fs::read_to_string(path).map_err(|e| format!("{path} を読めない: {e}"))?;
        let samples = trace::parse_mouse_trace(&text)?;
        if samples.len() < 2 {
            return Err(format!("{path} に軌跡が無い"));
        }
        let moves = trace::expand_mouse_trace(&samples, limit_ms);
        let keys = match &c.replay_keys {
            Some(kp) => {
                let kt = std::fs::read_to_string(kp).map_err(|e| format!("{kp} を読めない: {e}"))?;
                KeyPlan::Replay(Arc::new(trace::schedule_keys(&trace::parse_key_trace(&kt)?, samples[0].t_ms, limit_ms)))
            }
            None if c.key_rate > 0.0 => KeyPlan::Taps { per_sec: c.key_rate },
            None => KeyPlan::None,
        };
        return Ok(Plans { mouse: MousePlan::Replay(Arc::new(moves)), keys });
    }
    if !c.synthetic {
        // 既定: 同梱の記録入力 (Minecraft で人が操作した約 41 秒ぶんのマウス軌跡と移動キー)
        let limit_ms = (c.secs + c.settle_secs) * 1000.0;
        let samples = trace::parse_mouse_trace(include_str!("embedded/mouse.txt"))?;
        let moves = trace::expand_mouse_trace(&samples, limit_ms);
        let keys = trace::schedule_keys(&trace::parse_key_trace(include_str!("embedded/keys.txt"))?, samples[0].t_ms, limit_ms);
        return Ok(Plans { mouse: MousePlan::Replay(Arc::new(moves)), keys: KeyPlan::Replay(Arc::new(keys)) });
    }
    Ok(Plans {
        mouse: MousePlan::Pattern { rate: c.rate, step: c.step, move_secs: c.move_secs, still_secs: c.still_secs },
        keys: if c.key_rate > 0.0 { KeyPlan::Taps { per_sec: c.key_rate } } else { KeyPlan::None },
    })
}

fn run(cfg: Config) -> i32 {
    let mut out = Out { buf: String::new() };
    let planned = args::planned_secs(&cfg);
    if planned > cfg.max_total_secs {
        eprintln!(
            "見込み {planned:.0} 秒が上限 {:.0} 秒を超える。--max-total-secs を上げるか、条件を減らしてほしい",
            cfg.max_total_secs
        );
        return 2;
    }
    let plans = match build_plans(&cfg) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    safety::install(cfg.max_total_secs);
    let has_job = safety::init_job();

    let procs = wake::snapshot().map(|v| v.len()).unwrap_or(0);
    let envi = env::collect(procs);
    out.line(format!("cursor-herd-repro {}  ({})", env!("CARGO_PKG_VERSION"), envi.local_time));
    out.line("== 環境 ==");
    out.line(format!("  Windows のビルド: {}", envi.os_build));
    out.line(format!("  CPU: {} (論理コア {})", envi.cpu, envi.logical_cores));
    out.line(format!("  起動からの時間: {:.1} 時間", envi.uptime_hours));
    out.line(format!(
        "  トップレベルウィンドウ: {} 個 (うち表示中 {})、プロセス: {} 個",
        envi.top_level_windows, envi.visible_top_level_windows, envi.processes
    ));
    out.line(format!(
        "  ポインターの速度: {} / 20、精度を高める: {}、キーボード配列: {}",
        envi.mouse_speed,
        if envi.mouse_accel { "有効" } else { "無効" },
        envi.keyboard_layout
    ));
    let settings = settings_text(&cfg);
    out.line(format!("  設定: {settings}"));
    if !has_job {
        out.line("  注意: ジョブを作れなかった (子プロセスは個別に終了させる)");
    }
    out.line(format!(
        "  見込み時間: 約 {planned:.0} 秒。テスト用ウィンドウが前面に出てカーソルを捕まえる。Esc で中断"
    ));

    let gcfg = GameCfg {
        work_ns: (cfg.work_ms * 1e6) as u64,
        period_ns: PERIOD_NS,
        pacing: cfg.pacing,
        key_calls: cfg.key_calls,
        cursor_every: cfg.cursor_every,
        peek_extra: cfg.peek_extra,
        nolegacy: cfg.nolegacy,
    };
    let mut game = match Game::create(gcfg) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    if !game.acquire_foreground(cfg.fg_wait_secs) {
        game.release();
        out.line("ウィンドウを前面に出せなかったので、計測せずに終わる");
        return 1;
    }
    if let Err(e) = game.capture() {
        game.release();
        out.line(format!("カーソルを捕まえられなかった: {e}"));
        return 1;
    }
    if let Some(open) = game.ime_was_open {
        out.line(format!(
            "  IME: {} (計測中はこのウィンドウの IME を閉じる)",
            if open { "開いていた" } else { "閉じていた" }
        ));
    }
    // 捕まえた直後の落ち着き待ち
    game.run(Duration::from_millis(300), false);

    let mut results: Vec<CondResult> = Vec::new();
    let mut wake_rows: Option<(Vec<wake::WakeRow>, f64, f64)> = None;

    if (cfg.wake_scan || cfg.wake_only) && !safety::aborted() {
        if cfg.real_input {
            out.line("== 元からいる受け手の推定: --real-input では省く (合成移動が要る) ==");
        } else {
            match wake_scan(&mut game, &cfg) {
                Ok(w) => wake_rows = Some(w),
                Err(e) => out.line(format!("== 元からいる受け手の推定に失敗した: {e} ==")),
            }
        }
    }

    if !cfg.wake_only {
        for (i, &n) in cfg.counts.iter().enumerate() {
            if safety::aborted() {
                break;
            }
            match run_condition(&mut game, &cfg, &plans, i, n) {
                Ok(r) => results.push(r),
                Err(e) => {
                    out.line(format!("条件 {} (N={n}) を実行できなかった: {e}", i + 1));
                    break;
                }
            }
            if i + 1 < cfg.counts.len() && !safety::aborted() {
                game.run(Duration::from_secs_f64(cfg.gap_secs), false);
            }
        }
    }

    // ここで必ずカーソルを放す (以降は表示だけ)
    game.release();
    safety::emergency_cleanup();

    if let Some((rows, moves_free, moves_clip)) = &wake_rows {
        print_wake(&mut out, rows, *moves_free, *moves_clip);
    }

    if !results.is_empty() {
        out.line("");
        out.line("== 掃引の結果 ==");
        out.line(report::TABLE_HEADER);
        for r in &results {
            out.line(report::table_row(r));
        }
        out.line(report::TABLE_LEGEND);
        out.line("");
        out.line("== 入力と受け手の確認 ==");
        for r in &results {
            out.line(report::input_row(r));
        }
        if cfg.call_detail {
            out.line("");
            out.line("== win32k 呼び出しの種類別の時間 ==");
            for r in &results {
                out.line(format!("  条件 {} (N={})", r.index + 1, r.n));
                for l in report::kind_rows(r) {
                    out.line(l);
                }
            }
        }
        let done: Vec<&CondResult> = results.iter().filter(|r| !r.aborted).collect();
        if done.len() >= 2 {
            let counts: Vec<u32> = done.iter().map(|r| r.n).collect();
            let col = |f: &dyn Fn(&CondResult) -> f64| done.iter().map(|r| f(r)).collect::<Vec<f64>>();
            out.line("");
            out.line("== 受け手の数に沿った動き (観察) ==");
            out.line(report::describe_metric("work p95", "ms", &counts, &col(&|r| r.summary.work.p95 as f64 / 1e6)));
            out.line(report::describe_metric("pump p95", "ms", &counts, &col(&|r| r.summary.pump.p95 as f64 / 1e6)));
            out.line(report::describe_metric("呼び出し 1 回の p95", "us", &counts, &col(&|r| r.call.p95 as f64 / 1e3)));
            out.line(report::describe_metric("境界を逃したフレーム", "回", &counts, &col(&|r| r.summary.late as f64)));
            out.line(report::describe_metric("詰まり", "回", &counts, &col(&|r| r.summary.stalls33 as f64)));
            out.line("  注意: 各条件 1 回ずつの値。同じ条件でも回ごとに揺れるので、差が小さい所は繰り返して確かめる必要がある");
        }
    }

    match safety::abort_reason() {
        AbortReason::None => {}
        r => out.line(format!(
            "\n中断した (理由: {})",
            match r {
                AbortReason::Esc => "Esc",
                AbortReason::WindowClosed => "ウィンドウが閉じられた",
                AbortReason::CtrlC => "Ctrl+C",
                AbortReason::Timeout => "全体の上限時間",
                AbortReason::FocusLost => "テスト用ウィンドウが前面でなくなった",
                AbortReason::None => "",
            }
        )),
    }

    // 保存
    let csv_path = cfg.out.clone().unwrap_or_else(|| format!("cursor-herd-repro-{}.csv", envi.file_stamp));
    if !results.is_empty() {
        let ctx = report::CsvContext {
            time: &envi.local_time,
            label: &cfg.label,
            os_build: &envi.os_build,
            cpu: &envi.cpu,
            logical_cores: envi.logical_cores,
            uptime_hours: envi.uptime_hours,
            settings: &settings,
        };
        match append_csv(&csv_path, &ctx, &results) {
            Ok(()) => out.line(format!("\nCSV: {csv_path}")),
            Err(e) => out.line(format!("\nCSV を保存できなかった ({csv_path}): {e}")),
        }
    }
    let txt_path = match csv_path.strip_suffix(".csv") {
        Some(stem) => format!("{stem}.txt"),
        None => format!("{csv_path}.txt"),
    };
    match std::fs::OpenOptions::new().create(true).append(true).open(&txt_path) {
        Ok(mut f) => {
            let _ = f.write_all(out.buf.as_bytes());
            let _ = f.write_all(b"\n");
            println!("画面に出した内容: {txt_path}");
        }
        Err(e) => println!("画面に出した内容を保存できなかった ({txt_path}): {e}"),
    }

    if safety::abort_reason() == AbortReason::None { 0 } else { 4 }
}

fn append_csv(path: &str, ctx: &report::CsvContext, results: &[CondResult]) -> std::io::Result<()> {
    let is_new = std::fs::metadata(path).map(|m| m.len() == 0).unwrap_or(true);
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    if is_new {
        // Excel が文字化けしないように BOM をつける
        f.write_all(b"\xEF\xBB\xBF")?;
        writeln!(f, "{}", report::CSV_HEADER)?;
    }
    for r in results {
        writeln!(f, "{}", report::csv_row(ctx, r))?;
    }
    Ok(())
}

/// 1 条件: 受け手を N 個起動 → 登録完了を確認 → 入力を流す → 計測 → 受け手を止めて通知数を集める。
fn run_condition(game: &mut Game, cfg: &Config, plans: &Plans, index: usize, n: u32) -> Result<CondResult, String> {
    println!("条件 {}/{}: 受け手 {} 個、{} 秒 ...", index + 1, cfg.counts.len(), n, cfg.secs);
    let child_max = cfg.secs + cfg.settle_secs + 30.0;
    let mut herd = subscriber::Herd::spawn(n, child_max, Duration::from_secs(10))?;
    // 受け手の起動で溜まったメッセージを流す
    game.run(Duration::from_millis(300), false);
    if !game.is_foreground() {
        safety::request_abort(AbortReason::FocusLost);
        return Err("テスト用ウィンドウが前面でない".into());
    }
    input::reset_counters();
    if cfg.clip {
        game.set_clip_1x1(true);
    }
    let mut inj = Injector::start(game.hwnd(), plans.mouse.clone(), plans.keys.clone());
    game.run(Duration::from_secs_f64(cfg.settle_secs), false);
    let log = game.run(Duration::from_secs_f64(cfg.secs), true);
    let clip_ok = cfg.clip || game.clip_is_active();
    if cfg.clip {
        game.set_clip_1x1(false);
    }
    inj.stop();
    let herd_report = herd.stop_and_collect();

    let mut all: Vec<u64> = Vec::with_capacity(log.call_ns.iter().map(Vec::len).sum());
    let mut per_kind = Vec::with_capacity(KIND_COUNT);
    for (k, v) in log.call_ns.iter().enumerate() {
        let mut vals: Vec<u64> = v.iter().map(|&x| x as u64).collect();
        all.extend_from_slice(&vals);
        per_kind.push((KIND_NAMES[k].to_string(), stats::dist(&mut vals)));
    }
    let aborted = safety::aborted() || log.elapsed.as_secs_f64() < cfg.secs * 0.98;
    Ok(CondResult {
        index,
        n,
        summary: stats::summarize(&log.frames, PERIOD_NS),
        call: stats::dist(&mut all),
        per_kind,
        herd: herd_report,
        moves_sent: input::MOVES_SENT.load(Ordering::SeqCst),
        moving_secs: input::MOVING_NS.load(Ordering::SeqCst) as f64 / 1e9,
        taps_sent: input::TAPS_SENT.load(Ordering::SeqCst),
        clip_ok,
        aborted,
    })
}

/// 元からいる受け手の推定。静止 → 移動あり → 移動あり (カーソルを 1x1 に閉じ込め) の 3 区間で、
/// プロセスごとのコンテキストスイッチ数を比べる。
fn wake_scan(game: &mut Game, cfg: &Config) -> Result<(Vec<wake::WakeRow>, f64, f64), String> {
    println!("元からいる受け手の推定: 静止 / 移動あり / 閉じ込め を各 {} 秒 ...", cfg.wake_secs);
    let dur = Duration::from_secs_f64(cfg.wake_secs);
    let plan = || MousePlan::Pattern { rate: cfg.rate, step: cfg.step, move_secs: 1.0, still_secs: 0.0 };
    let moving_phase = |game: &mut Game| -> (f64, f64) {
        input::reset_counters();
        let mut inj = Injector::start(game.hwnd(), plan(), KeyPlan::None);
        input::MEASURING.store(true, Ordering::SeqCst);
        let log = game.run(dur, false);
        input::MEASURING.store(false, Ordering::SeqCst);
        inj.stop();
        let secs = log.elapsed.as_secs_f64();
        (secs, input::MOVES_SENT.load(Ordering::SeqCst) as f64 / secs.max(1e-6))
    };
    let s0 = wake::snapshot()?;
    let quiet = game.run(dur, false).elapsed.as_secs_f64();
    let s1 = wake::snapshot()?;
    let (free_secs, free_rate) = moving_phase(game);
    let s2 = wake::snapshot()?;
    game.set_clip_1x1(true);
    let (clip_secs, clip_rate) = moving_phase(game);
    let s3 = wake::snapshot()?;
    game.set_clip_1x1(false);
    if safety::aborted() {
        return Err("中断された".into());
    }
    let rows = wake::build_rows(&s0, &s1, &s2, &s3, (quiet, free_secs, clip_secs), free_rate, &[std::process::id()]);
    Ok((rows, free_rate, clip_rate))
}

fn print_wake(out: &mut Out, rows: &[wake::WakeRow], moves_free: f64, moves_clip: f64) {
    use wake::WakeClass;
    out.line("");
    out.line("== 元からいる受け手の推定 (マウス移動で起きるプロセス) ==");
    out.line(format!(
        "  合成移動: 閉じ込めなし {moves_free:.0} 回/秒、1x1 に閉じ込め {moves_clip:.0} 回/秒。値はコンテキストスイッチ数/秒"
    ));
    out.line(format!("  {:<34} {:>7} {:>8} {:>9} {:>9}  分類", "プロセス", "PID", "静止", "移動あり", "閉じ込め"));
    let shown: Vec<&wake::WakeRow> = rows.iter().filter(|r| r.class != WakeClass::None).take(30).collect();
    for r in &shown {
        out.line(format!(
            "  {:<34} {:>7} {:>8.0} {:>9.0} {:>9.0}  {}{}",
            r.name,
            r.pid,
            r.quiet_per_sec,
            r.moving_per_sec,
            r.clipped_per_sec,
            match r.class {
                WakeClass::CursorPos => "カーソル位置の変化で起きる (通知の受け手と思われる)",
                WakeClass::Input => "入力そのもので起きる (フックや raw input と思われる)",
                WakeClass::None => "",
            },
            if wake::is_system_process(&r.name) { " [OS]" } else { "" },
        ));
    }
    if shown.is_empty() {
        out.line("  (しきい値を超えて増えたプロセスは無い)");
    }
    let n_input = rows.iter().filter(|r| r.class == WakeClass::Input && !wake::is_system_process(&r.name)).count();
    out.line(format!(
        "  推定: カーソル位置の変化で起きるプロセス {} 個、入力そのもので起きるプロセス {} 個 (OS 自身のプロセスを除く。\
         しきい値は静止時から +{:.0} 回/秒)",
        wake::count_subscribers(rows),
        n_input,
        wake::wake_threshold(moves_free)
    ));
    out.line("  注意: 各区間 1 回、数秒の差分による推定。同じ時間にたまたま動いたプロセスも混ざる。プロセス数であり、アプリの数ではない");
}
