# Live plot alignment and 2–3 furnaces (design, not implemented)

Status: implemented on branch `multi-furnace` (2026-12-11, not committed),
checked in simulation only. Applies to `src/bin/gui/main.rs`, `src/worker.rs`,
`src/transport.rs`, `src/bin/cli.rs`, `src/bin/gui/control.rs`.

Implementation notes:
- `App` keeps window-wide state (log, API, rails, capture) and `stations`;
  `Deref`/`DerefMut` give the selected `Station`, and `for_each_station`
  makes each one current in turn to drain its worker events.
- Settings: furnace A's fields at the top level of `config.json`, B and C
  under `stations` (0.2.0 files load unchanged as one furnace).
- `kohdalab-anneal-cli --port 3-2.1` and the GUI's *USB port* choose a
  bridge; `usb` prints each bridge's port.
- Layout capture: `KOHDALAB_CAPTURE_STATIONS=3 kohdalab-anneal --demo-capture x.png`.

## 1. Live monitor in the furnace card (align with IV/TRKR)

IV `live_monitor` (iv-desktop `ui.rs:1127`) and TRKR `live_view.rs` share one
anatomy. Anneal differs in several small ways. Adopt the family anatomy and keep
only differences that the furnace's time scale requires.

| Item | IV / TRKR | Anneal now | Anneal target |
| --- | --- | --- | --- |
| Header | name · origin tag · state tag · reserved badge slot | `PV SIM LIVE` + run state chip | `A` (furnace letter, its colour) · `USB`/`SIM` · `LIVE`/`STALE`/`HELD`/`WAITING` · reserved 34×14 badge slot (`OT`, `AUTO-STOP`, blinking, fixed size) |
| Value | 22 pt mono, channel colour | ~40 pt mono | 22 pt mono PV; SP and MV on one row under it |
| Bar | 6 px bipolar bar | none | 6 px MV bar 0–100 % (output is unipolar) |
| Plot height | 55 px | 64 px | 55 px |
| Axes / grid | `show_axes`, `show_grid` true, SI ticks | egui defaults | same as family |
| Interaction | drag/zoom/scroll off, hover empty | same + box zoom off | family (box zoom also off: no difference that matters) |
| Window | grows 2 → 30 s | fixed 10 min | grows from 0 to 10 min (**kept: a furnace changes over minutes; 30 s would be flat**) |
| X unit | s ago | min ago | min ago (kept, same reason) |
| Y range | `include_y(0)` | auto | auto with a 10 °C minimum span (kept: 0 °C would flatten a 25 → 60 °C ramp) |
| Traces | one, filled to 0 | PV solid + SP dashed | PV solid 1.5 + SP dashed 1.0, no fill (SP is the point of the plot) |
| Caption | `Time · s ago · unit · updated 0.8 s ago`, 9 pt | `… · updated each poll`, 10.5 pt | `Time · min ago · °C · updated 0.8 s ago`, 9 pt |
| After disconnect | IV holds (`HELD`), TRKR clears | kept | hold (`HELD`); clear on Connect to another controller |
| STALE | sample older than 3 s | none | older than 3 × poll interval |

Main (centre) plot, also aligned:
- Remove the **Follow** checkbox: neither IV nor TRKR has one. Auto-bounds until
  the user drags or box-zooms; double-click returns to auto (egui default).
- Wheel scroll stays off; drag and box zoom on (IV rule).
- Legend `background_alpha(0.45)`, default corner, as in IV.

## 2. Two or three furnaces in one window

### Model
- `App` holds up to 3 `Furnace` stations. Each station owns what `App` owns
  today per device: worker thread, link, info, history, recipe/editor state,
  run window, CSV log, alarms, trip/stall/runaway, pending run.
- Shared: Config (recipe file), Settings that are not per device, the window,
  the right log, the GUI API server.
- Identity: the rear-USB bridges report **no serial number**, so a station is
  bound to a USB port path (bus + port chain), with the controller's unit
  number and model checked at Connect. The user names each station
  (default `A`, `B`, `C`) and it gets a fixed colour. If a bridge appears on
  another port, the app asks rather than guessing.
- 1.0 adds MILA-3000 (ES100 over RS232C). The station type must therefore not
  assume E5AR-T: a station has a controller kind; MILA-3000 stations will have
  a different program model. 0.3 implements MILA-5000 stations only.

### Layout (measurement shell kept)

```
Config                      | [A ● Running] [B ● Stopped] [C ○]  E-stop A  | Log (all, tagged [A])
Furnace A  (full card)      | Program / Log / Run  — for the selected one  |
  live monitor, SP/MV, seg  | Plot                 — selected furnace      | Values — selected
Furnace B  (compact card)   | Segments             — selected furnace      |
  live monitor only + Stop  |                                              |
Furnace C  (compact card)   |                                              |
Settings — selected         |                                              |
```

- Left rail: one card per station, always showing its live monitor (value,
  state, badges, sparkline), so a running furnace is never hidden. The
  selected one expands (device details, SP/MV, program/segment/remaining,
  alarms); others are compact (~120 px) with their own **Stop**.
  Clicking a card selects it (TRKR “Use” behaviour, no extra button).
- Centre: a station selector row at the top (name, colour dot, state); the
  existing Program / Log / Run / plot / segments then refer to the selected
  station only, and every confirmation names it (“Run program 3 on furnace B?”).
- **Emergency stop** (⌘. / Ctrl+.) stops **only the selected** furnace
  (decided by the user, 2026-12-11). The button names it (“Emergency stop A”).
  Each compact card keeps its own Stop, so any furnace can be stopped in one
  click without selecting it first. There is no stop-all control.
- Right: one log with a `[A]` tag and station colour per line; the values
  table follows the selection.
- One station: no selector row, cards look as today (no regression).

### Files, API, safety
- CSV: one file per station, name includes the station name.
- Settings: `stations[]` with name, colour, port path, poll interval, SP limit,
  auto-stop; old single-device settings become station A.
- GUI API: addresses furnace A (the first) only in this version; a `station`
  parameter is a later change. API ownership still locks the whole window.
- Auto-stop and watchdogs are per station; a trip on B does not stop A.

### Acceptance
- 1, 2 and 3 simulated stations: capture each layout at 1440×880 and at the
  minimum window width; no card overlaps; every furnace's Stop and the selected one's Emergency stop are reachable without scrolling.
- Two simulated stations running different programs: plots, logs and CSVs
  stay separate; Emergency stop resets only the selected one; the other keeps running.
- Hardware: only one MILA-5000 exists here, so multi-station hardware tests
  need a second furnace (or MILA-3000 after 1.0) and the user's approval.

## Decisions (2026-12-11, user)
- Emergency stop acts on the selected furnace only (2026-12-11).
- No combined plot of all furnaces; each card's live monitor is enough (2026-12-11).
- One PC, one window, up to three furnaces. Consequences:
  - Identical bridges (`0590:001C`, no serial number) must be opened by USB
    location; `open_rear_usb` today refuses with `Ambiguous(n)` when it sees
    more than one, and keeps doing so for the CLI unless `--port` is given.
  - Windows: WinUSB is bound per device instance, i.e. per USB port; each
    furnace's port needs the driver once. The `usb` command lists each one.
  - Keep each furnace on a fixed USB port; moving a cable changes its identity.

## Added 2026-12-11 (user request: labels, compact rail, plots side by side)
- Each furnace has a free **Label** (24 characters, Device section) shown as
  `B · South` on its card, the selector, the plot header and confirmations.
  The letter stays the short tag in the log and CSV names.
- Every furnace card can collapse to its compact form (▾ / ▸), and Settings
  collapses (▸), so the left rail fits three furnaces without scrolling.
- **Layout: Single | Side by side** (selector row, right; saved). Side by
  side shows up to three run plots in columns, each with its furnace,
  state, PV and Stop; a header click selects the furnace. The selected
  furnace's steps stay below. Shown only with two or more furnaces.
- Captures: `KOHDALAB_CAPTURE_LAYOUT=side`, `KOHDALAB_CAPTURE_COMPACT=1`.
- Centre control bar (replaces the Program / Log / Run cards and the status
  row): line 1 has the program number, editor state, Run/Hold/Stop, Start
  log (folder in its tooltip; `● REC n` while recording) and Emergency stop;
  line 2 has the recipe name, profile summary, Save and Revert and hides with
  ▸. Removed as duplicates: the card titles, the log folder line, “Not
  recording · …”, and Status / Segment / Elapsed (on the furnace card and
  the progress line). Emergency stop stays enabled under API control.
- **View: Full | Monitor** (top of the left rail; not saved). Monitor hides
  the centre panel and lays out one column per furnace (260–520 px): the
  plot-header row (furnace, state, PV, Stop; click selects) over the full
  furnace card with a 140 px live plot. Alert banners for every furnace and
  the API banner move to the top; Emergency stop for the selected furnace sits
  next to the switch. Config and Settings stay in Full view. Run/Hold and
  program editing are Full-view only.
- Switching is a view flag (`center_open`) only: no request goes to a worker,
  and the pending-Run start, logging, auto-stop and the API all run from
  `drain_events` / `serve_api` every frame regardless of the view. Card
  collapse state is preserved.
- Run progress (segmented bar, `n/m · step · left · ends HH:MM`) appears in
  the furnace card and the compact card while the controller runs; the card's
  Segment and Remaining rows were dropped as duplicates.
- Capture: `KOHDALAB_CAPTURE_MONITOR=1`.
- Revised (user: usability over compactness): the two-line bar became two
  cards side by side, always fully shown (no ▸ toggle). **Program** (flex):
  number, editor state, controller note, busy/progress; Name field; profile
  summary and warnings (wraps); Save to program N… and Revert. **Run**
  (300 px): run state with segment n/m, Run/Hold/Stop (84×28, Stop
  rightmost), Start log / ● REC n, Emergency stop.
- Left rail fits three furnaces: the furnace card puts PV, LIVE tag, run
  state and the reserved badge slot on one row; SP, MV and program on one
  line; controller model line moved into the Device section; sparkline
  48 px (140 px in Monitor). Segment/Remaining rows replaced by the run
  progress line.
- Revised again (user: keep the KohdaLab base, one look for every card,
  show running vs stopped vs disconnected). `station_card` replaces the
  full furnace card and the compact card; every furnace uses it:
  header (▸ details, dot, title, Connect / Stop / Cancel / Connecting…),
  family live block (PV · SIM/USB · LIVE/STALE/HELD · 34×14 badge slot, state
  chip right), 22 pt value with SP when details are closed, 6 px MV bar,
  36 px live plot (a same-size placeholder before the first reading), and
  a reserved 30 px status line (run progress / stopped · program / not
  connected / automatic stop). Details (▸, closed by default): Device
  (with Disconnect and the controller model), SP/MV columns, program,
  alarms.
- State styling: running/held — fill tinted 6 % amber and a filled amber
  RUNNING/HOLD chip; stopped — panel fill, STOPPED chip; ended — END in
  blue; disconnected — background fill, OFFLINE chip, muted values.
  Selected — 1.5 px selection-blue outline (family selection colour).
- Connect moved from the Config card to each card (it connects that
  furnace); Config keeps the recipe file row and New/Open/Save.
- Monitor uses the same card with details open (no Device) and a 140 px plot.
- Capture: `KOHDALAB_CAPTURE_OFFLINE=1` leaves the last furnace disconnected.
