<img src="assets/icon.png" width="64" height="64" align="right" alt="KohdaLab Anneal icon">

# KohdaLab Anneal

[![CI](https://github.com/woolen-yarn/kohdalab-anneal/actions/workflows/test.yml/badge.svg)](https://github.com/woolen-yarn/kohdalab-anneal/actions/workflows/test.yml)
[![Release](https://img.shields.io/github/v/release/woolen-yarn/kohdalab-anneal)](https://github.com/woolen-yarn/kohdalab-anneal/releases/tag/v1.0.0)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

Control and log up to three ULVAC-RIKO lamp annealing furnaces from one Rust desktop app.
Monitor temperatures, edit programs, review alarms and record one CSV per furnace.

ULVAC-RIKOのランプ加熱炉を最大3台まで監視・操作できます。温度推移、プログラム編集、警報表示、炉ごとのCSV記録に対応します。

[Downloads / 配布](#downloads--ダウンロード) · [Hardware / 対応機器](#supported-hardware--対応機器) · [Simulation / 実機なしで試す](#quick-start--はじめに) · [Documentation / 資料](docs/README.md)

[Safety / 安全](SAFETY.md) · [Changelog / 変更履歴](CHANGELOG.md) · [Report an issue / 問題の報告](https://github.com/woolen-yarn/kohdalab-anneal/issues)

> **MILA-3000** front-port reads have been tested on hardware. Writes and Run remain experimental.
> Read [Safety](SAFETY.md) before operating a furnace. A Stop command cannot guarantee that heating has stopped.
>
> MILA-3000の実機確認は読み取りまでです。書き込み・運転操作は実験的機能です。運転前に安全手順を読み、停止は本体でも確認してください。

![KohdaLab Anneal with two simulated furnaces and a spare slot](docs/images/kohdalab-anneal.png)

KohdaLab Anneal v1.0.0 development snapshot, macOS simulation, 1320 × 780 points at 2×.
A and B are connected to simulators. C is set aside. / Macでの模擬運転画面です。A・Bを使用し、Cは未使用です。

## Downloads / ダウンロード

[Latest / 最新版](https://github.com/woolen-yarn/kohdalab-anneal/releases/latest) · [KohdaLab Anneal v1.0.0](https://github.com/woolen-yarn/kohdalab-anneal/releases/tag/v1.0.0)

| OS / 対応環境 | Installer / インストーラー | Portable / ポータブル |
| --- | --- | --- |
| Windows 10/11 x64 · furnace or simulation | [Setup](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v1.0.0/KohdaLab-Anneal-1.0.0-Setup.exe) | [ZIP](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v1.0.0/kohdalab-anneal-1.0.0-windows-x64-portable.zip) |
| Ubuntu 22.04+ x64 · furnace or simulation | [DEB](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v1.0.0/kohdalab-anneal-1.0.0-linux-x64.deb) | [tar.gz](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v1.0.0/kohdalab-anneal-1.0.0-linux-x64-portable.tar.gz) |
| macOS Apple Silicon · simulation | [DMG](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v1.0.0/kohdalab-anneal-1.0.0-macos-arm64.dmg) | [ZIP](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v1.0.0/kohdalab-anneal-1.0.0-macos-arm64-portable.zip) |

[Source / ソース](https://github.com/woolen-yarn/kohdalab-anneal/archive/refs/tags/v1.0.0.tar.gz) · [SHA-256](https://github.com/woolen-yarn/kohdalab-anneal/releases/download/v1.0.0/SHA256SUMS.txt) · [Python GUI control / Pythonからの操作](#external-control--外部制御)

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

The tests below are historical device checks. The v1.0.0 packages use simulation checks.
Mixed-furnace operation and reconnection under load still need supervised hardware validation.

以下は過去の機種別の確認範囲です。v1.0.0配布物の試験はシミュレーションで行います。複数実機の同時運転と運転中の再接続は未検証です。


| Item | Status |
| --- | --- |
| MILA-5000 with E5AR-T, rear USB (OMRON K3SC-class bridge `0590:001C`) | Tested on one unit: Ubuntu 24.04 with 0.1.0 (2026-12-10), Windows 11 with 0.2.0 (2026-12-11) |
| Read settings, live values, all 16 programs | Tested on the furnace |
| Write a program, read back and compare; restore from backup | Tested on the furnace (empty program 13) |
| MILA-5000 Run | Low-temperature test with HEAT off, then a supervised Windows run with a 450 °C setpoint and a 60 s hold on 2026-12-14 using the earlier installed build |
| Auto-stop, Hold/Resume, long logging, program switching before Run | Simulation only |
| MILA-3000 (ES100, front RS-232C) | Windows reads verified on one furnace on 2026-12-14. GUI write and run controls tested in simulation. |
| Windows 11 x64 with WinUSB | Tested on the furnace (2026-12-11, 0.2.0): read, GUI, all 16 programs, write and verify program 13, restore, and a 60 °C Run to completion with the CLI guard (lamp HEAT switch off) |
| Windows with the OMRON K3SC driver (COM port) | Not tested on the furnace. The 2014 driver does not load when Memory Integrity (HVCI) is on |

Confirmed MILA-5000 controller settings on our unit: unit 01, 9600 bit/s 7E2, K
thermocouple, °C with one decimal, 16 programs × 16 segments, time unit mm.ss,
**SP start** (see below). Other settings are read at Connect; time units other
than mm.ss are implemented but not tested on hardware.

MILA-5000の実機確認は1台です（Ubuntu 24.04 で 0.1.0、2026-12-10。Windows 11 + WinUSB で 0.2.0、2026-12-11：読み出し・
GUI・書き込み照合・低温の Run）。自動停止・Hold・長時間の記録・Run 前のプログラム切り替えは、シミュレーションでのみ
確認しています。12月14日には旧Windows版で450 °C設定・60秒保持の運転も確認しました。Ubuntu での 0.2.0 はシミュレーション（CI）のみです。

## MILA-3000 / 前面ポート

Use **Device → Furnace → MILA-3000** on a disconnected station. Choose **Front RS-232C**
and the adapter port (choose the port assigned on your PC), then **Connect**. The lab ES100 uses
9600 8E2, unit 00, °C and mm:ss. The shortcut `kohdalab-anneal --mila-3000`
uses separate preferences in `config/mila-3000.json`. Add `--simulate` to try
programs 3, 14 and 24 offline. Each station can use its own furnace model.

- **Program** loads stored steps in Reset. Step numbers start at 0. Reconnect to
  refresh the list after panel edits. Before Run, **Live plot** shows up to
  ten minutes of measured temperature (PV) and setpoint (SP) after connection.
  Select **Program profile** to preview the target steps.
- **Save to program** replaces targets and times only, with the same step count.
  The app backs up the original targets and times under `~/.kohdalab/anneal/backups`.
  **Save as** checks for an empty slot and available step capacity. The GUI
  verifies each write and reads the whole program back. No program deletion.
- **Run** checks the saved steps, selection and program settings again. PV start,
  nonstandard end settings, repeats and links can block Run. **Hold**, **Resume**
  and **Stop** require controller feedback. See [Safety](SAFETY.md) before use.
- Live progress timing, program creation, writes and operation commands still
  require front-port hardware validation. Check PID, wait, events and alarms on
  the panel.
- The live card shows **Wait**, **Heater** (heater burnout) and **Count**
  (ON/OFF count) alarms, active event numbers and nonzero error groups.
  Hover for details. A dash indicates missing data. The message log records changes.
- MILA-3000 CSV files keep the first 11 columns and append `wait`, `wait_alarm`,
  `heater_burnout_alarm`, `on_off_count_alarm`, `event_1` through `event_10`
  (1 on, 0 off) and `error_group_0` through `error_group_15` (hex bytes).
  Missing readings leave blank cells. The original `alarms` field lists active
  alarm names joined by + or reports unavailable. The GUI API exposes
  `es100_diagnostics` with nulls for missing data. MILA-5000 CSV is unchanged.

接続を切った炉の **Device** で **MILA-3000** と前面ポートを選びます。
**Program** から読み込み、温度と時間を編集します。段数を変える場合は
**Save as** で空き番号に保存します。実機で確認済みなのは読み取りまでです。
運転前に本体の設定と保護機能を確認してください。

## Build / ビルド

```bash
cargo build --release --locked --bins
```

Windows (MSVC and Windows SDK), Linux and macOS. Rust 1.92 or later (`rust-toolchain.toml` pins the release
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

## Up to three furnaces / 最大3台の運用

Start `kohdalab-anneal --multi-furnace` for a separate configuration in
`config/multi-furnace.json`. The first launch offers A (MILA-5000), B (MILA-3000)
and an unused C slot. No ports open automatically. Open **Device** on each card to set
its model, label and port. Choose a fixed port when several
MILA-5000 slots exist. Verify the physical cable assignment after moving equipment.

**All Connect** skips furnaces set aside. **All Disconnect** requires fresh
Reset readings with zero output on every connected furnace, no pending
operations or reconnects, and no active CSV recording. It does not switch power.

**Set aside** keeps a disconnected furnace's settings and hides its live plot.
**Use** restores its controls. Neither action switches power. For a planned
shutdown, finish monitoring and logging, disconnect the stopped furnace and
set it aside. Unexpected loss of contact keeps the warning and reconnects
on the same port. **Cancel** ends retries and closes the log. A loss of
contact does not confirm that the furnace stopped.

Windowsではスタートメニューの **KohdaLab Anneal (Multi)** または `kohdalab-anneal.exe --multi-furnace` で起動します。初回は A が
MILA-5000、B が MILA-3000、C が未使用です。各カードの **Device** で機種と
ポートを確認し、使う炉だけ **Connect** します。冷却監視と記録が終わった炉は
停止を確認して **Disconnect → Set aside**、次回は **Use → Connect** で戻せます。
電源操作は本体で行います。通信断の **Retrying** は未使用とは別の状態です。

## Quick start / はじめに

```bash
kohdalab-anneal              # GUI
kohdalab-anneal --simulate   # GUI with the simulator, no furnace
```

For a device-free trial, run `kohdalab-anneal --multi-furnace --simulate` and choose
**All Connect**. **Live plot** shows the last ten minutes of readings. Switch to
**Program profile** to inspect the recipe. No hardware ports are opened in simulation.

実機なしで試すには `kohdalab-anneal --multi-furnace --simulate` で起動し、**All Connect** を選びます。
**Live plot** で直近最大10分の温度推移、**Program profile** で設定を確認できます。

1. In *Furnace → Device*, choose **Rear USB** (or **Simulation**), then press
   **Connect** on that card. The selected program is loaded.
2. In *Program*, choose a number. Its steps appear under the profile. If you
   have unsaved edits, the app asks before switching.
3. Edit the steps: target, time (`10` = 10 min, `1:30` = 1 min 30 s), or type a
   rate in the label column to compute the time. **+ Add segment** copies the
   last step.
4. With the program stopped, press **Save to program N…**. The app writes,
   reads back and compares; the status turns to **✓ Saved**. **Revert** drops
   your edits.
5. Press **Start log** if you want a CSV record.
6. Go through [SAFETY.md](SAFETY.md), then press **Run N…**, complete the six checks and choose **Start run**.
   **Stop** or **Emergency stop** (⌘. / Ctrl+.) requests Reset. Verify the actual state on the furnace.

1. Device で **Rear USB**（練習は **Simulation**）を選び、**Connect** を押します。選んでいるプログラムを読み込みます。
2. Program の番号を選ぶと、そのプログラムの段が表示されます。未保存の編集があると、切り替える前に確認します。
3. 段を編集します（時間は `10` で10分、`1:30` で1分30秒。右の欄に昇温速度を入れると時間を計算します）。
4. 停止中に **Save to program N…** を押すと、書き込み・読み戻し・照合を行い、**✓ Saved** になります。**Revert** で編集を捨てます。
5. 記録が必要なら **Start log** を押します。
6. [SAFETY.md](SAFETY.md) を確認してから **Run N…** を押し、6項目を確認して **Start run** を選択します。**Stop** と **Emergency stop** はいつでも使えます。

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
| `results/` | CSV logs (default; change under *Settings*) |
| `recipes/` | Recipe files (default; change under *Settings*) |
| `run/` | GUI API descriptor while `--gui-api` runs |

The standard install locations are `C:\Program Files\Kohdalab\KohdaLab Anneal`,
`/Applications/KohdaLab Anneal.app` and `/usr/bin` (DEB). The first normal launch creates a missing
default configuration atomically. Existing settings are preserved. Invalid JSON or
unknown fields block startup with a visible error. Back up the file before repair.
`--simulate` does not save preferences. Separate profiles use `config/multi-furnace.json`
or `config/mila-3000.json`. When available, Anneal imports 0.1.0 settings from `~/.config/kohdalab-anneal/settings.json` once;
log and recipe folders left at the 0.1.0 defaults (`~/Documents/KohdaLab Anneal/`)
move to the new defaults, and the old files and folders are kept as they are.
The app does not connect to the furnace until you press Connect.

他の KohdaLab アプリと同じく、設定・記録・レシピは `~/.kohdalab/anneal/`（Windows は
`%USERPROFILE%\.kohdalab\anneal\`）に保存します。0.1.0 の設定は初回だけ読み込み、古いファイルは
そのまま残します。通常起動時は設定がなければ作成し、不正なファイルは上書きせずエラーを表示します。起動時に自動接続は行いません。

## External control / 外部制御

Start the GUI with `--gui-api` to serve KohdaLab Control Protocol 1, as in the
other KohdaLab apps. It listens on loopback only, publishes a private
descriptor in `~/.kohdalab/anneal/run/`, and uses the GUI's own controller
connection. The Python client is in `bindings/control`:

Start `kohdalab-anneal --simulate --gui-api` and install the bundled SDK with
`python3 -m pip install ./bindings/control`. Inspect the GUI without acquiring control.

```python
from kohdalab_control import ControlClient
app = ControlClient("kohdalab-anneal")
print(app.describe())
print(app.status())
```

The API controls **furnace A only**, even when B or C is selected. Keep descriptor
tokens private. The SDK manages the client UUID, lease and request IDs. Do not
repeat a mutation on timeout. Check status and the linked program receipt
(`linked_job_id`) after a Run acknowledgement. Use `stop_and_wait()` without a job ID.
Stop verification requires a new Reset reading and zero output. Check cooldown separately.

APIは選択中のカードにかかわらず**炉Aのみ**が対象です。応答が途絶えた場合は再送せず、本体の状態を確認してください。
停止確認はResetと出力ゼロの確認です。冷却完了は別途確認してください。

The packages include `bindings/control` and `examples/` (DEB:
`/usr/share/doc/kohdalab-anneal/`, macOS: inside the app's `Contents/Resources`).

Operations: `connect`, `disconnect`, `set_recipe`, `write`, `select`,
`start_log`, `stop_log`, `run` and `stop` (emergency stop), plus `describe`,
`status`, `config` and `result`. While a client holds control, the GUI locks
its inputs and shows an **API CONTROL** banner with Stop and Take control.

- `run` needs `equipment_checked=true`, the program stopped, auto-stop on and a matching selected program in the editor.
  The app cannot see HEAT, cooling water, gas or the door.
- `run` is refused when the SP would jump more than 20 °C above the PV at Run,
  unless `allow_sp_jump=true` is passed.
- If the client stops sending heartbeats for 10 s, or releases control while a
  program runs, the GUI requests Reset. Acquire with `stop_on_disconnect=false` to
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

## Related apps / 関連アプリ

[KohdaLab IV](https://github.com/woolen-yarn/kohdalab-iv) · [KohdaLab PLE](https://github.com/woolen-yarn/kohdalab-ple) · [KohdaLab TRKR](https://github.com/woolen-yarn/kohdalab-trkr)

## License / ライセンス

MIT ([LICENSE](LICENSE)). `vendor/kohdalab-control-protocol` and
`bindings/control` are KohdaLab code under the same license. ULVAC-RIKO and
OMRON are trademarks of their owners; this project is not affiliated with them.
