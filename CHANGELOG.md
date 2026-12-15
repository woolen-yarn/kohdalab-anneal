# Changelog

## 1.0.0 — 2026-12-15

- Show the live PV and SP before Run, with a separate program preview. Group connection controls skip unused stations. / 運転前の温度推移と設定グラフを切り替えられます。一括接続では未使用の炉を除外します。
- Initialize missing settings on first normal launch. Keep simulation preferences separate. Update the Python client and require a fresh Reset reading with zero output to verify an API stop. / 初回の設定作成、模擬操作時の設定保護、Pythonクライアントと停止確認を更新しました。

- Add a three-furnace startup profile, saved unused slots and port-specific reconnects. Require a fresh six-item GUI checklist and program verification for each start. Cancel the start if requested logging fails.

- Show MILA-3000 wait, heater burnout and ON/OFF count alarms, events and raw error groups in the GUI and log them in CSV. / MILA-3000 の警報・イベント・エラーグループを表示し CSV に記録。
- Integrated MILA-3000 into the shared GUI, simulator, CSV logger and GUI API. Added verified step edits, Save as, Run, Hold, Resume and Reset. Only reads have been tested on hardware. / MILA-3000 の監視・編集・運転操作を共通 GUI に統合。実機確認は読み取りまで。

- `kohdalab-anneal-cli serial es100 echo|status|monitor|program` and `serial es100-scan`: read-only OMRON ES100 (MILA-3000) queries in the H072 frame format (`@`, unit, `FB0`, command, XOR FCS, `*` CR) — echo test, controller status, SP/PV/MV and program progress, with the replies decoded; the scan tries the echo test at each baud rate, format and unit number. Nothing writes to the controller. / MILA-3000（ES100）の読み取り専用コマンドと通信条件の探索。
- `kohdalab-anneal-cli serial list | loopback | send | listen`: RS-232C diagnostics for bringing up the MILA-3000 front port through a USB-serial adapter. It sends only the frame you type (`<STX>`, `<ETX>`, `\xHH`, optional XOR block check) at the given baud and format (default 9600 8E2) and records the reply with timestamps; it knows no controller commands. / MILA-3000 の前面ポート接続確認用の RS-232C 診断コマンド（入力したバイト列だけを送り、応答を記録）。
- Up to three furnaces in one window: a card per furnace with its live value and its own Stop, a selector above the centre panels, log lines tagged with the furnace, one CSV per furnace. Emergency stop acts on the selected furnace. Each furnace's bridge is chosen by USB port (`--port` in the CLI). / 1つの画面で最大3台の炉を扱えます。非常停止は選択中の炉のみ。
- Furnace labels, collapsible furnace cards and Settings, and a Single / Side by side layout that shows up to three run plots in columns. / 炉のラベル、カードの折りたたみ、プロットを最大3枚並べるレイアウト切り替え。
- **View: Full | Monitor** (top of the left rail). Monitor hides the centre and shows one column per furnace: live value, plot, SP/MV, run progress (segment, time left, expected end) and Stop. Switching only changes the view; runs, logging and the controllers are untouched. The furnace card shows run progress in both views. / 中央パネルを隠す Monitor 表示。炉ごとに温度・グラフ・レシピ進行・Stop を並べます。切り替えで運転や記録は止まりません。
- Open **Device** for connection settings and **Details** for alarms and output. Each connected furnace keeps its own Stop. / 接続設定と警報表示を分け、炉ごとに停止ボタンを配置しました。
- Live monitor and run plot follow the IV/TRKR layout: LIVE/STALE/HELD/WAITING, output bar, “updated … s ago”; the Follow checkbox is gone (drag or box-zoom to look around, double-click to fit). / ライブ表示とグラフを IV/TRKR に揃えました。

## 0.2.0 — 2026-12-11

- Windows x64: Setup and portable ZIP. The furnace bridge needs a driver: the OMRON K3SC USB driver (the app uses its virtual COM port, 9600 7E2) or WinUSB; the app explains this when neither is installed. Binaries include the C runtime. / Windows 版（Setup・ZIP）。炉の USB には OMRON の K3SC ドライバー（仮想 COM ポート）か WinUSB が必要です。
- `kohdalab-anneal-cli usb` lists the furnace bridges and, on Windows, their drivers without opening them. / 炉の USB 変換器とドライバーを一覧する `usb` コマンド。
- Tested on the furnace from Windows 11 with WinUSB (2026-12-11): reading, GUI, program write and read-back, and a low-temperature Run. The OMRON driver 1.0.0.4 does not load with Memory integrity on. / Windows 11（WinUSB）で実機を確認しました。OMRON のドライバーはメモリ整合性が有効だと読み込まれません。
- Settings, CSV logs and recipes now live under `~/.kohdalab/anneal/` (`config/config.json`, `results/`, `recipes/`), as in the other KohdaLab apps; `%USERPROFILE%` on Windows. 0.1.0 settings are imported once and the old files are kept. / 設定・記録・レシピの保存先を他の KohdaLab と同じ `~/.kohdalab/anneal/` にしました。0.1.0 の設定は初回に読み込み、古いファイルは残します。

## 0.1.0 — 2026-12-10

First public preview. MILA-3000 is not supported yet; 1.0 will follow once it is. / 最初の公開プレビュー版です。MILA-3000 には未対応で、対応後に 1.0 とします。

- GUI for the MILA-5000 (E5AR-T) over the rear USB bridge: live values, alarms, event log and raw fields. / 背面 USB 経由の GUI。現在値・警報・イベントログ・生の値を表示します。
- Program editing as a document: choosing a number loads it, edits are saved with **Save to program N** (written, read back and compared) or dropped with **Revert**. Recipe files (`*.anneal.json`) can be opened and saved. / 番号を選ぶと読み込み、編集は Save で書き込み・照合、Revert で破棄します。レシピファイルにも対応します。
- Segment editor with a live profile, row labels (Hold, rate, step), rate entry that computes the time, row move/insert/delete and `m:ss` time entry. / プロファイル付きの段編集。昇温速度から時間を計算し、行の移動・挿入・削除ができます。
- Run with confirmation, Hold/Resume, Stop and Emergency stop (⌘. / Ctrl+.). Run starts only the program the editor shows; the plot shows the run against the program and stays after Stop. / Run は表示中のプログラムだけを開始します。グラフは停止後も残ります。
- Auto-stop on the over-temperature alarm, input error, PV above the highest SP or the SP limit, and a warning when PV rises with no output. / 過昇温・入力異常・SP 超過で自動停止し、出力 0 % での昇温を警告します。
- Packages for Ubuntu 22.04+ x64 (DEB, tar.gz; installs the udev rule) and macOS Apple Silicon (DMG, ZIP). / Ubuntu と macOS 向けのパッケージ。
- CSV logging, a frame-level simulator, a CLI and the KohdaLab Control Protocol 1 GUI API (`--gui-api`). / CSV 記録・シミュレーター・CLI・GUI API。
- Tested on one furnace (2026-12-10): reading, program write and read-back, Run and Stop at low temperature. Auto-stop, Hold and program switching before Run are tested in simulation only. / 実機1台で読み出し・書き込み照合・低温での Run と Stop を確認。自動停止・Hold・Run 前の切り替えはシミュレーションのみ。
