"""The small arena as an ordinary UDP server. It knows nothing about browsers.

    python arena.py [PORT]
    browser-transport --dev --server 127.0.0.1:5000

Then open the page with ?server=zone. The packets are the ones described in
src/gateway/arena.rs.
"""

import math
import random
import select
import socket
import struct
import sys
import time

WIDTH, HEIGHT, WALL, TICK = 1600, 900, 45, 0.033


class Ship:
    def __init__(self, number):
        self.number = number
        self.x = random.uniform(60, WIDTH - 60)
        self.y = random.uniform(60, HEIGHT - 60)
        self.dx = self.dy = self.heading = 0.0
        self.keys = self.score = self.sent = 0
        self.heard = time.monotonic()

    def step(self):
        px = bool(self.keys & 2) - bool(self.keys & 1)
        py = bool(self.keys & 8) - bool(self.keys & 4)
        if px or py:
            self.heading = math.atan2(py, px)
            self.dx += 0.9 * px / math.hypot(px, py)
            self.dy += 0.9 * py / math.hypot(px, py)
        self.dx *= 0.95
        self.dy *= 0.95
        self.x = min(max(self.x + self.dx, WALL), WIDTH - WALL)
        self.y = min(max(self.y + self.dy, WALL), HEIGHT - WALL)

    def pack(self):
        turn = int(self.heading % math.tau / math.tau * 256) % 256
        flags = 2 if self.keys else 0
        return struct.pack(
            ">BHHBBB", self.number, int(self.x), int(self.y), turn, min(self.score, 255), flags
        )


def spark_place():
    return random.uniform(60, WIDTH - 60), random.uniform(60, HEIGHT - 60)


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 5000
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.bind(("127.0.0.1", port))
    print(f"arena on 127.0.0.1:{server.getsockname()[1]}", flush=True)
    players, spark, next_tick = {}, spark_place(), time.monotonic()
    while True:
        wait = max(0, next_tick - time.monotonic())
        if select.select([server], [], [], wait)[0]:
            try:
                packet, address = server.recvfrom(2048)
            except ConnectionResetError:
                continue  # Windows reports players who left this way.
            if len(packet) == 2 and packet[0] == 1:
                if address not in players and len(players) < 24:
                    used = {ship.number for ship in players.values()}
                    players[address] = Ship(min(set(range(1, 200)) - used))
                if address in players:
                    players[address].keys = packet[1] & 15
                    players[address].heard = time.monotonic()
            elif len(packet) == 5 and packet[0] == 2:
                server.sendto(packet, address)
        now = time.monotonic()
        if now < next_tick:
            continue
        next_tick = max(next_tick + TICK, now)
        players = {a: ship for a, ship in players.items() if now - ship.heard < 5}
        for ship in players.values():
            ship.step()
            if math.hypot(ship.x - spark[0], ship.y - spark[1]) < 34:
                ship.score += 1
                spark = spark_place()
        ships = b"".join(ship.pack() for ship in players.values())
        for address, ship in players.items():
            ship.sent += 1
            head = struct.pack(
                ">BIBHHB", 3, ship.sent, ship.number, int(spark[0]), int(spark[1]), len(players)
            )
            server.sendto(head + ships, address)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
