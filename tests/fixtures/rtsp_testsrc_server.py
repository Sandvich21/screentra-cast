#!/usr/bin/env python3
"""Synthetic RTSP camera for the Phase 5 tests: no real camera is ever involved.

ffmpeg's `testsrc` is encoded to MJPEG and sent as RTP to a local UDP port; this process serves it over RTSP with
TCP-interleaved transport only (DESCRIBE / SETUP / PLAY / TEARDOWN; UDP transport is refused with 461).  Optional
Basic auth (`--user u --password p`) answers 401 without the right credential.  Listens on 127.0.0.1 only.
Usage: rtsp_testsrc_server.py PORT [--user U --password P] [--ffmpeg /usr/bin/ffmpeg]
"""
import argparse, base64, ctypes, os, signal, socket, subprocess, sys, tempfile, threading, time

ap = argparse.ArgumentParser()
ap.add_argument("port", type=int)
ap.add_argument("--user")
ap.add_argument("--password")
ap.add_argument("--ffmpeg", default="/usr/bin/ffmpeg")
a = ap.parse_args()

# Bind the RTSP port first: a second copy on a busy port must fail before it starts an encoder (an orphaned
# encoder per failed start, restarted every second by a keepalive loop, once exhausted a test VM's memory).
srv = socket.socket()
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", a.port))
srv.listen(8)


def _die_with_parent():
    # PR_SET_PDEATHSIG: the encoder gets SIGKILL when this process exits, however it exits.
    ctypes.CDLL("libc.so.6", use_errno=True).prctl(1, signal.SIGKILL)


udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
udp.bind(("127.0.0.1", 0))
rtp_port = udp.getsockname()[1]
sdp_path = os.path.join(tempfile.mkdtemp(prefix="rtsp-testsrc-"), "s.sdp")
ff = subprocess.Popen([a.ffmpeg, "-nostdin", "-loglevel", "error", "-re", "-f", "lavfi", "-i",
                       "testsrc=size=320x240:rate=5", "-pix_fmt", "yuvj420p", "-c:v", "mjpeg", "-q:v", "8", "-huffman", "default", "-f", "rtp", "-sdp_file", sdp_path,
                       f"rtp://127.0.0.1:{rtp_port}?pkt_size=1200"], stdin=subprocess.DEVNULL, preexec_fn=_die_with_parent)
for _ in range(200):
    if os.path.exists(sdp_path) and os.path.getsize(sdp_path) > 0:
        break
    time.sleep(0.05)
else:
    ff.kill()
    sys.exit("encoder did not start")
sdp = open(sdp_path).read().replace("\r\n", "\n").strip().split("\n")
sdp = [l for l in sdp if not l.startswith("c=")]
out = []
for l in sdp:
    out.append(l)
    if l.startswith("s="):
        out.append("c=IN IP4 0.0.0.0")
    if l.startswith("m=video"):
        out[-1] = "m=video 0 RTP/AVP 26"
out.append("a=control:track0")
SDP = "\r\n".join(out) + "\r\n"

players = []
lock = threading.Lock()

def pump():
    while True:
        pkt, _ = udp.recvfrom(65535)
        with lock:
            for c in list(players):
                try:
                    c.sendall(b"$\x00" + len(pkt).to_bytes(2, "big") + pkt)
                except OSError:
                    players.remove(c)

threading.Thread(target=pump, daemon=True).start()
expected = None
if a.user is not None:
    expected = "Basic " + base64.b64encode(f"{a.user}:{a.password}".encode()).decode()

def serve(c):
    buf = b""
    while True:
        try:
            d = c.recv(4096)
        except OSError:
            return
        if not d:
            return
        buf += d
        while b"\r\n\r\n" in buf:
            head, buf = buf.split(b"\r\n\r\n", 1)
            lines = head.decode("latin1").split("\r\n")
            method = lines[0].split(" ")[0]
            hdr = {}
            for l in lines[1:]:
                if ":" in l:
                    k, v = l.split(":", 1)
                    hdr[k.strip().lower()] = v.strip()
            cseq = hdr.get("cseq", "0")
            def reply(code, extra="", body=""):
                msg = f"RTSP/1.0 {code}\r\nCSeq: {cseq}\r\n{extra}"
                if body:
                    msg += f"Content-Length: {len(body)}\r\n"
                c.sendall((msg + "\r\n" + body).encode())
            if expected and method != "OPTIONS" and hdr.get("authorization") != expected:
                reply("401 Unauthorized", 'WWW-Authenticate: Basic realm="testsrc"\r\n')
                continue
            if method == "OPTIONS":
                reply("200 OK", "Public: DESCRIBE, SETUP, PLAY, TEARDOWN\r\n")
            elif method == "DESCRIBE":
                reply("200 OK", "Content-Type: application/sdp\r\n", SDP)
            elif method == "SETUP":
                tr = hdr.get("transport", "")
                if "interleaved" not in tr and "TCP" not in tr:
                    reply("461 Unsupported Transport")
                    continue
                reply("200 OK", "Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\nSession: 12345678\r\n")
            elif method == "PLAY":
                reply("200 OK", "Session: 12345678\r\n")
                with lock:
                    players.append(c)
            elif method == "TEARDOWN":
                reply("200 OK")
                return
            else:
                reply("405 Method Not Allowed")

print("READY", flush=True)
try:
    while True:
        c, _ = srv.accept()
        threading.Thread(target=serve, args=(c,), daemon=True).start()
finally:
    ff.kill()
