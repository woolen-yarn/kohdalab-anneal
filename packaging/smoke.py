"""Exercise packaged KohdaLab Anneal binaries in simulation; never opens the furnace.

GUI: start `--simulate --gui-api` with a temporary home, then through the Python
SDK connect to the simulator, load a recipe, write it to program 13 (written,
read back and compared), start and stop the simulator, disconnect and release.
CLI: `--sim info` must report the simulated controller, and `usb` must list
bridges without opening any. `--headless` (Windows runners have no OpenGL 2
context) runs only the CLI checks, plus a simulated write, read-back and load.
"""

import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "bindings" / "control"))
from kohdalab_control import ControlClient, discover  # noqa: E402

RECIPE = {
    "name": "Package smoke",
    "note": "",
    "segments": [
        {"sp": 25.0, "time_s": 10.0, "wait": False},
        {"sp": 60.0, "time_s": 60.0, "wait": False},
        {"sp": 25.0, "time_s": 60.0, "wait": False},
    ],
    "pid_set": 0,
    "alarm_set": 1,
    "wait_band_high": 0.0,
    "wait_band_low": 0.0,
    "repetitions": 0,
    "link": 0,
}


def drive(endpoint) -> None:
    app = ControlClient(endpoint=endpoint)
    print("describe:", app.describe()["application"])
    with app:
        app.wait(app.invoke("connect", simulation=True)["job_id"], timeout=30)
        deadline = time.monotonic() + 15
        while (status := app.status())["native"]["pv"] is None:
            if time.monotonic() > deadline:
                raise RuntimeError("no simulated temperature reading")
            time.sleep(0.2)
        print("connected, PV", status["native"]["pv"])
        if status["native"]["simulated"] is not True:
            raise RuntimeError("Expected a simulator")
        app.invoke("set_recipe", recipe=RECIPE)
        app.wait(app.invoke("write", program=13, select=True)["job_id"], timeout=60)
        print("program 13 written and verified")
        run = app.invoke("run", equipment_checked=True)
        deadline = time.monotonic() + 15
        while app.status()["native"]["run_state"] != "Run":
            if time.monotonic() > deadline:
                raise RuntimeError("Simulator did not start")
            time.sleep(0.1)
        stopped = app.stop_and_wait(timeout=20)
        receipt = app.result(run["linked_job_id"])
        if (stopped["cleanup"] != "verified" or stopped["native"]["run_state"] != "Reset"
                or stopped["native"]["mv"] != 0 or receipt["status"] != "stopped"):
            raise RuntimeError("Simulator stop was not verified")
        print("simulated Run and Stop verified")
        app.wait(app.invoke("disconnect")["job_id"], timeout=30)


def gui(binary: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="kohdalab-anneal-package-") as home:
        env = dict(os.environ, HOME=home, USERPROFILE=home, XDG_CONFIG_HOME=str(Path(home) / ".config"))
        directory = Path(home) / ".kohdalab" / "anneal" / "run"
        with tempfile.TemporaryFile() as log:
            process = subprocess.Popen([str(binary.resolve()), "--simulate", "--gui-api"],
                                       env=env, stdout=log, stderr=subprocess.STDOUT)
            try:
                deadline = time.monotonic() + 30
                while time.monotonic() < deadline:
                    if process.poll() is not None:
                        raise RuntimeError(f"GUI exited during startup: {process.returncode}")
                    endpoints = discover("kohdalab-anneal", directory=directory)
                    if len(endpoints) == 1 and endpoints[0].pid == process.pid:
                        drive(endpoints[0])
                        return
                    time.sleep(0.05)
                raise TimeoutError("The packaged GUI never answered Python discovery")
            except Exception:
                log.seek(0)
                print(log.read().decode("utf-8", errors="replace"), file=sys.stderr)
                raise
            finally:
                if process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=5)


def run_cli(binary: Path, *args: str) -> str:
    done = subprocess.run([str(binary.resolve()), *args], check=True, timeout=60,
                          capture_output=True, text=True, encoding="utf-8")
    print(done.stdout + done.stderr)
    return done.stdout + done.stderr


def cli(binary: Path) -> None:
    if "simulation" not in run_cli(binary, "--sim", "info").lower():
        raise RuntimeError("CLI did not report the simulator")
    run_cli(binary, "usb")


def cli_write(binary: Path) -> None:
    import json
    with tempfile.TemporaryDirectory(prefix="kohdalab-anneal-cli-") as work:
        recipe = Path(work) / "smoke.anneal.json"
        recipe.write_text(json.dumps({"format": "kohdalab-anneal-recipe", "version": 1, "unit": "\u00b0C",
                                      "recipe": {"name": RECIPE["name"], "segments": [
                                          {"sp": s["sp"], "time_s": s["time_s"]} for s in RECIPE["segments"]]}}),
                          encoding="utf-8")
        if "written and verified" not in run_cli(binary, "--sim", "write", "13", str(recipe), "--yes"):
            raise RuntimeError("simulated write was not verified")
        loaded = Path(work) / "loaded.anneal.json"
        run_cli(binary, "--sim", "load", "13", "--out", str(loaded))
        json.loads(loaded.read_text(encoding="utf-8"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("gui", type=Path, help="packaged kohdalab-anneal")
    parser.add_argument("cli", type=Path, help="packaged kohdalab-anneal-cli")
    parser.add_argument("--headless", action="store_true", help="CLI checks only (no GUI)")
    args = parser.parse_args()
    cli(args.cli)
    if args.headless:
        cli_write(args.cli)
    else:
        gui(args.gui)
    print("package smoke passed")
