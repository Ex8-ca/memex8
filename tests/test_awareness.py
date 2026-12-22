"""Real HTTP and disposable Qdrant; embedding fixture stays on loopback."""
import unittest
from urllib.error import HTTPError

from test_certification import request
from test_consolidation import fixture
from test_search_coverage import vector


def seed_decisions(f):
    from uuid import uuid4
    realms = [str(uuid4()), str(uuid4())]
    ids = []
    for i, value in enumerate(("60 seconds", "30 minutes", "10 seconds")):
        content = "Decision [timeout]: " + value
        mid = f["api"]("/memories", {"content": content}, "POST")["id"]
        scope = int(i == 2)
        f["q"]("/collections/memories/points/payload?wait=true", {
            "points": [mid], "payload": {"realm_id": realms[scope],
                "realm_name": ["Orchard", "Elsewhere"][scope],
                "ingested_at": f"2026-01-0{i+1}T00:00:00Z"}}, "POST")
        ids.append(mid)
    return ids


class AwarenessTests(unittest.TestCase):
    def test_owner_feedback_and_source_history(self):
        with fixture() as f:
            api = f["api"]
            old, new, other = seed_decisions(f)

            def intelligence(ids):
                result = api("/memories/intelligence", {"ids": ids}, "POST")
                return {row["id"]: row for row in result["items"]}

            original = api("/memories/" + new)
            info = intelligence([other, new, old])
            self.assertEqual(info[old]["decision"]["current"], new)
            self.assertEqual(info[new]["decision"]["prior"], [old])
            self.assertNotIn(other, info[new]["decision"]["supporting"])
            self.assertEqual(info[other]["decision"]["current"], other)
            self.assertIsNone(info[new]["confidence"])
            api(f'/memories/{old}/certify', {}, 'POST')
            self.assertEqual(intelligence([new, old])[new]['decision']['current'], old)
            api(f'/memories/{old}/certify', None, 'DELETE')
            self.assertEqual(intelligence([new, old])[new]['decision']['current'], new)
            feedback = "/memories/" + new + "/feedback"
            self.assertEqual(api(feedback, {"verdict": "useful"}, "POST")["status"], "recorded")
            info = intelligence([old, new])[new]
            self.assertEqual(info["useful"], 1)
            self.assertTrue(info["last_useful"])
            api(feedback, {"verdict": "outdated"}, "POST")
            args = {"query": original["content"], "min_score": 0, "compact": True}
            self.assertNotIn(new, [r["id"] for r in api("/memories/peek", args, "POST")["results"]])
            self.assertEqual(original["content"], api("/memories/" + new)["content"])
            api("/memories/" + old, None, "DELETE")
            remaining = intelligence([old, new])
            self.assertNotIn(old, str(remaining))
            with self.assertRaises(HTTPError) as missing:
                api("/memories/" + old + "/feedback", {"verdict": "useful"}, "POST")
            missing.exception.close()
            self.assertEqual(missing.exception.code, 404)

    def test_slumber_links_follow_current_evidence(self):
        with fixture() as f:
            api = f['api']
            ids = []
            for text in ('Check the Orchard header deadline', 'Inspect Orchard transport failures'):
                f['state']['embedding_vectors'][text] = vector(1, 0)
                ids.append(api('/memories', {'content': text}, 'POST')['id'])
            def linked():
                api('/slumber/trigger', {}, 'POST')
                info = api('/memories/intelligence', {'ids': ids}, 'POST')['items']
                self.assertTrue(all(row['decision'] is None for row in info))
                return info[0]['related']
            self.assertEqual(linked(), ids[1:])
            f['q']('/collections/memories/points/vectors?wait=true', {
                'points': [{'id': ids[1], 'vector': vector(0, 1)}]}, 'PUT')
            self.assertEqual(linked(), [])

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
