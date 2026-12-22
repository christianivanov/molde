#!/usr/bin/env python3
"""Renders video.html with headless Chrome and ffmpeg, all on this machine.

    demo/render.py OUT.mp4            the video
    demo/render.py DIR 1.5,12,30      single frames, as DIR/1.5.png and so on
"""
import base64
import http.server
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import urllib.parse

CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
PAGE = pathlib.Path(__file__).with_name("video.html").read_bytes()
out = pathlib.Path(sys.argv[1])
times = sys.argv[2] if len(sys.argv) > 2 else ""
done = threading.Event()
encoder = None
if times:
    out.mkdir(parents=True, exist_ok=True)
else:
    encoder = subprocess.Popen(
        ["ffmpeg", "-y", "-loglevel", "error", "-f", "image2pipe", "-framerate", "30", "-c:v", "png", "-i", "-",
         "-c:v", "libx264", "-preset", "medium", "-crf", "16", "-pix_fmt", "yuv420p", "-movflags", "+faststart", out],
        stdin=subprocess.PIPE)


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, body=b""):
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self.reply(PAGE if self.path.startswith("/?") else b"")

    def do_POST(self):
        url = urllib.parse.urlparse(self.path)
        body = base64.b64decode(self.rfile.read(int(self.headers.get("Content-Length") or 0)))
        if url.path == "/done":
            done.set()
        elif encoder:
            encoder.stdin.write(body)
        else:
            (out / (urllib.parse.parse_qs(url.query)["t"][0] + ".png")).write_bytes(body)
        self.reply()


server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
threading.Thread(target=server.serve_forever, daemon=True).start()
profile = tempfile.mkdtemp()
chrome = subprocess.Popen(
    [CHROME, "--headless=new", "--disable-gpu", "--no-first-run", f"--user-data-dir={profile}",
     f"http://127.0.0.1:{server.server_port}/?render={times}"], stderr=subprocess.DEVNULL)
finished = done.wait(timeout=540)
chrome.terminate()
chrome.wait()
shutil.rmtree(profile, ignore_errors=True)
if encoder:
    encoder.stdin.close()
    encoder.wait()
sys.exit(0 if finished else "timed out")
