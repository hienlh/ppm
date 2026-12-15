"""Windows real-CLI/media composer smoke. Uses ChatGPT auth, never an API key.
Set PPM_MEDIA_EXE, PPM_MEDIA_WEB, CODEX_HOME; pass a fresh D: output folder and video.
Only the fresh output database is opened. Browser screenshots go to PPM_MEDIA_SHOTS.
"""
import ctypes
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import time
import requests
from playwright.sync_api import sync_playwright


def memory_gate():
    class Perf(ctypes.Structure):
        _fields_ = [("cb", ctypes.c_ulong)] + [(k, ctypes.c_size_t) for k in
            ["CommitTotal", "CommitLimit", "CommitPeak", "PhysicalTotal", "PhysicalAvailable",
             "SystemCache", "KernelTotal", "KernelPaged", "KernelNonpaged", "PageSize"]] + [
            (k, ctypes.c_ulong) for k in ["HandleCount", "ProcessCount", "ThreadCount"]]
    p = Perf(); p.cb = ctypes.sizeof(p)
    assert ctypes.windll.psapi.GetPerformanceInfo(ctypes.byref(p), p.cb)
    free = (p.CommitLimit - p.CommitTotal) * p.PageSize / 2**30
    assert free > 10, f"Free commit below 10 GiB: {free:.1f}"


out = Path(sys.argv[1]).resolve()
assert os.name == "nt" and out.drive.lower() == "d:" and not out.exists()
video = Path(sys.argv[2]).resolve()
shots = Path(os.environ["PPM_MEDIA_SHOTS"])
memory_gate()
for name in ["home", "rust", "bin", "project", "tmp"]:
    (out / name).mkdir(parents=True)
shots.mkdir(parents=True, exist_ok=True)
shutil.copy2(os.environ["PPM_MEDIA_EXE"], out / "bin/ppm.exe")
shutil.copytree(os.environ["PPM_MEDIA_WEB"], out / "bin/web")
# Copy authentication opaquely; CLI session/config writes stay in scratch, not in the account home.
auth_home = out / "codex-auth"
auth_home.mkdir()
subprocess.run(["icacls", str(auth_home), "/inheritance:r", "/grant:r", os.environ["USERNAME"] + ":(OI)(CI)F"],
    check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
shutil.copyfile(Path(os.environ["CODEX_HOME"]) / "auth.json", auth_home / "auth.json")
port = 18313
base = f"http://127.0.0.1:{port}"
env = {k: os.environ[k] for k in ["PATH", "SystemRoot", "WINDIR", "PATHEXT"] if k in os.environ}
env.update(HOME=str(out / "home"), USERPROFILE=str(out / "home"),
    APPDATA=str(out / "home/AppData"), LOCALAPPDATA=str(out / "home/Local"),
    TEMP=str(out / "tmp"), TMP=str(out / "tmp"), PPM_HOME=str(out / "rust"),
    PPM_RS_HOME=str(out / "rust"), PPM_RS_PORT=str(port), CODEX_HOME=str(out / "codex-auth"))
log = open(out / "server.log", "wb")
server = subprocess.Popen([str(out / "bin/ppm.exe"), "__serve__", str(port), "127.0.0.1", "--minimal"], cwd=out, env=env,
    stdout=log, stderr=log, creationflags=subprocess.CREATE_NO_WINDOW)
(out / "server-pid.json").write_text(json.dumps({"pid": server.pid}))
result = {"serverPid": server.pid, "screenshots": []}
try:
    for _ in range(100):
        assert server.poll() is None, "Scratch server exited"
        try:
            if requests.get(base + "/api/health", timeout=2).ok: break
        except requests.RequestException: pass
        time.sleep(.3)
    db = sqlite3.connect(out / "rust/ppm-rs.db")
    token = db.execute("SELECT token FROM auth").fetchone()[0]
    db.execute("UPDATE extension_catalog SET enabled=0")
    db.execute("INSERT INTO projects(path,name,sort_order) VALUES(?,?,0)", (str(out / "project"), "media-test"))
    db.commit(); db.close()
    headers = {"Authorization": "Bearer " + token, "Sec-Fetch-Site": "same-origin"}
    def call(method, path, body=None):
        r = requests.request(method, base + path, headers=headers, json=body, timeout=240)
        assert r.ok, f"{path}: HTTP {r.status_code}"
        return r.json().get("data")
    for intro in call("GET", "/api/feature-intros").get("pending", []):
        call("POST", f"/api/feature-intros/{intro['id']}/answer", {"answer": "off"})
    call("PUT", "/api/settings/ai", {"codex_cli_version": "0.177.4", "codex_media_enabled": True,
        "codex_media_frame_cap": 40, "providers": {"codex": {"type": "cli", "model": "gpt-6.3-astra",
        "permission_mode": "plan"}}})
    session = call("POST", "/api/project/media-test/chat/sessions", {
        "providerId": "codex", "title": "Native media review", "model": "gpt-6.3-astra", "permissionMode": "plan"})
    events = []; sent = []
    os.environ["TEMP"] = os.environ["TMP"] = str(out / "tmp")
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome", headless=True)
        ctx = browser.new_context(viewport={"width": 1440, "height": 1000})
        ctx.add_init_script("localStorage.setItem('ppm-auth-token'," + json.dumps(token) + ");"
            "localStorage.setItem('ppm-onboarding-v1',JSON.stringify({version:1,status:'dismissed',completed:[],skipped:[]}));")
        page = ctx.new_page()
        result["pageErrors"] = []
        page.on("pageerror", lambda error: result["pageErrors"].append(str(error)))
        def socket(ws):
            ws.on("framereceived", lambda payload: events.append(json.loads(payload)))
            ws.on("framesent", lambda payload: sent.append(json.loads(payload)))
        page.on("websocket", socket)
        page.goto(f"{base}/project/media-test/chat/codex/{session['id']}")
        composer = page.locator("textarea:visible").first
        try:
            composer.wait_for(timeout=60000)
        except Exception:
            page.screenshot(path=str(out / "composer-failure.png"), full_page=True)
            raise
        composer.locator('xpath=ancestor::*[input[@type="file"]][1]/input[@type="file"]').set_input_files(str(video))
        try:
            page.get_by_role("button", name="Remove " + video.name, exact=True).wait_for(timeout=30000)
            page.get_by_role("button", name="Remove " + video.name, exact=True).locator("xpath=..").locator(".animate-spin").wait_for(state="hidden", timeout=120000)
        except Exception:
            page.screenshot(path=str(out / "upload-failure.png"), full_page=True)
            (out / "page-text.txt").write_text(page.locator("body").inner_text(), encoding="utf-8")
            raise
        prompt = "Review this Vietnamese book-review video using the supplied soundtrack and timestamped frames. Do not use tools. Report typography/diacritic defects with timestamps and any stretches without narration or other audible content, estimating their start/end. Quote the affected visible words. Distinguish sampled observations from uncertainty."
        page.locator("textarea:visible").first.fill(prompt)
        for label, width, height in [("desktop", 1440, 1000), ("phone", 390, 844)]:
            page.set_viewport_size({"width": width, "height": height})
            sizes = page.get_by_role("button", name="Remove " + video.name, exact=True).evaluate(
                "el => ({remove:el.getBoundingClientRect().height, chip:el.parentElement.getBoundingClientRect().height, before:getComputedStyle(el,'::before').content})")
            sizes["send"] = page.get_by_role("button", name="Send message", exact=True).evaluate("el => el.getBoundingClientRect().height")
            expected = (24, 28) if label == "desktop" else (22, 26)
            assert (sizes["remove"], sizes["chip"]) == expected, sizes
            assert sizes["send"] == expected[0] and sizes["before"] in ["none", "normal"], sizes
            result[label + "Controls"] = sizes
            page.screenshot(path=str(shots / f"ppm312-{label}.png"), full_page=True)
            result["screenshots"].append(str(shots / f"ppm312-{label}.png"))
        page.get_by_role("button", name="Send message", exact=True).click()
        deadline = time.time() + 600
        while time.time() < deadline:
            memory_gate()
            page.wait_for_timeout(1000)
            if any(e.get("type") == "done" for e in events): break
        result["sentNativeAttachment"] = any(m.get("mediaPaths") for m in sent)
        result["done"] = any(e.get("type") == "done" for e in events)
        result["errors"] = [e.get("message") for e in events if e.get("type") == "error"]
        result["answer"] = "".join(e.get("content", e.get("text", "")) for e in events if e.get("type") == "text")
        (out / "events.json").write_text(json.dumps(events, ensure_ascii=False), encoding="utf-8")
        browser.close()
    assert result["sentNativeAttachment"] and result["done"] and not result["errors"], "Native media turn did not complete"
finally:
    # Capture only descendants of this exact scratch server, never unrelated processes.
    query = subprocess.run(["powershell.exe", "-NoProfile", "-Command",
        "Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId | ConvertTo-Json -Compress"],
        capture_output=True, text=True, creationflags=subprocess.CREATE_NO_WINDOW)
    rows = json.loads(query.stdout); owned = [server.pid]
    for parent in owned:
        owned.extend(r["ProcessId"] for r in rows if r["ParentProcessId"] == parent and r["ProcessId"] not in owned)
    for pid in reversed(owned):
        try: os.kill(pid, 15)
        except OSError: pass
    result["stoppedPids"] = owned
    (auth_home / "auth.json").unlink(missing_ok=True)
    (out / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    log.close()
print(json.dumps({k:v for k,v in result.items() if k != "answer"}, ensure_ascii=True))
