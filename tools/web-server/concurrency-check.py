# Manual check: slow/aborted readers and a hung CRM must not block /healthz (server on :18783, CRM on :18792 that never answers).
import socket, threading, time, urllib.request
def health():
    t=time.time(); r=urllib.request.urlopen("http://127.0.0.1:18783/healthz",timeout=5).read(); return r,time.time()-t
socks=[]
# 20 clients that request the wasm and never read (slow readers)
for i in range(20):
    s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,4096); s.connect(("127.0.0.1",18783))
    s.send(b"GET /pkg/slicenv_bg.wasm HTTP/1.1\r\nHost: x\r\n\r\n"); socks.append(s)
# 5 clients that read a little then abort
for i in range(5):
    s=socket.socket(); s.connect(("127.0.0.1",18783)); s.send(b"GET /pkg/slicenv_bg.wasm HTTP/1.1\r\nHost: x\r\n\r\n"); s.recv(1000); s.close()
# 5 requests to the hung CRM (library tree -> DAV token call hangs on a slow upstream)
def hung():
    try: urllib.request.urlopen("http://127.0.0.1:18783/api/library/tree",timeout=60).read()
    except Exception as e: print("library:",type(e).__name__, str(e)[:60])
ths=[threading.Thread(target=hung) for _ in range(5)]
[t.start() for t in ths]
time.sleep(2)
worst=0
for i in range(10):
    r,dt=health(); worst=max(worst,dt); time.sleep(0.2)
print("healthz ok, worst %.3fs"%worst, r)
# normal page still loads meanwhile
t=time.time(); n=len(urllib.request.urlopen("http://127.0.0.1:18783/pkg/slicenv.js",timeout=10).read()); print("static js",n,"%.2fs"%(time.time()-t))
[t.join() for t in ths]
for s in socks: s.close()
time.sleep(1); print("after:",health())
