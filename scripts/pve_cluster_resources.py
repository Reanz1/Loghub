"""Proxmox VE stand-in for local development.

Serves GET /api2/json/cluster/resources?type=vm over HTTPS from a JSON
fixture, with small random drift on cpu and mem of running guests so the
dashboard moves. Any other path is 404; a wrong or missing API token is 401.

Run with `python3 -I`. Standard library only.
"""

import argparse
import json
import random
import ssl
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

TOKEN = "PVEAPIToken=loghub@pve!hub=00000000-0000-0000-0000-000000000000"


def drift(fixture):
    out = []
    for g in fixture["data"]:
        g = dict(g)
        if g.get("status") == "running":
            g["cpu"] = round(min(1.0, max(0.0, g["cpu"] * random.uniform(0.8, 1.2))), 4)
            g["mem"] = int(min(g["maxmem"], max(0, g["mem"] * random.uniform(0.98, 1.02))))
        out.append(g)
    return {"data": out}


def handler_for(fixture):
    class Handler(BaseHTTPRequestHandler):
        server_version = "pve-standin"
        sys_version = ""

        def _send(self, status, body):
            data = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json;charset=UTF-8")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            url = urlsplit(self.path)
            if self.headers.get("Authorization") != TOKEN:
                self._send(401, {"data": None})
                return
            if url.path != "/api2/json/cluster/resources" or parse_qs(url.query).get("type") != ["vm"]:
                self._send(404, {"data": None})
                return
            self._send(200, drift(fixture))

        def log_message(self, fmt, *args):
            sys.stderr.write("pve-standin: " + (fmt % args) + "\n")

    return Handler


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--listen", default="127.0.0.1")
    p.add_argument("--port", type=int, default=8006)
    p.add_argument("--cert", required=True)
    p.add_argument("--key", required=True)
    p.add_argument("--fixture", required=True)
    a = p.parse_args()
    with open(a.fixture, encoding="utf-8") as f:
        fixture = json.load(f)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx.load_cert_chain(a.cert, a.key)
    srv = ThreadingHTTPServer((a.listen, a.port), handler_for(fixture))
    srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
    sys.stderr.write(f"pve-standin: listening on https://{a.listen}:{a.port}\n")
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
