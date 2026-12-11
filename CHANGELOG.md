# Changelog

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
