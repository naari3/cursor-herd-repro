# cursor-herd-repro

A small Windows test program. It measures how much a game-like window slows down when the mouse cursor moves and other programs are listening for cursor-position events (`EVENT_OBJECT_LOCATIONCHANGE` for `OBJID_CURSOR`, delivered to out-of-context WinEvent hooks).

It stands in for a GLFW game with a grabbed cursor (Minecraft Java, for example): the cursor is hidden, clipped to the window, warped back to the center every frame, and the camera would run on raw input. No game is needed.

日本語の説明は下にあります。

## Running it

Download `cursor-herd-repro.exe` from the [releases page](../../releases), start the programs you normally keep open while you play (Discord, OBS, a browser), close the game itself, and run it twice from a terminal:

```
cursor-herd-repro.exe
cursor-herd-repro.exe --clip
```

Each run takes about two and a half minutes. A test window comes to the front, grabs the cursor and replays a recorded 41 seconds of mouse and keyboard input. Leave the PC alone until it finishes. **Esc stops it at any time.**

The first run is the normal case. The second clips the cursor to one pixel, so no cursor-position events are raised; it is the control.

Each run prints a table and writes `cursor-herd-repro-<time>.csv` and a `.txt` with the same text next to the exe. Those files are the result.

The program prints Japanese. The columns that matter:

| Column | Meaning |
|---|---|
| `pump50` | Median time per frame spent taking messages off the queue, in ms |
| `late` | Frames that missed the 16.67 ms deadline |
| `stall` | Runs of late frames longer than 33.4 ms |

If `pump50`, `late` and `stall` are much lower with `--clip` than without, cursor-position events are costing frames on that PC. If they are already near zero without `--clip`, they are not.

On the author's PC (Ryzen 9 5900X, 1000 Hz mouse, many background apps): `pump50` 3 to 6 ms and 58 to 99 stalls without `--clip`, 0.3 to 0.4 ms and 0 stalls with it.

## What it does to your PC

- No administrator rights, no installation, no network access.
- It does not inject into, read or change any other process.
- It sends synthetic mouse and keyboard input, and checks before every single event that its own window is in the foreground. If it is not, it stops.
- It starts copies of itself as child processes (the "listeners"). They are in a job object and die with the parent.
- On exit, however it happens, it releases the cursor clip, shows the cursor again and releases any key it was holding.
- The exe is not signed, so SmartScreen or an antivirus may warn about it. You can build it yourself instead (below).

Close games before running it: the synthetic input goes to whatever window is in front, and although the program stops as soon as it loses the foreground, a game that takes focus at the wrong moment could still receive a few events.

## Building

```
cargo build --release
```

Rust stable, Windows only. The only dependency is `windows-sys`.

## More

`cursor-herd-repro.exe --help` lists every option (in Japanese). [docs/notes-ja.md](docs/notes-ja.md) has the design notes and the author's measurements, also in Japanese.

## 日本語

マウスカーソルが動いたときに出る通知 (`EVENT_OBJECT_LOCATIONCHANGE`) を受け取るプログラムがいると、前面のゲーム相当のウィンドウがどれだけ遅くなるかを測る Windows 用のテストプログラムです。Minecraft などのゲームは要りません。

1. [リリース](../../releases) から `cursor-herd-repro.exe` を取る。
2. 普段ゲーム中に立ち上げているアプリ (Discord、OBS、ブラウザなど) を起動し、ゲーム本体は閉じる。
3. ターミナルで次の 2 回を実行する。各 2 分半ほど。その間は PC を触らない。Esc でいつでも止まる。

```
cursor-herd-repro.exe
cursor-herd-repro.exe --clip
```

4. exe と同じ場所にできる `cursor-herd-repro-<日時>.csv` と `.txt` が結果。

1 回目が普通の状態、2 回目 (`--clip`) はカーソルを 1 ピクセルに閉じ込めて通知が出ないようにした対照です。`pump50` (メッセージ取り出しの中央値 ms)、`late` (16.67ms に間に合わなかったフレーム数)、`stall` (詰まりの回数) が `--clip` で大きく下がるなら、その PC ではカーソルの通知がフレームを食っています。

管理者権限は不要で、他のプロセスには何もしません。合成入力は、送る直前に毎回「前面が自分のウィンドウか」を確かめ、違えば止まります。設計と計測のメモは [docs/notes-ja.md](docs/notes-ja.md) にあります。
