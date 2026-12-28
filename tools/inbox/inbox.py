#!/usr/bin/env python3
"""The inbox for VoIPC's problem reports: takes sealed reports, keeps them 30 days, reads none.

Listens on 127.0.0.1 behind a web server that does the TLS (README.md). Python's standard library
only. It stores no address and no time beyond the file's own, and it cannot open a report: the
private key stays on the developer's machine.

    INBOX_PORT   the local port (8790)
    INBOX_PING   an address told "2 new reports", never what is in them: `{text}` in it is replaced
                 (Telegram), without that the text is posted to it (ntfy)
"""

import hashlib
import ipaddress
import os
import threading
import time
import urllib.parse
import urllib.request
from collections import defaultdict, deque
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

PATH = "/voipc-feedback"
# crates/voipc-crypto/src/feedback.rs MAX_SEALED
MAX_REPORT = 256 * 1024
MAX_STORED = 200 * 1024 * 1024
PER_HOUR = 5
PER_DAY = 200
# Of the day's, for one IPv6 /48 or IPv4 /24: a house has many /64s
PER_NET = 20
# Seconds a report's body may take in all, and how many may be on their way at once
BODY_TIME = 30
MAX_OPEN = 32
KEEP = 30 * 24 * 3600
PING_EVERY = 15 * 60
LETTERS = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"


def reference(sealed: bytes) -> str:
    """A report's name, as the app works it out too (feedback.rs `reference`)."""
    bits = int.from_bytes(hashlib.sha256(sealed).digest()[:5], "big")
    name = "".join(LETTERS[bits >> (35 - 5 * i) & 31] for i in range(8))
    return f"{name[:4]}-{name[4:]}"


def sender(address: str) -> str:
    """What a budget is kept under: an IPv6 household is its /64."""
    try:
        ip = ipaddress.ip_address(address.strip())
    except ValueError:
        return "unknown"
    return str(ipaddress.ip_network((ip, 64), strict=False)) if ip.version == 6 else str(ip)


def net_of(who: str) -> str:
    """What a day's share is kept under: `who` with everybody around it."""
    try:
        net = ipaddress.ip_network(who)
    except ValueError:
        return who
    return str(net.supernet(new_prefix=48 if net.version == 6 else 24))


def size(f: Path) -> int:
    """0 for one that was fetched meanwhile."""
    try:
        return f.stat().st_size
    except FileNotFoundError:
        return 0


class Inbox:
    def __init__(self, folder: Path):
        self.folder = folder
        self.lock = threading.Lock()
        self.hour: dict[str, deque[float]] = defaultdict(deque)
        self.day: deque[tuple[float, str]] = deque()
        self.open = threading.BoundedSemaphore(MAX_OPEN)
        self.unsaid = 0
        self.pinged = 0.0

    def allows(self, who: str, now: float) -> bool:
        """Takes one report off `who`'s hour, if there is one left."""
        with self.lock:
            mine = self.hour[who]
            while mine and mine[0] < now - 3600:
                mine.popleft()
            if len(mine) >= PER_HOUR:
                return False
            mine.append(now)
            return True

    def allows_today(self, who: str, now: float) -> bool:
        """Takes one report off the day's and the share of `who`'s net in it. Once the report is
        here, or announcing some would use up everybody's day."""
        net = net_of(who)
        with self.lock:
            while self.day and self.day[0][0] < now - 86400:
                self.day.popleft()
            if len(self.day) >= PER_DAY or sum(n == net for _, n in self.day) >= PER_NET:
                return False
            self.day.append((now, net))
            return True

    def keep(self, sealed: bytes) -> str | None:
        """Stores a report under its reference; None when the disk's share is used up."""
        with self.lock:
            if sum(size(f) for f in self.folder.glob("*-*")) + len(sealed) > MAX_STORED:
                return None
            name = reference(sealed)
            part = self.folder / "part"
            part.write_bytes(sealed)
            part.chmod(0o600)
            part.rename(self.folder / name)
            self.unsaid += 1
            return name

    def sweep(self, now: float) -> None:
        """Reports past their 30 days, and addresses past their hour."""
        with self.lock:
            for f in self.folder.glob("*-*"):
                try:
                    if f.stat().st_mtime < now - KEEP:
                        f.unlink()
                except FileNotFoundError:
                    pass  # Fetched meanwhile
            for who in [w for w, times in self.hour.items() if not times or times[-1] < now - 3600]:
                del self.hour[who]

    def ping(self, address: str, now: float) -> None:
        with self.lock:
            if not self.unsaid or now < self.pinged + PING_EVERY:
                return
            text = f"{self.unsaid} new VoIPC report{'s' if self.unsaid > 1 else ''}"
            self.unsaid, self.pinged = 0, now
        if "{text}" in address:
            urllib.request.urlopen(address.replace("{text}", urllib.parse.quote(text)), timeout=20).close()
        elif address:
            urllib.request.urlopen(address, text.encode(), timeout=20).close()


def handler(inbox: Inbox) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        timeout = 10

        def do_POST(self) -> None:
            length = self.headers.get("Content-Length", "")
            if self.path != PATH:
                return self.answer(404)
            if not length.isdecimal() or not 0 < int(length) <= MAX_REPORT:
                return self.answer(413)
            # The last entry is the one our own web server wrote; any before it are the sender's word
            who = sender(self.headers.get("X-Forwarded-For", self.client_address[0]).split(",")[-1])
            if not inbox.allows(who, time.time()):
                return self.answer(429)
            if not inbox.open.acquire(blocking=False):
                return self.answer(503)
            try:
                sealed = self.body(int(length))
            finally:
                inbox.open.release()
            if len(sealed) != int(length):
                return self.answer(400)
            if not inbox.allows_today(who, time.time()):
                return self.answer(429)
            name = inbox.keep(sealed)
            return self.answer(200, name) if name else self.answer(507)

        def body(self, length: int) -> bytes:
            """What came of it within `BODY_TIME`: `timeout` alone is for each piece."""
            until = time.monotonic() + BODY_TIME
            got = b""
            while len(got) < length and time.monotonic() < until:
                piece = self.rfile.read1(length - len(got))
                if not piece:
                    break
                got += piece
            return got

        def answer(self, status: int, text: str = "") -> None:
            self.send_response_only(status)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(text)))
            # A browser's report comes from the page of any relay
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Connection", "close")
            self.close_connection = True
            self.end_headers()
            self.wfile.write(text.encode())

        def log_message(self, *_: object) -> None:
            """Says nothing: a line would hold an address."""

    return Handler


def tend(inbox: Inbox, address: str, now: float) -> None:
    """The minute's work. Nothing in it may end the process: its budgets go with it."""
    for work in (lambda: inbox.sweep(now), lambda: inbox.ping(address, now)):
        try:
            work()
        except Exception as e:
            print(f"the sweep or the ping did not work: {e.__class__.__name__}", flush=True)


def main() -> None:
    inbox = Inbox(Path(os.environ.get("STATE_DIRECTORY", "reports")))
    inbox.folder.mkdir(mode=0o700, exist_ok=True)
    server = ThreadingHTTPServer(("127.0.0.1", int(os.environ.get("INBOX_PORT", "8790"))), handler(inbox))
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    while True:
        tend(inbox, os.environ.get("INBOX_PING", ""), time.time())
        time.sleep(60)


if __name__ == "__main__":
    main()
