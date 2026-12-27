"""python3 -m unittest discover tools/inbox"""

import http.client
import os
import tempfile
import threading
import unittest
from http.server import ThreadingHTTPServer
from pathlib import Path

import inbox as box


class InboxTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.inbox = box.Inbox(Path(self.dir.name))
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), box.handler(self.inbox))
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.dir.cleanup()

    def post(self, body=b"sealed", who="203.0.113.7", path=box.PATH, headers=None):
        c = http.client.HTTPConnection("127.0.0.1", self.server.server_port, timeout=5)
        c.request("POST", path, body, {"X-Forwarded-For": who, **(headers or {})})
        r = c.getresponse()
        return r.status, r.read().decode(), r

    def kept(self):
        return sorted(f.name for f in Path(self.dir.name).iterdir())

    def test_a_report_is_kept_under_the_name_the_app_works_out(self):
        # crates/voipc-crypto/src/feedback/tests.rs holds the same pair
        self.assertEqual(box.reference(b"voipc"), "4GMB-6F0R")
        status, name, r = self.post(b"voipc")
        self.assertEqual((status, name), (200, "4GMB-6F0R"))
        self.assertEqual(r.getheader("Access-Control-Allow-Origin"), "*")
        self.assertEqual(self.kept(), ["4GMB-6F0R"])
        f = Path(self.dir.name) / name
        self.assertEqual(f.read_bytes(), b"voipc")
        self.assertEqual(f.stat().st_mode & 0o777, 0o600)

    def test_what_is_no_report_is_refused_and_not_kept(self):
        self.assertEqual(self.post(b"")[0], 413)
        self.assertEqual(self.post(b"x", headers={"Content-Length": str(box.MAX_REPORT + 1)})[0], 413)
        self.assertEqual(self.post(path="/other")[0], 404)
        self.assertEqual(self.post(b"x", headers={"Content-Length": "-5"})[0], 413)
        self.assertEqual(self.kept(), [])

    def test_five_an_hour_from_one_address_and_one_house_is_one(self):
        for i in range(box.PER_HOUR):
            self.assertEqual(self.post(b"%d" % i, who="2001:db8:1:2::%d" % i)[0], 200)
        self.assertEqual(self.post(b"x", who="2001:db8:1:2:ffff::1")[0], 429)
        self.assertEqual(self.post(b"x", who="2001:db8:1:3::1")[0], 200)
        # Only the web server's own entry counts, or anybody could name another address each time
        self.assertEqual(self.post(b"y", who="198.51.100.1, 2001:db8:1:2::9")[0], 429)

    def test_the_budgets_come_back(self):
        for _ in range(box.PER_HOUR):
            self.assertTrue(self.inbox.allows("a", 1000.0))
        self.assertFalse(self.inbox.allows("a", 1000.0 + 3599))
        self.assertTrue(self.inbox.allows("a", 1000.0 + 3601))
        for i in range(box.PER_DAY):
            self.inbox.allows(f"b{i}", 5000.0)
        self.assertFalse(self.inbox.allows("new", 5000.0))
        self.assertTrue(self.inbox.allows("new", 5000.0 + 86401))

    def test_a_full_disk_share_takes_no_more(self):
        (Path(self.dir.name) / "AAAA-AAAA").write_bytes(b"")
        os.truncate(Path(self.dir.name) / "AAAA-AAAA", box.MAX_STORED)
        self.assertEqual(self.post()[0], 507)

    def test_the_sweep_takes_what_is_30_days_old_and_forgets_addresses(self):
        self.post(b"old")
        self.post(b"new")
        old = Path(self.dir.name) / box.reference(b"old")
        os.utime(old, (0, 0))
        now = (Path(self.dir.name) / box.reference(b"new")).stat().st_mtime + 3601
        self.inbox.sweep(now)
        self.assertEqual(self.kept(), [box.reference(b"new")])
        self.assertEqual(dict(self.inbox.hour), {})

    def test_the_ping_says_how_many_and_not_too_often(self):
        said = []
        real, box.urllib.request.urlopen = box.urllib.request.urlopen, lambda *a, **_: said.append(a) or open(os.devnull)
        try:
            self.inbox.ping("https://ntfy.example/x", 1e6)
            self.post(b"1")
            self.post(b"2")
            self.inbox.ping("https://ntfy.example/x", 1e6)
            self.post(b"3")
            self.inbox.ping("https://ntfy.example/x", 1e6 + 60)
            self.inbox.ping("https://t.example/?text={text}", 1e6 + box.PING_EVERY)
        finally:
            box.urllib.request.urlopen = real
        self.assertEqual(said, [("https://ntfy.example/x", b"2 new VoIPC reports"), ("https://t.example/?text=1%20new%20VoIPC%20report",)])


if __name__ == "__main__":
    unittest.main()
