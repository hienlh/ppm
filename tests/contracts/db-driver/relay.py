#!/usr/bin/env python3
"""A byte relay between a TCP port and a unix socket, so the sandbox keeps a private network namespace
and still reaches the one disposable database container the runner started.
  relay.py tcp2unix <port> <socket>   listens on 127.0.0.1:<port> (inside the sandbox), forwards to the socket
  relay.py unix2tcp <socket> <port> [count-file]
                                      listens on the socket (on the host), forwards to 127.0.0.1:<port> (the container);
                                      with a count-file, keeps the number of connections open to the container in it
"""
import asyncio, os, sys

async def pump(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    except Exception:
        pass
    finally:
        try:
            writer.close()
        except Exception:
            pass

open_now = 0

def publish(path, n):
    # Written beside the target and renamed, so a reader never sees half a number.
    tmp = path + ".tmp"
    with open(tmp, "w") as f:
        f.write(str(n))
    os.replace(tmp, path)

async def main():
    global open_now
    mode, a, b = sys.argv[1:4]
    count_file = sys.argv[4] if len(sys.argv) > 4 else None
    if count_file:
        publish(count_file, 0)
    if mode == "tcp2unix":
        async def handle(r, w):
            try:
                ur, uw = await asyncio.open_unix_connection(b)
            except Exception:
                w.close(); return
            await asyncio.gather(pump(r, uw), pump(ur, w))
        server = await asyncio.start_server(handle, "127.0.0.1", int(a))
    else:
        async def handle(r, w):
            try:
                tr, tw = await asyncio.open_connection("127.0.0.1", int(b))
            except Exception:
                w.close(); return
            global open_now
            open_now += 1
            if count_file:
                publish(count_file, open_now)
            try:
                await asyncio.gather(pump(r, tw), pump(tr, w))
            finally:
                open_now -= 1
                if count_file:
                    publish(count_file, open_now)
        if os.path.exists(a):
            os.unlink(a)
        server = await asyncio.start_unix_server(handle, a)
        os.chmod(a, 0o600)
    async with server:
        await server.serve_forever()

asyncio.run(main())
