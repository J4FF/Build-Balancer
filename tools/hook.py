#!/usr/bin/env python3
"""Takes messages over http on this machine only, for the tests of what the app sends to a phone.

    python tools/hook.py PORT FILE

Each POST becomes one line of JSON in FILE: its path, title (decoded, as ntfy does: RFC 2047),
content type and body.  A path that ends in /broken is answered 500, one that ends in /gone 404.
"""
import email.header
import http.server
import json
import socketserver
import sys


class Hook(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode("utf-8", "replace")
        title = self.headers.get("Title")
        if title:
            title = str(email.header.make_header(email.header.decode_header(title)))
        with open(sys.argv[2], "a", encoding="utf-8") as f:
            f.write(json.dumps({"path": self.path, "title": title, "type": self.headers.get("Content-Type"), "body": body}) + "\n")
        self.send_response(500 if self.path.endswith("/broken") else 404 if self.path.endswith("/gone") else 200)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass


class Server(http.server.ThreadingHTTPServer):
    # (without asking for the machine's full name first, which takes minutes on some systems)
    def server_bind(self):
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


Server(("127.0.0.1", int(sys.argv[1])), Hook).serve_forever()
