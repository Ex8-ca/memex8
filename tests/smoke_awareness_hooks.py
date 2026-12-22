"""Run with pytest, requests and a built server. No personal Hermes session required."""
from types import SimpleNamespace

from test_awareness_plugin import Host, RULE, reminder
from test_consolidation import fixture
from test_search_coverage import vector


def test_hook_against_engine(tmp_path, monkeypatch):
    with fixture() as f:
        api = f['api']
        f['state']['embedding_vectors']['headers timeout error'] = vector(1, 0)
        f['state']['embedding_vectors'][RULE] = vector(1, 0)
        mid = api('/memories', {'content': RULE}, 'POST')['id']
        endpoint = SimpleNamespace(url=f['api_url'].split('/api/')[0])
        before = api('/memories/' + mid)
        for mode in ('shadow', 'active', 'muted'):
            if mode == 'muted':
                api('/memories/' + mid + '/feedback', {'verdict': 'outdated'}, 'POST')
            h = Host(endpoint, tmp_path, monkeypatch, mode='shadow' if mode == 'shadow' else 'active',
                     session=mode, api_key='test-only', awareness_wait_ms=2000)
            try:
                h.turn()
                msg = reminder(h.tool())
                h.settle()
                assert h.stats()['peeks'] == 1 and h.stats()['errors'] == 0, h.stats()
                if mode == 'active':
                    assert mid in msg and 'headersTimeout' in msg, h.stats()
                else:
                    assert not msg
                assert api('/memories/' + mid) == before
            finally:
                h.provider.shutdown()
