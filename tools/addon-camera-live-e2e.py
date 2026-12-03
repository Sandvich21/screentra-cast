#!/usr/bin/env python3
"""Phase 5 live e2e on the 3920 throwaway instance against the synthetic camera (127.0.0.1 only).
Prints PASS/FAIL lines only; never prints a token, capability, ticket, password or credential."""
import json, os, secrets, socket, subprocess, sys, time, urllib.request, urllib.error
B = "http://127.0.0.1:3920"; D = "/home/tech/addon-phase5-test"
FIX = "/home/tech/screentra-cast-p5/tests/fixtures/rtsp_testsrc_server.py"
results = []
SECRETS = []
def check(name, cond, info=""):
    for s in SECRETS:
        info = str(info).replace(s, "<redacted>")
    results.append(bool(cond)); print(("PASS " if cond else "FAIL ") + name + (f" ({info})" if info else ""), flush=True)
def req(method, path, body=None, token=None, headers=None, raw=False, timeout=30, maxread=None):
    h = dict(headers or {})
    if body is not None: h["Content-Type"] = "application/json"
    if token: h["Authorization"] = "Bearer " + token
    r = urllib.request.Request(B + path, data=json.dumps(body).encode() if body is not None else None, headers=h, method=method)
    try:
        with urllib.request.urlopen(r, timeout=timeout) as resp:
            data = resp.read(maxread) if maxread else resp.read()
            return resp.status, (data if raw else (json.loads(data) if data else None)), {k.lower(): v for k, v in resp.headers.items()}
    except urllib.error.HTTPError as e:
        d = e.read()
        return e.code, (d if raw else d.decode("utf8", "replace")), {k.lower(): v for k, v in e.headers.items()}
def free_port():
    s = socket.socket(); s.bind(("127.0.0.1", 0)); p = s.getsockname()[1]; s.close(); return p

port = free_port(); cam_pw = secrets.token_urlsafe(12); SECRETS.append(cam_pw)
fake = subprocess.Popen([sys.executable, FIX, str(port), "--user", "cam", "--password", cam_pw], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
assert fake.stdout.readline().strip() == b"READY"
try:
    pw = open(f"{D}/admin_env_password").read().strip(); SECRETS.append(pw)
    st, lg, _ = req("POST", "/api/auth/login", {"username": "admin", "password": pw})
    check("admin login", st == 200 and isinstance(lg, dict) and "token" in lg, st)
    tok = lg["token"]; SECRETS.append(tok)
    req("DELETE", "/api/addons/_v2/screentra.camera/approvals/services", token=tok)  # clean start (earlier runs)
    st, lst, _ = req("GET", "/api/addons/_v2", token=tok)
    cam_addon = [a for a in (lst.get("addons", lst) if isinstance(lst, dict) else lst) if isinstance(a, dict) and a.get("id") == "screentra.camera"]
    check("screentra.camera seeded", bool(cam_addon), cam_addon and {k: cam_addon[0].get(k) for k in ("version", "tier", "state", "enabled")})
    # media before the services approval: the relay may not start
    st, virt, _ = req("POST", "/api/clients/virtual", {"name": "p5-camera-e2e-" + secrets.token_hex(3)}, tok)
    cid = virt["id"]
    st, capj, _ = req("GET", f"/api/clients/{cid}/player-capability/0", token=tok)
    cap = capj["capability"]; SECRETS.append(cap)
    H = {"X-SCREENTRA-PLAYER-CAPABILITY": cap}
    good = {"scheme": "rtsp", "host": "127.0.0.1", "port": port, "path": "/cam", "fps": 5, "width": 320, "clients": [], "credential": "cam:" + cam_pw}
    # ---- admin API hostile cases
    st, _, _ = req("GET", "/api/addons/_v2/_cameras"); check("list without session -> 401", st == 401, st)
    st, _, _ = req("PUT", "/api/addons/_v2/_cameras/front", good); check("put without session -> 401", st == 401, st)
    st, _, _ = req("PUT", "/api/addons/_v2/_cameras/front", dict(good, url="rtsp://x"), tok); check("unknown field -> 400", st == 400, st)
    for bad in [dict(good, host="u:p@127.0.0.1"), dict(good, path="/a b"), dict(good, scheme="http"), dict(good, fps=99), dict(good, credential="a\nb")]:
        st, _, _ = req("PUT", "/api/addons/_v2/_cameras/front", bad, tok); check("hostile camera field -> 400", st == 400, st)
    st, _, _ = req("PUT", "/api/addons/_v2/_cameras/..%2Fx", good, tok); check("bad camera id rejected", st in (400, 404), st)
    st, body, _ = req("PUT", "/api/addons/_v2/_cameras/front", good, tok); check("put camera", st == 200, st)
    st, body, _ = req("GET", "/api/addons/_v2/_cameras", token=tok)
    check("list never contains the credential", st == 200 and cam_pw not in json.dumps(body) and body["cameras"][0]["has_credential"] is True)
    # ---- media hostile cases (camera exists, client not granted, services not approved)
    M = "/api/addons/screentra.camera/media/front"
    st, _, _ = req("GET", M, raw=True); check("media without auth -> 401", st == 401, st)
    st, _, _ = req("GET", M + f"?client_id={cid}&player_capability=bogus", raw=True); check("media bad capability -> 401", st == 401, st)
    st, _, _ = req("GET", M + f"?client_id={cid}", headers=H, raw=True); check("media ungranted client -> 403", st == 403, st)
    st, _, _ = req("GET", M + f"/ticket?client_id={cid}", headers=H); check("ticket ungranted client -> 403", st == 403, st)
    st, _, _ = req("GET", M + "?ticket=1.x.00", raw=True); check("bogus ticket -> 401", st == 401, st)
    st, _, _ = req("GET", "/api/addons/screentra.weather/media/front", headers=H, raw=True); check("media of another add-on -> 404", st == 404, st)
    st, _, _ = req("GET", "/api/addons/screentra.camera/media/NOPE", headers=H, raw=True); check("invalid camera id -> 404", st == 404, st)
    good["clients"] = [cid]
    st, _, _ = req("PUT", "/api/addons/_v2/_cameras/front", dict(good, credential=None) if False else {k: v for k, v in good.items() if k != "credential"}, tok); check("grant camera.view (credential kept)", st == 200, st)
    st, tj, _ = req("GET", M + f"/ticket?client_id={cid}", headers=H); check("ticket for granted client", st == 200 and "ticket=" in tj.get("url", ""), st)
    ticket_url = tj["url"]; SECRETS.append(ticket_url.split("ticket=")[1])
    st, _, _ = req("GET", ticket_url + "&snapshot=1", raw=True, timeout=30)
    check("no services approval -> relay refused", st in (403, 404, 503), st)
    # ---- approve services, then stream
    st, _, _ = req("POST", "/api/addons/_v2/screentra.camera/approvals/services", {}, tok); check("services approval granted", st == 200, st)
    t0 = time.time(); st, img, hd = req("GET", ticket_url + "&snapshot=1", raw=True, timeout=40)
    check("snapshot via ticket is a JPEG", st == 200 and img[:2] == b"\xff\xd8" and hd.get("content-type") == "image/jpeg", f"{st} {len(img) if isinstance(img, bytes) else 0} bytes in {time.time()-t0:.1f}s")
    st, chunk, hd = req("GET", ticket_url, raw=True, timeout=20, maxread=200000)
    check("MJPEG stream via ticket", st == 200 and hd.get("content-type", "").startswith("multipart/x-mixed-replace") and chunk.count(b"--frame") >= 2, f"{st} parts={chunk.count(b'--frame') if isinstance(chunk, bytes) else 0}")
    st, _, _ = req("GET", ticket_url.replace("/media/front", "/media/back"), raw=True); check("ticket of camera A on camera B -> 401", st == 401, st)
    st, sv, _ = req("GET", "/api/addons/_v2/_services", token=tok)
    relay = [s for s in sv.get("services", []) if s.get("component") == "relay@front"]
    check("relay@front supervised (sandbox + cgroup)", bool(relay) and relay[0].get("phase") == "running", relay and {k: relay[0].get(k) for k in ("phase", "enforced")})
    check("services status never shows the credential", cam_pw not in json.dumps(sv))
    check("relay network = one target", bool(relay) and relay[0]["network"]["targets"] == ["camera"], relay and relay[0]["network"])
    # ---- compat shim: legacy rtsp-stream widget through /camera-stream.mjpeg
    WID = "legacy-cam-" + secrets.token_hex(3)
    legacy_url = f"rtsp://cam:{cam_pw}@127.0.0.1:{port}/cam"
    layout = {"id": "", "name": "p5-camera-shim-" + secrets.token_hex(3), "page_type": "single", "timing_mode": "global", "duration": 15, "canvas_orientation": "landscape",
              "widgets": [{"id": WID, "widget_type": "camera", "x": 0, "y": 0, "w": 0.5, "h": 0.5, "z": 1,
                           "props": {"_addon_type": "rtsp-stream", "stream_url": legacy_url, "fit": "cover", "output_fps": 5, "output_width": 320}}]}
    st, saved, _ = req("POST", "/api/layouts", layout, tok); check("legacy layout saved", st in (200, 201), (st, str(saved)[:200]))
    lid = saved["id"]
    req("POST", f"/api/layouts/{lid}/publish", {}, tok)
    st, _, _ = req("PUT", f"/api/clients/{cid}/virtual", {"layout_id": lid}, tok); check("legacy layout assigned", st in (200, 201), st)
    S = f"/camera-stream.mjpeg?layout_id={lid}&widget_id={WID}&client_id={cid}&player_capability={cap}"
    st, chunk, hd = req("GET", S, raw=True, timeout=30, maxread=200000)
    check("shim /camera-stream.mjpeg streams via the add-on", st == 200 and chunk.count(b"--frame") >= 2, f"{st} parts={chunk.count(b'--frame') if isinstance(chunk, bytes) else 0}")
    st, sv, _ = req("GET", "/api/addons/_v2/_services", token=tok)
    check("shim runs relay@legacy-*", any(str(s.get("component", "")).startswith("relay@legacy-") for s in sv.get("services", [])))
    st, body, _ = req("GET", "/api/addons/_v2/_cameras", token=tok)
    check("migrated legacy camera has a credential, none visible", st == 200 and any(c["id"].startswith("legacy-") and c["has_credential"] for c in body["cameras"]) and cam_pw not in json.dumps(body))
    # ---- revoke: relays stop, media refused
    st, _, _ = req("DELETE", "/api/addons/_v2/screentra.camera/approvals/services", token=tok); check("services approval revoked", st == 200, st)
    time.sleep(2)
    st, sv, _ = req("GET", "/api/addons/_v2/_services", token=tok)
    check("relays stopped after revoke", not [s for s in sv.get("services", []) if str(s.get("component", "")).startswith("relay@")], [s.get("component") for s in sv.get("services", [])])
    st, tj2, _ = req("GET", M + f"/ticket?client_id={cid}", headers=H)
    st, _, _ = req("GET", tj2["url"] + "&snapshot=1", raw=True, timeout=20) if st == 200 else (st, None, None)
    check("media refused after revoke", st in (403, 404, 503), st)
    st, _, _ = req("DELETE", "/api/addons/_v2/_cameras/front", token=tok); check("delete camera", st == 200, st)
    open(f"{D}/e2e-ids.json", "w").write(json.dumps({"client": cid, "layout": lid}))
finally:
    fake.kill()
print(f"SUMMARY {sum(results)}/{len(results)} passed")
