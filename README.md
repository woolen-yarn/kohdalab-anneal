<img src="assets/icon.png" width="64" height="64" align="right" alt="KohdaLab Anneal icon">

# KohdaLab Anneal

[![CI](https://github.com/woolen-yarn/kohdalab-anneal/actions/workflows/test.yml/badge.svg)](https://github.com/woolen-yarn/kohdalab-anneal/actions/workflows/test.yml)
[![Release](https://img.shields.io/github/v/release/woolen-yarn/kohdalab-anneal)](https://github.com/woolen-yarn/kohdalab-anneal/releases/tag/v0.2.0)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

Desktop controller and temperature logger for the ULVAC-RIKO **MILA-5000** lamp
annealing furnace (OMRON **E5AR-T** program controller), over the furnace's
rear USB port. No wiring changes are needed.

ULVAC-RIKO MILA-5000 赤外線ランプ加熱炉（温調器 OMRON E5AR-T）を、背面の USB
端子から操作・記録するデスクトップアプリです。配線の変更は不要です。

[Safety / 安全](SAFETY.md) · [Changelog / 変更履歴](CHANGELOG.md) · [Report an issue / 問題の報告](https://github.com/woolen-yarn/kohdalab-anneal/issues)

> **Preview (0.x):** MILA-5000 only. MILA-3000 support is planned for 1.0.
> / 0.x はプレビュー版で、対応は MILA-5000 のみです。MILA-3000 対応後に 1.0 とします。

- **Live**: PV, SP, output, run state, program/segment, remaining time and the
  controller's alarms. / 現在値・SP・出力・運転状態・段・残り時間・警報を表示します。
- **Recipes**: choose a program number to load it, edit the steps with a live
  profile, then **Save to program N** (written, read back and compared).
  Recipes can also be kept as `*.anneal.json` files. / 番号を選ぶとそのプログラムを読み込み、
  図を見ながら段を編集して保存します（書き込み後に読み戻して照合）。ファイルにも保存できます。
- **Run**: Run with confirmation, Hold/Resume, Stop, and an always-visible
  **Emergency stop** (⌘. / Ctrl+.). The plot shows the run against the program.
  / 確認付きの Run・Hold・Stop と、常に表示される Emergency stop。実行中はプログラムと実測を重ねて表示します。
- **Auto-stop and logging**: stops on over-temperature or a broken thermocouple;
  CSV log with one row per poll. / 過昇温や熱電対異常で自動停止。CSV に1回の読み取りごとに1行記録します。
- **Simulation**: a frame-level E5AR-T simulator to try everything without the
  furnace. / 炉なしで全機能を試せるシミュレーターを内蔵しています。

## Interface / 画面

![KohdaLab Anneal after a run (simulation)](docs/images/kohdalab-anneal.png)

After a run in simulation (macOS, 1440×880). Left: connection, live values and
settings. Centre: program, run controls, the last run's plot and the recipe
editor. Right: event log and raw values.

シミュレーションで Run を終えた直後の画面です（macOS、1440×880）。左は接続・現在値・設定、
中央はプログラム・運転操作・直前の Run のグラフ・レシピ編集、右はイベントログと生の値です。

## Downloads / ダウンロード

[Preview release v0.2.0 / プレビュー版](https://github.com/woolen-yarn/kohdalab-anneal/releases/tag/v0.2.0)

| OS / 対応環境 | Installer / インストーラー | Portable / ポータブル |
| --- | --- | --- |
| Windows 10/11 x64 · furnace or simulation | [Setup](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v0.2.0/KohdaLab-Anneal-0.2.0-Setup.exe) | [ZIP](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v0.2.0/kohdalab-anneal-0.2.0-windows-x64-portable.zip) |
| Ubuntu 22.04+ x64 · furnace or simulation | [DEB](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v0.2.0/kohdalab-anneal-0.2.0-linux-x64.deb) | [tar.gz](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v0.2.0/kohdalab-anneal-0.2.0-linux-x64-portable.tar.gz) |
| macOS Apple Silicon · simulation | [DMG](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v0.2.0/kohdalab-anneal-0.2.0-macos-arm64.dmg) | [ZIP](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v0.2.0/kohdalab-anneal-0.2.0-macos-arm64-portable.zip) |

[SHA-256](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v0.2.0/SHA256SUMS.txt) · [Python GUI control / Pythonからの操作](#external-control--外部制御)

The Windows Setup installs to `C:\Program Files\Kohdalab\KohdaLab Anneal`; the
bridge needs a driver once per PC (see [Windows](#windows)). The Windows files
are not code-signed, so SmartScreen may warn. The DEB installs
`kohdalab-anneal`, `kohdalab-anneal-cli` and the udev rule, so the logged-in user
can open the furnace without `sudo`. The macOS app is for simulation and recipe
editing (ad hoc signed, not notarized).

Windows の Setup は `C:\Program Files\Kohdalab\KohdaLab Anneal` に入ります。変換器のドライバーは
PC ごとに一度だけ設定します（[Windows](#windows)）。Windows 版はコード署名していないので、SmartScreen
の警告が出ることがあります。DEB は GUI・CLI と udev ルールを入れるので、`sudo` なしで炉に接続できます。
macOS 版はシミュレーションとレシピ編集用です（アドホック署名、公証なし）。

## Supported hardware / 対応機器

| Item | Status |
| --- | --- |
| MILA-5000 with E5AR-T, rear USB (OMRON K3SC-class bridge `0590:001C`) | Tested on one unit: Ubuntu 24.04 with 0.1.0 (2026-12-10), Windows 11 with 0.2.0 (2026-12-11) |
| Read settings, live values, all 16 programs | Tested on the furnace |
| Write a program, read back and compare; restore from backup | Tested on the furnace (empty program 13) |
| Run and Stop | Tested at low temperature with the lamp HEAT switch off |
| Auto-stop, Hold/Resume, long logging, program switching before Run | Simulation only |
| MILA-3000 | Not supported yet (planned for 1.0) |
| Windows 11 x64 with WinUSB | Tested on the furnace (2026-12-11, 0.2.0): read, GUI, all 16 programs, write and verify program 13, restore, and a 60 °C Run to completion with the CLI guard (lamp HEAT switch off) |
| Windows with the OMRON K3SC driver (COM port) | Not tested on the furnace. The 2014 driver does not load when Memory Integrity (HVCI) is on |

Confirmed controller settings on our unit: unit 01, 9600 bit/s 7E2, K
thermocouple, °C with one decimal, 16 programs × 16 segments, time unit mm.ss,
**SP start** (see below). Other settings are read at Connect; time units other
than mm.ss are implemented but not tested on hardware.

実機での確認は1台です（Ubuntu 24.04 で 0.1.0、2026-12-10。Windows 11 + WinUSB で 0.2.0、2026-12-11：読み出し・
GUI・書き込み照合・低温の Run）。自動停止・Hold・長時間の記録・Run 前のプログラム切り替えは、シミュレーションでのみ
確認しています。Ubuntu での 0.2.0 はシミュレーション（CI）のみです。

## Build / ビルド

```bash
cargo build --release
```

Linux and macOS. Rust 1.92 or later (`rust-toolchain.toml` pins the release
toolchain).

When running from a source build or the tar.gz on Linux, install the udev rule
once to use the bridge without `sudo` (the DEB does this for you):

```bash
sudo cp packaging/99-kohdalab-anneal.rules /etc/udev/rules.d/
sudo udevadm control --reload && sudo udevadm trigger
```

## Windows

The rear-USB bridge needs a driver on Windows. Install one of these once per
PC, as an administrator:

- **OMRON K3SC USB driver**. The bridge then appears as
  *OMRON K3SC-10 Interface Converter Virtual COM Port* under *Ports (COM & LPT)*,
  and the app uses that COM port at 9600 bit/s 7E2. OMRON ships the driver with
  CX-One (folder `K3SC`, file `k3scusb.inf`); install it with
  `pnputil /add-driver k3scusb.inf /install` or *Install* from the INF's menu,
  and accept the OMRON publisher prompt. OMRON software such as CX-Thermo keeps
  working. The current driver (1.0.0.4, 2014) is blocked when *Memory
  integrity* (Core isolation) is on, which is the default on many Windows 11
  PCs: Device Manager then shows code 39, and WinUSB is the way to go.
- **WinUSB** (works with Memory integrity on; tested), assigned with [Zadig](https://zadig.akeo.ie/) (*Options → List All
  Devices*, **USB-RS485 Converter** `0590 001C`, **WinUSB**, *Replace Driver*).
  The app then drives the bridge directly, as on Linux and macOS; OMRON
  software cannot use the bridge until the device is uninstalled with its driver.

`kohdalab-anneal-cli usb` lists the bridge and its driver or COM port without
opening it; a usable bridge ends with `ready`. *Rear USB* in the app picks the
COM port when the OMRON driver is installed.
Settings, logs and recipes are kept under `%USERPROFILE%\.kohdalab\anneal\`
(see [Settings](#settings--設定)).

背面 USB の変換器には、Windows ではドライバーが必要です（PC ごとに一度だけ、管理者で）。
Windows に入っている WinUSB を割り当てる方法（Zadig など）が確実です（2026-12-11 に実機で確認）。
OMRON の K3SC USB ドライバー（`k3scusb.inf`）を入れると変換器が仮想 COM ポートになり、アプリはその
COM ポート（9600 bit/s・7E2）でも通信できますが、現行のドライバーは「メモリ整合性」が有効だと読み込まれません（コード 39）。
`kohdalab-anneal-cli usb` で、変換器とドライバー（または COM ポート）を開かずに確認できます。

## Quick start / はじめに

```bash
kohdalab-anneal              # GUI
kohdalab-anneal --simulate   # GUI with the simulator, no furnace
```

1. In *Furnace → Device*, choose **Rear USB** (or **Simulation**), then press
   *Config →* **Connect**. The selected program is loaded.
2. In *Program*, choose a number. Its steps appear under the profile. If you
   have unsaved edits, the app asks before switching.
3. Edit the steps: target, time (`10` = 10 min, `1:30` = 1 min 30 s), or type a
   rate in the label column to compute the time. **+ Add segment** copies the
   last step.
4. With the program stopped, press **Save to program N…**. The app writes,
   reads back and compares; the status turns to **✓ Saved**. **Revert** drops
   your edits.
5. Press *Log →* **Start log** if you want a CSV record.
6. Go through [SAFETY.md](SAFETY.md), then press **Run N…** and confirm.
   **Stop** or **Emergency stop** (⌘. / Ctrl+.) stops the program at any time.

1. Device で **Rear USB**（練習は **Simulation**）を選び、**Connect** を押します。選んでいるプログラムを読み込みます。
2. Program の番号を選ぶと、そのプログラムの段が表示されます。未保存の編集があると、切り替える前に確認します。
3. 段を編集します（時間は `10` で10分、`1:30` で1分30秒。右の欄に昇温速度を入れると時間を計算します）。
4. 停止中に **Save to program N…** を押すと、書き込み・読み戻し・照合を行い、**✓ Saved** になります。**Revert** で編集を捨てます。
5. 記録が必要なら **Start log** を押します。
6. [SAFETY.md](SAFETY.md) を確認してから **Run N…** を押します。**Stop** と **Emergency stop** はいつでも使えます。

*Config →* **New / Open / Save** work on recipe files on this PC, not on the
controller. / 左の New・Open・Save は PC 上のレシピファイルの操作で、温調器には書き込みません。

### Segment 1 and SP start / 第1段と SP スタート

The MILA-5000 controller uses **SP start** (CD:0019 = 0): at Run the SP jumps
to the segment 1 target and heating starts at once. To ramp, make segment 1 a
short step near the current temperature and ramp in segment 2. The editor
shows **SP jump +N** when the jump exceeds 20 °C.

温調器は SP スタートなので、Run と同時に SP が第1段の値になります。ゆっくり昇温するには、第1段を
現在温度付近の短い段にして、第2段以降で昇温してください。20 °C を超える跳びは **SP jump +N** と表示します。

## Command line / コマンドライン

`--sim` uses the simulator.

```bash
kohdalab-anneal-cli info
kohdalab-anneal-cli read --repeat 600 --interval 1 --csv run.csv
kohdalab-anneal-cli load 15 --out program-15.anneal.json
kohdalab-anneal-cli write 13 my-recipe.anneal.json --yes
kohdalab-anneal-cli select 13 --yes
kohdalab-anneal-cli control reset --yes
```

## Settings / 設定

Like the other KohdaLab apps, Anneal keeps its files under `~/.kohdalab/anneal/`
(`%USERPROFILE%\.kohdalab\anneal\` on Windows):

| Path | Contents |
| --- | --- |
| `config/config.json` | Settings |
| `results/` | CSV logs (default; change under *Config*) |
| `recipes/` | Recipe files (default; change under *Config*) |
| `run/` | GUI API descriptor while `--gui-api` runs |

The standard install locations are `C:\Program Files\Kohdalab\KohdaLab Anneal`,
`/Applications/KohdaLab Anneal.app` and `/usr/bin` (DEB). On first start, 0.2.0
imports 0.1.0 settings from `~/.config/kohdalab-anneal/settings.json` once;
log and recipe folders left at the 0.1.0 defaults (`~/Documents/KohdaLab Anneal/`)
move to the new defaults, and the old files and folders are kept as they are.
The app does not connect to the furnace until you press Connect.

他の KohdaLab アプリと同じく、設定・記録・レシピは `~/.kohdalab/anneal/`（Windows は
`%USERPROFILE%\.kohdalab\anneal\`）に保存します。0.1.0 の設定は初回だけ読み込み、古いファイルは
そのまま残します。起動しただけでは炉に接続しません。

## External control / 外部制御

Start the GUI with `--gui-api` to serve KohdaLab Control Protocol 1, as in the
other KohdaLab apps. It listens on loopback only, publishes a private
descriptor in `~/.kohdalab/anneal/run/`, and uses the GUI's own controller
connection. The Python client is in `bindings/control`:

```sh
python3 examples/gui_api_run.py --program 13 --peak 80 --equipment-checked
python3 examples/gui_api_run.py --simulation --program 13 --equipment-checked  # with --simulate
```

The packages include `bindings/control` and `examples/` (DEB:
`/usr/share/doc/kohdalab-anneal/`, macOS: inside the app's `Contents/Resources`).

Operations: `connect`, `disconnect`, `set_recipe`, `write`, `select`,
`start_log`, `stop_log`, `run` and `stop` (emergency stop), plus `describe`,
`status`, `config` and `result`. While a client holds control, the GUI locks
its inputs and shows an **API CONTROL** banner with Stop and Take control.

- `run` needs `equipment_checked=true`, the program stopped and auto-stop on.
  The app cannot see HEAT, cooling water, gas or the door.
- `run` is refused when the SP would jump more than 20 °C above the PV at Run,
  unless `allow_sp_jump=true` is passed.
- If the client stops sending heartbeats for 10 s, or releases control while a
  program runs, the GUI stops it. Acquire with `stop_on_disconnect=false` to
  let a program continue.
- `stop` needs only the token, not control.

## Recipe file / レシピファイル

```json
{
  "format": "kohdalab-anneal-recipe",
  "version": 1,
  "unit": "°C",
  "recipe": {
    "name": "RTA 500",
    "segments": [
      { "sp": 25.0,  "time_s": 10 },
      { "sp": 500.0, "time_s": 600 },
      { "sp": 500.0, "time_s": 1200 },
      { "sp": 25.0,  "time_s": 600 }
    ]
  }
}
```

Each segment ramps linearly from the previous target to its own over `time_s`.
Segment 1 starts at its target (SP start).

## How the USB link works / USB 通信の仕組み

The rear port is an OMRON K3SC-class USB-RS485 bridge (`0590:001C`) with no
Linux driver. The app drives it directly with [nusb](https://crates.io/crates/nusb):
interrupt OUT `0x06` carries CompoWay/F request frames, vendor control-IN
`0x81` (`wIndex` 4) reports waiting bytes, and interrupt IN `0x85` returns them.
See `src/transport.rs`. Program times are sent as the display digits read as a
decimal integer (`10.30` → `1030`), as confirmed on the controller.

## Development / 開発

```bash
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
./target/debug/kohdalab-anneal --demo-capture shot.png   # simulation only, never opens the furnace
python3 packaging/smoke.py target/debug/kohdalab-anneal target/debug/kohdalab-anneal-cli
```

`KOHDALAB_CAPTURE_STAGE=edit|run|review` and `KOHDALAB_CAPTURE_SEGMENTS=N`
select what `--demo-capture` shows.

Reference: OMRON H201 *E5AR-T/E5ER-T User's Manual*, section 6 and Appendix A.

## License / ライセンス

MIT ([LICENSE](LICENSE)). `vendor/kohdalab-control-protocol` and
`bindings/control` are KohdaLab code under the same license. ULVAC-RIKO and
OMRON are trademarks of their owners; this project is not affiliated with them.
