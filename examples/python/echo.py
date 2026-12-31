"""Sends every UDP packet back to where it came from.

    python echo.py [PORT]
"""

import socket
import sys


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 5000
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind(("127.0.0.1", port))
    print(f"echo on 127.0.0.1:{server.getsockname()[1]}", flush=True)
    while True:
        try:
            packet, address = server.recvfrom(65535)
        except ConnectionResetError:
            continue  # Windows reports players who left this way.
        server.sendto(packet, address)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
