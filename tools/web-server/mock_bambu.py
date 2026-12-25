#!/usr/bin/env python3
"""Mock of the Bambu Cloud HTTP API and MQTT broker, to check the gateway's exact messages offline.
Usage: mock_bambu.py HTTP_PORT MQTT_PORT LOGFILE   (plain HTTP and plain MQTT, QoS 0 only)."""
import json, socketserver, sys, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HTTP_PORT, MQTT_PORT, LOG = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
lock = threading.Lock()

def log(kind, **kw):
    with lock, open(LOG, "a") as f:
        f.write(json.dumps({"kind": kind, **kw}) + "\n")

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def _do(self):
        n = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(n) if n else b""
        path = self.path.split("?")[0]
        # never log the token itself, only whether the expected one arrived
        auth = self.headers.get("authorization")
        log("http", method=self.command, path=self.path, auth_ok=(auth == "Bearer MOCKTOKEN"), ctype=self.headers.get("content-type"),
            client=self.headers.get("x-bbl-client-type"), size=len(body),
            json=(json.loads(body) if body[:1] == b"{" else None))
        out = {}
        j = json.loads(body) if body[:1] == b"{" else {}
        bad = path.endswith("/user/login") and (not str(j.get("account", "")).strip() or not str(j.get("code", "")).strip() or j.get("code") != str(j.get("code")).strip() or j.get("account") != str(j.get("account")).strip() or "json" not in (self.headers.get("content-type") or ""))
        if bad:
            data = b'{"code":400,"error":"The server cannot or will not process the request due to something that is perceived to be a client error."}'
            self.send_response(400); self.send_header("content-type", "application/json"); self.send_header("content-length", str(len(data))); self.end_headers(); self.wfile.write(data); return
        if path.endswith("/my/preference"): out = {"uid": 12345}
        elif path.endswith("/user/login"): out = {"accessToken": "MOCKTOKEN"}
        elif path.endswith("/user/bind"): out = {"devices": [{"dev_id": "01P00A000000000", "name": "A1 mock", "online": True, "dev_product_name": "A1", "dev_access_code": "LANSECRET"}]}
        elif path.endswith("/user/project") and self.command == "POST":
            out = {"project_id": "100", "model_id": "MODEL1", "profile_id": "200", "upload_url": f"http://127.0.0.1:{HTTP_PORT}/s3/cfg", "upload_ticket": "T1"}
        elif path.endswith("/user/notification") and self.command == "GET": out = {"message": "success"}
        elif path.endswith("/user/upload"): out = {"urls": [{"url": f"http://127.0.0.1:{HTTP_PORT}/s3/file?sig=x"}]}
        elif path.endswith("/my/task"): out = {"id": 555}
        data = json.dumps(out).encode()
        self.send_response(200); self.send_header("content-type", "application/json"); self.send_header("content-length", str(len(data))); self.end_headers(); self.wfile.write(data)
    do_GET = do_POST = do_PUT = do_PATCH = _do

def rl(sock):
    mult, val = 1, 0
    while True:
        b = sock.recv(1)
        if not b: raise EOFError
        val += (b[0] & 127) * mult
        if not b[0] & 128: return val
        mult *= 128

def pub(sock, topic, payload):
    t = topic.encode(); body = len(t).to_bytes(2, "big") + t + payload
    l = len(body); enc = b""
    while True:
        d = l % 128; l //= 128
        enc += bytes([d | (128 if l else 0)])
        if not l: break
    sock.sendall(b"\x30" + enc + body)

class M(socketserver.BaseRequestHandler):
    def handle(self):
        s = self.request
        try:
            while True:
                h = s.recv(1)
                if not h: return
                n = rl(s); data = b""
                while len(data) < n: data += s.recv(n - len(data))
                t = h[0] >> 4
                if t == 1:
                    i = 2 + int.from_bytes(data[:2], "big") + 4  # name, level, flags, keepalive
                    cid_len = int.from_bytes(data[i:i+2], "big"); i += 2 + cid_len
                    ul = int.from_bytes(data[i:i+2], "big"); user = data[i+2:i+2+ul].decode(); i += 2 + ul
                    pl = int.from_bytes(data[i:i+2], "big"); pw = data[i+2:i+2+pl].decode()
                    log("mqtt_connect", user=user, password_ok=(pw == "MOCKTOKEN"))
                    s.sendall(b"\x20\x02\x00\x00")
                elif t == 8:
                    s.sendall(b"\x90\x03" + data[:2] + b"\x00")
                elif t == 3:
                    tl = int.from_bytes(data[:2], "big"); topic = data[2:2+tl].decode(); payload = data[2+tl:]
                    msg = json.loads(payload); log("mqtt_publish", topic=topic, msg=msg)
                    rep = topic.replace("/request", "/report")
                    if "pushing" in msg:
                        pub(s, rep, json.dumps({"print": {"ams": {"ams": [{"id": "0", "tray": [{"id": "0", "tray_type": "PLA", "tray_color": "FF0000FF", "remain": 80}, {"id": "1", "tray_type": "PETG", "tray_color": "00FF00FF", "remain": 50}]}]}, "vt_tray": {"id": "254", "tray_type": ""}}}).encode())
                    elif msg.get("print", {}).get("command") == "project_file":
                        pub(s, rep, json.dumps({"print": {"command": "project_file", "result": "success", "sequence_id": msg["print"]["sequence_id"]}}).encode())
                elif t == 12:
                    s.sendall(b"\xd0\x00")
                elif t == 14:
                    return
        except Exception:
            return

class TS(socketserver.ThreadingTCPServer):
    allow_reuse_address = True; daemon_threads = True

threading.Thread(target=TS(("127.0.0.1", MQTT_PORT), M).serve_forever, daemon=True).start()
ThreadingHTTPServer(("127.0.0.1", HTTP_PORT), H).serve_forever()
