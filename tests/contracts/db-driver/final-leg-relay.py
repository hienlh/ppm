#!/usr/bin/env python3
"""Runs INSIDE the disposable sshd container, between the SSH server and the database it forwards to, so a fixture can read
off the wire what the last leg of an SSH tunnel carried: that leg is plain TCP from the SSH server to the database, and only
TLS between the PPM server and the database keeps it private.

  final-leg-relay.py <listen-port> <database-port> <database-password>

Listens on 0.0.0.0:<listen-port> (the published admin port arrives on the bridge address) (the port the SSH server is asked for), relays to 127.0.0.1:<database-port>, and prints one JSON
line to stdout per connection when it ends (the host follows `docker logs`):
  {"ev":"close","id":N,"channel":"tls"|"plain","sslRequest":bool,"hello":bool,"plainMarkers":[...],"passwordInClear":bool}
A marker is any `tlsmark-(ts|rs)-<id>` the client sent in clear text; `passwordInClear` says the database password crossed as is
(MySQL's full authentication over a connection the driver wrongly trusted). Nothing else of the stream is kept.
"""
import asyncio, itertools, json, re, sys

MARK = re.compile(rb"tlsmark-(?:ts|rs)-[a-z0-9]+")
PG_SSL_REQUEST = b"\x00\x00\x00\x08\x04\xd2\x16\x2f"
seq = itertools.count(1)


class Conn:
    def __init__(self, password):
        self.id = next(seq)
        self.password = password
        self.head = bytearray()
        self.tail = b""
        self.markers = set()
        self.clear_password = False

    def client(self, data):
        if len(self.head) < 64:
            self.head += data[: 64 - len(self.head)]
        window = self.tail + data
        for m in MARK.findall(window):
            self.markers.add(m.decode())
        if self.password and self.password in window:
            self.clear_password = True
        self.tail = window[-(max(48, len(self.password) + 1)):]

    def summary(self, engine_port):
        h = bytes(self.head)
        if h[:8] == PG_SSL_REQUEST:
            request, hello = True, len(h) > 9 and h[8] == 0x16 and h[9] == 0x03
        else:
            # MySQL: the 32-byte SSL request (CLIENT_SSL set), then the TLS ClientHello.
            request = len(h) >= 8 and h[0:3] == b"\x20\x00\x00" and h[3] == 1 and bool(int.from_bytes(h[4:8], "little") & 0x800)
            hello = request and len(h) > 37 and h[36] == 0x16 and h[37] == 0x03
        return {"sslRequest": request, "hello": hello, "channel": "tls" if hello else "plain",
                "plainMarkers": sorted(self.markers), "passwordInClear": self.clear_password}


async def main():
    listen, upstream, password = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3].encode()

    async def pump(reader, writer, on_data):
        try:
            while data := await reader.read(65536):
                if on_data:
                    on_data(data)
                writer.write(data)
                await writer.drain()
        except Exception:
            pass
        finally:
            try:
                writer.close()
            except Exception:
                pass

    async def handle(r, w):
        conn = Conn(password)
        try:
            tr, tw = await asyncio.open_connection("127.0.0.1", upstream)
        except Exception:
            w.close()
            print(json.dumps({"ev": "close", "id": conn.id, "channel": "refused", "plainMarkers": [], "passwordInClear": False}), flush=True)
            return
        await asyncio.gather(pump(r, tw, conn.client), pump(tr, w, None))
        print(json.dumps({"ev": "close", "id": conn.id, **conn.summary(upstream)}, sort_keys=True), flush=True)

    server = await asyncio.start_server(handle, "0.0.0.0", listen)
    async with server:
        await server.serve_forever()


asyncio.run(main())
