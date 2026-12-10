"""Exercise packaged KohdaLab Anneal binaries in simulation; never opens the furnace.

GUI: start `--simulate --gui-api` with a temporary home, then through the Python
SDK connect to the simulator, load a recipe, write it to program 13 (written,
read back and compared), disconnect and release. No Run is sent.
CLI: `--sim info` must report the simulated controller.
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
        app.invoke("set_recipe", recipe=RECIPE)
        app.wait(app.invoke("write", program=13, select=False)["job_id"], timeout=60)
        print("program 13 written and verified")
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


def cli(binary: Path) -> None:
    out = subprocess.run([str(binary.resolve()), "--sim", "info"], check=True, timeout=60,
                         capture_output=True, text=True).stdout
    print(out)
    if "simulation" not in out.lower():
        raise RuntimeError("CLI did not report the simulator")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("gui", type=Path, help="packaged kohdalab-anneal")
    parser.add_argument("cli", type=Path, help="packaged kohdalab-anneal-cli")
    args = parser.parse_args()
    cli(args.cli)
    gui(args.gui)
    print("package smoke passed")
