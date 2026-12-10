"""Run a ramped test program through the Anneal GUI (KohdaLab Control Protocol 1).

Start the GUI with --gui-api first. The GUI keeps the controller connection;
this script only asks it to connect, write, select, log and run, and the GUI
shows every step. Check cooling water, gas flow, the sample and the
over-temperature protection before passing --equipment-checked.

    python3 examples/gui_api_run.py --program 13 --peak 80 --equipment-checked
    python3 examples/gui_api_run.py --simulation --program 13 --equipment-checked
"""

from __future__ import annotations

import argparse
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "bindings" / "control"))
from kohdalab_control import ControlClient, ControlError  # noqa: E402


def recipe(start: float, peak: float, end: float) -> dict:
    """Short step near the current temperature, then ramp, hold and cool.

    The MILA-5000 controller is set to SP start: Run jumps to the segment 1
    SP, so segment 1 sits near the PV and the ramp happens in segment 2.
    """
    return {
        "name": f"Test ramp {peak:.0f} C",
        "note": "GUI API test: step near PV, 2:00 ramp, 2:00 hold, 1:00 cool",
        "segments": [
            {"sp": round(start, 1), "time_s": 10.0, "wait": False},
            {"sp": peak, "time_s": 120.0, "wait": False},
            {"sp": peak, "time_s": 120.0, "wait": False},
            {"sp": end, "time_s": 60.0, "wait": False},
        ],
        "pid_set": 0,
        "alarm_set": 1,
        "wait_band_high": 0.0,
        "wait_band_low": 0.0,
        "repetitions": 0,
        "link": 0,
    }


def show(app: ControlClient) -> dict:
    s = app.status()
    n = s["native"]
    print(
        f"{time.strftime('%H:%M:%S')} {s['phase']:<8} PV {n['pv']} SP {n['sp']} MV {n['mv']} "
        f"prog {n['program']} seg {n['segment']} left {n['segment_remaining_s']} alarms {n['alarms_on']!r}"
        + (f" WARN {n['heating_warning']}" if n["heating_warning"] else "")
        + (f" TRIP {n['trip']}" if n["trip"] else ""),
        flush=True,
    )
    return s


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--program", type=int, required=True, help="spare program to write")
    p.add_argument("--peak", type=float, default=80.0)
    p.add_argument("--end", type=float, default=50.0)
    p.add_argument("--simulation", action="store_true", help="connect to the simulator")
    p.add_argument("--equipment-checked", action="store_true")
    p.add_argument("--endpoint", help="descriptor file when several GUIs run")
    p.add_argument(
        "--abort-margin",
        type=float,
        default=25.0,
        help="send Reset if PV exceeds the peak by this much (client-side check)",
    )
    a = p.parse_args()
    if a.peak > 150:
        p.error("this test script is limited to 150 degC")

    app = ControlClient("kohdalab-anneal", endpoint=a.endpoint)
    print("safety:", app.describe()["safety"])
    with app:
        if not app.status()["native"]["connected"]:
            app.wait(app.invoke("connect", simulation=a.simulation)["job_id"], timeout=30)
        deadline = time.monotonic() + 15
        while (pv := show(app)["native"]["pv"]) is None:
            if time.monotonic() > deadline:
                raise SystemExit("no temperature reading from the controller")
            time.sleep(1)
        r = app.invoke("set_recipe", recipe=recipe(max(pv, 20.0), a.peak, a.end))
        print("recipe:", r["summary"], "| SP jump warning:", r["sp_jump_warning"])
        app.wait(app.invoke("write", program=a.program, select=True)["job_id"], timeout=120)
        print(f"program {a.program} written, verified and selected")
        if not app.status()["native"]["logging"]:
            job = app.invoke("start_log")
            app.wait(job["job_id"])
            print("logging to", job["native"]["path"])
        run = app.invoke("run", equipment_checked=a.equipment_checked)
        print("Run sent; program job", run["linked_job_id"])
        try:
            while True:
                receipt = app.result(run["linked_job_id"])
                if receipt["terminal"]:
                    break
                pv = show(app)["native"]["pv"]
                if pv is not None and pv > a.peak + a.abort_margin:
                    print(f"PV {pv} above {a.peak + a.abort_margin}: sending Reset")
                    app.stop_and_wait()
                time.sleep(5)
        except KeyboardInterrupt:
            print("Interrupted: sending Reset")
            app.stop_and_wait()
            raise
        show(app)
        print("program job:", receipt["status"], receipt["native"])
        app.wait(app.invoke("stop_log")["job_id"])
    return 0 if receipt["status"] == "completed" else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ControlError as e:
        print(f"ControlError [{e.code}/{e.application_code}]: {e}", file=sys.stderr)
        sys.exit(2)
