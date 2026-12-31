"""Local smoke test for an isolated LibreMusic instance, using only the bundled tone."""
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import json
import os

root = Path(os.environ["DOWNLOADS_DIR"])
if not (root / ".smoke-test").is_dir():
    raise RuntimeError("Use a disposable smoke test directory")
tone = (Path(__file__).resolve().parents[1] / "crates/server/tests/fixtures/tone.flac").read_bytes()
file = {"filename": "Prueba\\tono.flac", "size": len(tone)}


class Handler(BaseHTTPRequestHandler):
    def reply(self, data, code=200):
        encoded = json.dumps(data).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/api/v0/session":
            self.reply({"token": "smoke"})
        elif self.path == "/api/v0/searches":
            self.reply({"id": payload["id"]})
        elif self.path == "/api/v0/transfers/downloads/local" and payload == [file]:
            self.server.stage = 0
            self.reply(None, 201)
        else:
            self.reply(None, 404)

    def do_DELETE(self):
        self.reply(None)

    def do_GET(self):
        if self.path == "/api/v0/server":
            self.reply({"isLoggedIn": True})
        elif self.path.endswith("/responses"):
            self.reply([{"username": "local", "files": [file]}])
        elif self.path.startswith("/api/v0/searches/"):
            self.reply({"isComplete": True})
        elif self.path == "/api/v0/transfers/downloads/local":
            self.server.stage += 1
            complete = self.server.stage >= 3
            if self.server.stage == 3:
                with (root / "complete/tono.flac").open("xb") as output:
                    output.write(tone)
            self.reply({"username": "local", "directories": [{"files": [{
                **file,
                "bytesTransferred": len(tone) if complete else len(tone) // 2,
                "state": "Completed, Succeeded" if complete else "InProgress",
            }]}]})
        else:
            self.reply(None, 404)


with HTTPServer(("127.0.0.1", 0), Handler) as server:
    (root / ".smoke-test/port").write_text(str(server.server_port))
    server.serve_forever()
