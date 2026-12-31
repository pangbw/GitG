"""限速 git:// 代理：127.0.0.1:19418 -> git daemon 9418。
两个方向都限速（fetch 的 pack 是 server->client 方向，原来只限了 client->server）。"""
import socket, threading, time

LISTEN = ('127.0.0.1', 19418)
TARGET = ('127.0.0.1', 9418)
RATE = 1.5 * 1024 * 1024  # 1.5MB/s


def pipe(src, dst, limit):
    try:
        while True:
            data = src.recv(65536)
            if not data:
                break
            dst.sendall(data)
            if limit:
                time.sleep(len(data) / limit)
    except Exception:
        pass
    finally:
        try:
            dst.shutdown(socket.SHUT_WR)
        except Exception:
            pass


srv = socket.socket()
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(LISTEN)
srv.listen(5)
while True:
    c, _ = srv.accept()
    try:
        t = socket.create_connection(TARGET)
    except Exception:
        c.close()
        continue
    threading.Thread(target=pipe, args=(c, t, RATE), daemon=True).start()
    threading.Thread(target=pipe, args=(t, c, RATE), daemon=True).start()
