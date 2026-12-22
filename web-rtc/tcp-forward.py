#!/usr/bin/env python3
"""Forward TCP from listen_host:listen_port to 127.0.0.1:dest_port.

Used so a host process can reach Chrome DevTools, which binds only
localhost inside a network namespace.
"""
import socket
import sys
import threading


def pipe(src, dst):
    try:
        while True:
            data = src.recv(65536)
            if not data:
                break
            dst.sendall(data)
    except OSError:
        pass
    finally:
        try:
            src.shutdown(socket.SHUT_RD)
        except OSError:
            pass
        try:
            dst.shutdown(socket.SHUT_WR)
        except OSError:
            pass


def handle(client, dest_port):
    upstream = socket.create_connection(("127.0.0.1", dest_port))
    threading.Thread(target=pipe, args=(client, upstream), daemon=True).start()
    pipe(upstream, client)
    client.close()
    upstream.close()


def main():
    listen_host = sys.argv[1]
    listen_port = int(sys.argv[2])
    dest_port = int(sys.argv[3])
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((listen_host, listen_port))
    server.listen(16)
    print(f"forward {listen_host}:{listen_port} -> 127.0.0.1:{dest_port}", flush=True)
    while True:
        client, _ = server.accept()
        threading.Thread(target=handle, args=(client, dest_port), daemon=True).start()


if __name__ == "__main__":
    main()
