"""Real HTTP and disposable Qdrant; embedding fixture stays on loopback."""
import unittest
from urllib.error import HTTPError

from test_certification import request
from test_consolidation import fixture
from test_search_coverage import vector


class AwarenessTests(unittest.TestCase):
    def test_peek_does_not_reinforce_hits_or_their_neighbours(self):
        with fixture() as f:
            api = f["api"]
            query = "headers timeout"
            f["state"]["embedding_vectors"][query] = vector(1, 0)
            first, second = [api("/memories", {"content": text}, "POST")["id"]
                             for text in ("Check headers timeout", "Related transport rule")]
            f["q"]("/collections/memories/points?wait=true", {"points": [
                {"id": first, "vector": vector(1, 0), "payload": {
                    **api("/memories/" + first), "importance": 0.5,
                    "related_memory_ids": [second], "association_strengths": [0.8]}},
                {"id": second, "vector": vector(0, 1), "payload": {
                    **api("/memories/" + second), "importance": 0.5}},
            ]}, "PUT")

            def snapshot():
                return [api("/memories/" + mid) for mid in (first, second)]

            args = {"query": query, "limit": 1, "visibility": "private", "compact": True}
            with self.assertRaises(HTTPError) as denied:
                request(f["api_url"] + "/memories/peek", args, "POST")
            denied.exception.close()
            self.assertEqual(denied.exception.code, 401)
            before = snapshot()
            for _ in range(3):
                peek = api("/memories/peek", args, "POST")
                self.assertEqual([x["id"] for x in peek["results"]], [first])
            self.assertFalse(api("/memories/peek", {**args, "visibility": "public"}, "POST")["results"])
            self.assertEqual(snapshot(), before)
            search = api("/memories/search", args, "POST")
            self.assertEqual(peek["coverage"], search["coverage"])
            self.assertEqual(peek["results"][0]["id"], search["results"][0]["id"])
            self.assertAlmostEqual(peek["results"][0]["score"], search["results"][0]["score"], places=4)
            for old, new in zip(before, snapshot()):
                self.assertEqual(new["access_count"], old["access_count"] + 1)
                self.assertGreater(new["importance"], old["importance"])


if __name__ == "__main__":
    unittest.main()
