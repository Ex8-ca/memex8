"""Memories must survive a Qdrant crash straight after Slumber.

Qdrant 1.17.0 cannot read back guarded single-memory writes from its own log, so
it crash-loops when it restarts with one still pending. 1.17.1 fixed it.

Run after cargo build: python3 tests/test_qdrant_restart.py
Set MEMEX8_TEST_QDRANT_IMAGE to check another release. Disposable containers only.
"""
import json
import os
import subprocess
import unittest

from test_certification import request, wait_ready
from test_consolidation import fixture

IMAGE = os.environ.get("MEMEX8_TEST_QDRANT_IMAGE", "qdrant/qdrant:v1.17.1")
AFFECTED = "qdrant/qdrant:v1.17.0"


def importance(q, id_):
    return q("/collections/memories/points/" + id_)["result"]["payload"]["importance"]


class QdrantRestartTests(unittest.TestCase):
    def test_slumber_updates_survive_a_database_crash(self):
        with fixture(qdrant_image=IMAGE) as f:
            plain, certified = [f["api"]("/memories", {"content": text}, "POST")["id"]
                                for text in ("Orchard gate opens at dawn", "Harbour ledger closes on Friday")]
            f["q"]("/collections/memories/points/payload?wait=true", {"points": [plain, certified], "payload": {
                "importance": 0.8, "last_accessed": "2026-01-01T00:00:00Z"}}, "POST")
            f["api"](f"/memories/{certified}/certify", {}, "POST")
            f["api"]("/slumber/trigger", {}, "POST")
            decayed = importance(f["q"], plain)
            self.assertLess(decayed, 0.8, "Slumber did not write, so this proves nothing")

            # Kill, not stop: every recent write must be recovered from the log.
            subprocess.run(["docker", "kill", f["container"]], check=True, stdout=subprocess.DEVNULL)
            subprocess.run(["docker", "start", f["container"]], check=True, stdout=subprocess.DEVNULL)
            ports = json.loads(subprocess.check_output([
                "docker", "inspect", "--format", "{{json .NetworkSettings.Ports}}", f["container"]], text=True))
            self.assertTrue(ports.get("6333/tcp"), "Qdrant did not come back after the crash")
            url = "http://127.0.0.1:" + ports["6333/tcp"][0]["HostPort"]
            try:
                wait_ready(url + "/readyz")
            except OSError:
                self.fail("Qdrant did not come back after the crash")
            after = lambda path: request(url + path)
            self.assertAlmostEqual(importance(after, plain), decayed, places=5)
            self.assertAlmostEqual(importance(after, certified), 0.8, places=5)

    def test_startup_warns_only_about_the_affected_release(self):
        for image, warned in ((AFFECTED, True), (IMAGE, False)):
            with self.subTest(image=image), fixture(qdrant_image=image) as f:
                log = (f["work"] / "server.log").read_text()
                self.assertEqual("Qdrant 1.17.0 can fail to restart" in log, warned)


if __name__ == "__main__":
    unittest.main(verbosity=2)
