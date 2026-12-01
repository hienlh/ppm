#!/usr/bin/env python3
"""A byte relay (unix socket -> the container's loopback port) that also records what crossed the wire, so a fixture can say
whether a connection really was encrypted rather than trusting a driver's own report.

  tls-relay.py <socket> <port> <events-file> <tag> <postgres|mysql>

Per connection it appends two JSON lines to <events-file>: {"ev":"open",...} and, when the connection ends,
{"ev":"close", "channel": "tls"|"plain", "sslRequest", "serverAnswer" (PostgreSQL: S or N), "hello" (a TLS ClientHello followed the
request), "plainMarkers": [...]}. A marker is any `tlsmark-(ts|rs)-<id>` the client sent in clear text: a suite puts one in a query,
so a marker on the wire proves the statement was not encrypted. Nothing else of the stream is kept (no password, no data).
"""
import asyncio, itertools, json, os, re, sys

MARK = re.compile(rb"tlsmark-(?:ts|rs)-[a-z0-9]+")
PG_SSL_REQUEST = b"\x00\x00\x00\x08\x04\xd2\x16\x2f"
seq = itertools.count(1)

def emit(path, obj):
    with open(path, "a") as f:
        f.write(json.dumps(obj, sort_keys=True) + "\n")

class Conn:
    def __init__(self, tag, engine):
        self.id, self.tag, self.engine = next(seq), tag, engine
        self.head = bytearray()   # the first bytes the client sent
        self.answer = b""        # the first byte the server sent
        self.tail = b""
        self.markers = set()
        self.c2s = 0

    def client(self, data):
        self.c2s += len(data)
        if len(self.head) < 64:
            self.head += data[: 64 - len(self.head)]
        window = self.tail + data
        for m in MARK.findall(window):
            self.markers.add(m.decode())
        self.tail = window[-48:]

    def server(self, data):
        if not self.answer and data:
            self.answer = data[:1]

    def summary(self):
        h = bytes(self.head)
        if self.engine == "postgres":
            request = h[:8] == PG_SSL_REQUEST
            hello = request and len(h) > 9 and h[8] == 0x16 and h[9] == 0x03
            out = {"sslRequest": request, "serverAnswer": self.answer.decode() if request and self.answer in (b"S", b"N") else None}
        else:
            request = len(h) >= 8 and h[0:3] == b"\x20\x00\x00" and h[3] == 1 and bool(int.from_bytes(h[4:8], "little") & 0x800)
            hello = request and len(h) > 37 and h[36] == 0x16 and h[37] == 0x03
            out = {"sslRequest": request}
        out.update({"hello": hello, "channel": "tls" if hello else "plain", "plainMarkers": sorted(self.markers)})
        return out

async def main():
    sock, port, events, tag, engine = sys.argv[1], int(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5]

    async def pump(reader, writer, on_data):
        try:
            while data := await reader.read(65536):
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
        conn = Conn(tag, engine)
        emit(events, {"ev": "open", "id": conn.id, "tag": tag})
        try:
            tr, tw = await asyncio.open_connection("127.0.0.1", port)
        except Exception:
            w.close()
            emit(events, {"ev": "close", "id": conn.id, "tag": tag, "channel": "refused", "plainMarkers": []})
            return
        await asyncio.gather(pump(r, tw, conn.client), pump(tr, w, conn.server))
        emit(events, {"ev": "close", "id": conn.id, "tag": tag, **conn.summary()})

    if os.path.exists(sock):
        os.unlink(sock)
    server = await asyncio.start_unix_server(handle, sock)
    os.chmod(sock, 0o600)
    async with server:
        await server.serve_forever()

asyncio.run(main())
