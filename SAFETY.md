# Safety

**MILA-3000 experimental controls can start heating.** Only reads have been
validated on the lab furnace. The front port may reject commands, including
Reset. Stay at the furnace with access to its physical controls. Verify cooling,
gas, sample placement, chamber closure, interlocks and over-temperature protection
before Run. Check the panel for the selected program, time units, PID, wait and
event settings. Hold can keep heating. If communication fails or the app cannot
confirm a stop, check the furnace immediately and follow the lab shutdown procedure.

The ES100 automatic stop monitors measured temperature and output. The app
displays and logs wait, heater burnout and ON/OFF count alarms. These flags
do not trigger a stop. Event assignments, error group meanings and sensor
faults need panel verification. Missing data does not indicate an all-clear.
Automatic stop requires live readings and a working
command path. Save can temporarily switch Local to Remote. On interruption,
check setting mode and all steps on the panel. Reconnect and reload before use.
Backups contain targets and times only. The E5AR-T specifics below apply to MILA-5000.

The MILA-5000 is a 4 kW infrared lamp furnace (AC 200 V). This app can start
it heating. The controller's own limits and the furnace's hardware interlocks
remain the primary protection; the app does not replace them.

## Before Run

The GUI opens a fresh six-item checklist on each **Run N…**. Check the station,
model, port, program, temperatures and durations against the furnace. Confirm
the physical conditions below and the panel alarms and HEAT switch. These are
operator confirmations. The app cannot verify the physical setup. **Start run**
stays disabled until all items are checked and live readings allow a start.
A stale reading or loss of readiness clears the checks. A requested CSV log
must open successfully. The worker checks the selected recipe against the
controller before heating. Other connected furnaces have separate Stop buttons.

The opt-in GUI API uses the caller's `equipment_checked=true` acknowledgement
instead of the interactive dialog. The caller must verify the same conditions.
The API requires the selected program to match the editor. The CLI is separate.

- Cooling water flowing, gas set, sample loaded, chamber closed.
- Over-temperature protection and interlocks enabled.
- Choose the program and check its profile in the editor. **Run N…** is
  enabled only when the editor shows exactly what program N holds on the
  controller (status **✓ Saved**), so the profile you see is the one that runs.
- Segment 1 starts at its target at once (SP start). Check the **SP jump**
  warning before Run.
- Someone stays with the furnace while it runs. The app is a monitor, not an
  unattended supervisor.

## What the app does and does not do

- **Emergency stop** (status row, ⌘. / Ctrl+.) and **Stop** are available
  whenever the app is connected, also under API control. They put the
  controller in Reset: program and control output stop.
- **Auto-stop** (Settings, on by default) puts the controller in Reset while a
  program runs, or after it ends and the controller still holds the last SP, when:
  the controller's over-temperature alarm turns ON; the thermocouple input
  fails; PV exceeds the program's highest SP so far by 30 °C (two samples);
  PV exceeds the SP limit by 20 °C; or PV rises with output at 0 %.
- **PV rising with output at 0 %** (5 °C within 60 s) means the lamps may be
  powered without the controller, for example by a stuck relay. Stopping the
  program cannot cut that power: the app shows a red banner. **Cut the
  furnace's main power.**
- If the USB link drops, the controller keeps running its program on its own.
  The app keeps the log open and reconnects every 3 s, then resumes watching.
  Until it does, stop the program on the controller's front panel.
- If the app or PC stops, the controller still runs the program to its end.
  The controller's alarm 1 (1000 °C) is the only protection left; whether its
  output cuts lamp power depends on the furnace wiring (not verified).
- Writing a program requires the program to be stopped (controller Reset). Every write is
  read back and compared. The app refuses SPs above the **SP limit** setting
  (default 1000 °C).
- The app turns on *communications writing* only for each write or command and
  turns it off afterwards.
- Program parameters are stored in EEPROM (rated for 100,000 writes). Don't
  write programs in a loop.

## Changing programs others use

The 16 programs are shared by everyone who uses the furnace. Choose the program
to see it before saving over it, or use an empty one. The programs as found on
2026-12-10 are backed up on the lab PC connected to the furnace.
