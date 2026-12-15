# KohdaLab Control Protocol Python client

This separate standard-library package discovers and controls the common `control.*`
GUI API of IV, TRKR, Camera, Shutter, PLE, SLM and Anneal. It never opens an instrument connection.
Install the same package from any updated app's source or portable common SDK folder:

```sh
python -m pip install ./bindings/control
```

This build adds Anneal discovery to the shared 1.0.4 client. Start
`kohdalab-anneal --simulate --gui-api` first. The API addresses furnace A.
Anneal uses app-wide `stop_and_wait()` without a job ID. Do not pass a job
ID to stop on Anneal. A stop requests Reset and cannot confirm cooldown.

```python
from kohdalab_control import ControlClient
app = ControlClient("kohdalab-anneal")
print(app.describe())
print(app.status())
```

The GUI must be started with its documented local API opt-in/launch mode and a
reviewed profile. Multiple instances require an explicit descriptor `endpoint=`;
selection by process recency is never used. Canonical discovery is
`~/.kohdalab/<app>/run` (`%USERPROFILE%\.kohdalab\<app>\run` on Windows).
Read-only inspection does not claim a lease. Context entry or `invoke` mutations
acquire GUI ownership. Do not use a second native client to open the same device.

`describe()` reports supported methods and the actual per-app safety policy.
Shutter holds its last state; IV verifies output OFF for release; motion/optical
cleanup and Camera acquisition have their own contracts. They are not made equal
by the shared API. A stop ACK is not proof of cleanup: use `stop_and_wait()` only
where stop is advertised. `release()` waits for the application to confirm release;
a failure is reported, not silently treated as success. Complete or explicitly
stop active work before closing when that application's policy requires it.

In IV, `stop_and_wait(job_id)` verifies the sweep outputs recorded in that
job's terminal receipt. The argument-free form also checks the gate and
independent DC sources. A held output can keep that confirmation pending
after the sweep stops. Use the explicit Output OFF operation when you intend
to turn off all sources.

IVの `stop_and_wait(job_id)` は、そのジョブの終了時に記録された掃引出力の
OFFを確認します。引数なしの呼び出しはゲートと独立DC出力も確認するため、
掃引停止後に保持中の出力があると確認待ちになります。全出力を止める場合は
Output OFFを明示的に実行してください。

Mutations use caller UUIDs and are never automatically retried on a transport
failure. `ControlError.request_id` and `outcome_unknown` preserve ambiguity for
manual status/result inspection. Job wait timeout does not secretly stop or replay
a measurement. `wait` follows an explicit command-ACK-to-job link and polls exactly
that job, never the latest job. Native product payload remains under `native`.
Read methods and the existing application-specific clients remain available.

共通窓口はGUIを介して操作し、機器を直接開きません。対応機能と停止・解放時の安全方針は
`describe()`で確認してください。各アプリ固有の停止動作や測定CSVは変更しません。
通信失敗時に操作を自動再送せず、Stop応答だけを停止完了とは見なしません。

If experiment code and release cleanup both fail, the cleanup error is raised
with the original experiment exception retained as its cause.
