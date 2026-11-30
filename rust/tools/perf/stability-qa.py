"""Native release UI against a disposable slow HTTP catalog/image fixture.

Same profile is reused only inside --out to measure restart caches. No production
data, unknown installers, credentials or Telegram calls. Requires ui-script client.
"""
import argparse
import collections
import hashlib
import http.server
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import threading
import time


def process_sample(process):
    import ctypes
    from ctypes import wintypes
    class Memory(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD)] + [(name, ctypes.c_size_t) for name in
                    ["peakWorkingSet", "workingSet", "peakPagedPool", "pagedPool", "peakNonPagedPool", "nonPagedPool", "pagefile", "peakPagefile", "private"]]
    memory = Memory()
    memory.cb = ctypes.sizeof(memory)
    handle = ctypes.c_void_p(int(process._handle))
    if not ctypes.windll.psapi.GetProcessMemoryInfo(handle, ctypes.byref(memory), memory.cb):
        return None
    creation, exit_time, kernel, user = [wintypes.FILETIME() for _ in range(4)]
    if not ctypes.windll.kernel32.GetProcessTimes(handle, ctypes.byref(creation), ctypes.byref(exit_time), ctypes.byref(kernel), ctypes.byref(user)):
        return None
    ticks = lambda value: (value.dwHighDateTime << 32) | value.dwLowDateTime
    return {"cpuMs": (ticks(kernel) + ticks(user)) / 10000, "workingSetBytes": memory.workingSet, "privateBytes": memory.private}


PRODUCTS = ["Fast Layers", "FX Console", "Deep Glow", "Unmult", "Element 3D", "Trapcode",
            "Adobe After Effects", "Adobe Photoshop", "Adobe Premiere Pro", "Flowframes", "Topaz Video AI", "DaVinci Resolve"]


class Fixture(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        state = self.server.fixture
        path = self.path.split("?")[0]
        with state["lock"]:
            state["calls"][path] += 1
        if path == "/api/v1/catalog":
            time.sleep(state["catalog_delay"])
            if state["offline"]:
                self.send_error(503)
                return
            resources = [{"id": f"fixture-{i}", "title": title, "application": "After Effects", "type": "Script", "kind": "Script",
                          "thumbnail": f"http://127.0.0.1:{self.server.server_port}/image/{i}?v={state['version']}",
                          "publishedAt":"2026-11-20T00:00:00Z","updatedAt":"2026-11-20T00:00:00Z",
                          "version": "1.0", "description": "Isolated performance fixture"} for i, title in enumerate(PRODUCTS)]
            data = json.dumps({"resources": resources}).encode()
            kind = "application/json"
        elif path.startswith("/image/"):
            time.sleep(state["image_delay"])
            with state["lock"]:
                failed = state["fail_images"] > 0
                if failed:
                    state["fail_images"] -= 1
            if failed:
                self.send_error(503)
                return
            index = int(path.rsplit("/", 1)[1])
            data = (state["images"] / f"{index}.jpg").read_bytes()
            etag = f'"fixture-{index}-{state["version"]}"'
            if self.headers.get("If-None-Match") == etag:
                self.send_response(304)
                self.end_headers()
                return
            kind = "image/jpeg"
        else:
            self.send_error(404)
            return
        try:
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(data)))
            if path.startswith("/image/"):
                self.send_header("ETag", etag)
            self.end_headers()
            self.wfile.write(data)
        except (ConnectionResetError, ConnectionAbortedError, BrokenPipeError):
            pass  # A canceled fixture request deliberately closes its socket.


def run(client, root, profile, phase, base, script, scale="1"):
    output = root / phase
    output.mkdir()
    path = output / "scenario.txt"
    path.write_text(script, encoding="utf-8")
    (profile / "settings.json").write_text(json.dumps({"CatalogSource": "remote", "ApiBaseUrl": base, "Language": "ru", "EffectsEnabled": True}), encoding="utf-8")
    env = {k: v for k, v in os.environ.items() if not k.startswith(("EH_", "EDITORHELPER_", "TELEGRAM_"))}
    env.update(EDITORHELPER_USER_DATA=str(profile), EH_ALLOW_SECOND_INSTANCE="1", EH_NO_ACTIVATE="1", EH_WINDOW_POS="-1720,200",
               EH_UI_SCRIPT=str(path), EH_SNAPSHOT_DIR=str(output), SLINT_SCALE_FACTOR=scale)
    started = time.perf_counter()
    samples = []
    idle = False
    first_covers = None
    with (output / "stderr.txt").open("w") as stderr:
        process = subprocess.Popen([str(client)], env=env, cwd=client.parent, stderr=stderr)
        try:
            while process.poll() is None and time.perf_counter()-started < 45:
                try:
                    progress=(output / "script.log").read_text(encoding="utf-8")
                    idle="note IDLE_BEGIN" in progress and "note IDLE_END" not in progress
                    if first_covers is None and "COVERS_READY" in progress:
                        first_covers=round((time.perf_counter()-started)*1000,3)
                except OSError:
                    pass
                sample=process_sample(process)
                if sample:
                    sample.update(seconds=time.perf_counter()-started,idle=idle)
                    samples.append(sample)
                time.sleep(0.1)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
    log = (output / "script.log").read_text(encoding="utf-8")
    passed = "RESULT: PASS" in log and process.returncode == 0
    timings = [float(value) for value in re.findall(r"COVERS_READY cards=\d+ elapsed_ms=([0-9.]+)", log)]
    result = {"phase": phase, "passed": passed, "coversReadyMs": timings, "processSeconds": round(time.perf_counter() - started, 3)}
    result["firstCoversReadyFromProcessMs"]=first_covers
    stages={}
    try:
        for line in (profile / "logs/editor-helper.log").read_text(encoding="utf-8").splitlines():
            entry=json.loads(line)
            if entry.get("pid")==process.pid and entry.get("component")=="startup.stage":
                match=re.match(r"([a-z_]+): ([0-9.]+) ms",entry.get("message",""))
                if match:stages[match[1]]=float(match[2])
    except (OSError,ValueError):
        pass
    result["startupStagesMs"]=stages
    steady=[sample for sample in samples if sample["idle"]]
    if len(steady)>2:
        result["idleCpuPercentOfOneCore"] = 100 * (steady[-1]["cpuMs"]-steady[0]["cpuMs"]) / (1000*(steady[-1]["seconds"]-steady[0]["seconds"]))
        result["idleWorkingSetBytes"] = sum(sample["workingSetBytes"] for sample in steady)/len(steady)
        result["idlePrivateBytes"] = sum(sample["privateBytes"] for sample in steady)/len(steady)
    result["peakWorkingSetBytes"] = max((sample["workingSetBytes"] for sample in samples),default=None)
    (output / "process-samples.json").write_text(json.dumps(samples,indent=2),encoding="utf-8")
    print(json.dumps(result), flush=True)
    if not passed:
        raise RuntimeError(f"Native scenario failed: {phase}; inspect its script.log")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--client", type=Path, required=True)
    parser.add_argument("--cover-tool", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--extended", action="store_true")
    args = parser.parse_args()
    root = args.out.resolve()
    root.mkdir(parents=True, exist_ok=False)
    profile = root / "profile"
    images = root / "images"
    profile.mkdir()
    images.mkdir()
    for i, title in enumerate(PRODUCTS):
        subprocess.run([str(args.cover_tool.resolve()), title, str(images / f"{i}.jpg")], check=True, stdout=subprocess.DEVNULL)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
    state = {"calls": collections.Counter(), "images": images, "lock": threading.Lock(), "catalog_delay": 2.0,
             "image_delay": 0.15, "offline": False, "version": 1, "fail_images": 0}
    server.fixture = state
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{server.server_port}"
    client = args.client.resolve()
    script = """stoponfail
timeout 20000
active on
wait 200
page scripts
coversready 12
snap scripts-first
page plugins
wait 100
page scripts
coversready 12
wait 200
snap scripts-repeat
note IDLE_BEGIN
wait 4500
note IDLE_END
fps start
hover Adobe After Effects
wait 1400
fps stop hover
snap hover
nojobs
"""
    if args.extended:
        script=script.replace("hover Adobe After Effects\n", "hover Adobe After Effects\nartready 2\n")
    results = []
    try:
        for phase in ["cold", "warm"]:
            before = state["calls"].copy()
            result = run(client, root, profile, phase, base, script)
            result["httpCounts"] = dict(state["calls"] - before)
            results.append(result)
        if args.extended:
            state["offline"] = True
            results.append(run(client, root, profile, "server-unavailable", base, script))
            state["offline"] = False
            # New isolated profile: automatic retry after the first image fails.
            fresh = root / "retry-profile"
            fresh.mkdir()
            state["fail_images"] = 1
            results.append(run(client, root, fresh, "retry", base, script))
            results.append(run(client, root, profile, "dpi200", base, script, "2"))
            server.shutdown()
            server.server_close()
            results.append(run(client, root, profile, "offline", base, script))
        report = {"clientSha256": hashlib.sha256(client.read_bytes()).hexdigest(), "fixtures": {"catalogDelaySeconds": 2.0, "imageDelaySeconds": 0.15, "cards": 12}, "results": results}
        (root / "report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    finally:
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    main()
