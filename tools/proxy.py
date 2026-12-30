#!/usr/bin/env python3
"""An http proxy on this machine only that knows nothing but CONNECT, for the test of the way
through one.

    python tools/proxy.py PORT RELAY_PORT FILE

Whatever name a tunnel is asked for, it leads to 127.0.0.1:RELAY_PORT -- so a name that no DNS
knows is reached through here and in no other way.  A name that begins with "closed." is
refused (503).  Each request becomes a line in FILE: what was asked for, and the credentials.
"""
import base64
import http.server
import socket
import socketserver
import sys
import threading


def pump(a, b):
    try:
        while data := a.recv(65536):
            b.sendall(data)
    except OSError:
        pass
    # (the other direction ends with this one)
    for s in (a, b):
        try:
            s.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass


class Proxy(http.server.BaseHTTPRequestHandler):
    # (nothing read ahead: what follows the request belongs to the tunnel)
    rbufsize = 0

    def do_CONNECT(self):
        who = self.headers.get("Proxy-Authorization", "").removeprefix("Basic ")
        with open(sys.argv[3], "a", encoding="utf-8") as f:
            f.write(f"{self.path} {base64.b64decode(who).decode()}\n")
        self.close_connection = True
        if self.path.startswith("closed."):
            self.send_response(503)
            self.end_headers()
            return
        with socket.create_connection(("127.0.0.1", int(sys.argv[2]))) as far:
            self.send_response(200)
            self.end_headers()
            back = threading.Thread(target=pump, args=(far, self.connection), daemon=True)
            back.start()
            pump(self.connection, far)
            back.join()

    def log_message(self, *args):
        pass


class Server(http.server.ThreadingHTTPServer):
    # (without asking for the machine's full name first, which takes minutes on some systems)
    def server_bind(self):
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


Server(("127.0.0.1", int(sys.argv[1])), Proxy).serve_forever()
