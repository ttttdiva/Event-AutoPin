import hashlib
import json
import logging
from datetime import datetime

import pytest

from main import CircleListGenerator
from src.models import Circle, Event, ItemImage
from src.utils.atomic_json import atomic_write_json


def test_conditional_writer_rejects_changed_file(tmp_path):
    path = tmp_path / 'event.json'
    path.write_text('{"value": 1}', encoding='utf-8')
    stale = hashlib.sha256(path.read_bytes()).hexdigest()
    path.write_text('{"value": 2}', encoding='utf-8')
    with pytest.raises(FileExistsError):
        atomic_write_json(path, {'value': 3}, expected_sha256=stale)
    assert json.loads(path.read_text(encoding='utf-8'))['value'] == 2


def test_monitor_commit_roundtrip_preserves_manual_state(tmp_path):
    circle = Circle(name='Circle', space='A01', twitter_url='https://x.com/test')
    event = Event(name='Event', url='https://example.com', date=datetime(2026, 12, 1))
    saved = circle.to_dict()
    saved.update(checked=1, memo='manual', items=[{'name': 'book', 'checked': 1}])
    path = tmp_path / 'event.json'
    path.write_text(json.dumps({'event': event.to_dict(), 'circles': [saved]}), encoding='utf-8')
    (tmp_path / 'image.png').write_bytes(b'image')
    staged = Circle(name=circle.name, space=circle.space, twitter_url=circle.twitter_url,
                    items=[{'name': 'book', 'type': 'book'}],
                    item_images=[ItemImage('image.png', 'twitter')], catalog_status='confirmed',
                    event_monitor_provenance={'post_id': '123', 'analysis': {'event_match': 'match'}, 'reason': 'confirmed_match'})
    generator = object.__new__(CircleListGenerator)
    generator.logger = logging.getLogger('test')
    assert generator._commit_event_monitor_circle(tmp_path, event, circle, staged)
    result = json.loads(path.read_text(encoding='utf-8'))['circles'][0]
    assert result['checked'] == 1 and result['memo'] == 'manual'
    assert result['items'][0]['checked'] == 1
    assert result['event_monitor_provenance']['post_id'] == '123'
    assert result['event_monitor_provenance']['event_id']


def test_monitor_prefetch_omits_empty_optional_fields_and_skips_only_after_commit(monkeypatch):
    import asyncio
    from types import SimpleNamespace
    from src.processors import catalog_post
    from src.processors.twitter_post_processor import TwitterPostProcessor
    from src.utils.event_monitor_client import EventMonitorClient
    seen = {}
    class Client:
        async def list_candidates(self, **kwargs):
            seen.update(kwargs)
            return {'instance_id': 'instance', 'candidates': [{'post_id': '123', 'url': 'https://x.com/test/status/123', 'text': '', 'posted_at': '2026-01-01', 'media': [{'slot': 0, 'url': 'https://pbs.twimg.com/a', 'local_available': False}]}]}
    monkeypatch.setattr(EventMonitorClient, 'from_environment', lambda: Client())
    async def analyze(processor, circle, *args, **kwargs):
        staged = Circle(name=circle.name, space=circle.space, twitter_url=circle.twitter_url, items=[{'name': 'book'}], catalog_status='confirmed')
        return {'status': 'accepted', 'circle': staged, 'reason': 'confirmed_match', 'analysis': {'event_match': 'match', 'circle_match': 'match'}, 'created_images': []}
    monkeypatch.setattr(catalog_post, 'process_event_monitor_post', analyze)
    processor = object.__new__(TwitterPostProcessor)
    circle = Circle(name='Circle', twitter_url='https://x.com/test')
    event = Event(name='Event', url='', date=datetime(2026, 12, 1))
    def summary():
        return {'candidate_count': 0, 'accepted_count': 0, 'skipped_search_count': 0, 'rejected_reasons': {}, 'elapsed_seconds': 0.0}
    state = summary()
    assert not asyncio.run(processor._try_event_monitor(circle, event, event.date, lambda *_: False, state))
    assert not circle.items and state['rejected_reasons']['save_failed'] == 1
    assert 'venue' not in seen and 'space_number' not in seen
    state = summary()
    assert asyncio.run(processor._try_event_monitor(circle, event, event.date, lambda *_: True, state))
    assert circle.items and state['skipped_search_count'] == 1
    assert circle.event_monitor_provenance['source_url'].endswith('/123')


def test_monitor_commit_fills_missing_account_and_rejects_different_account(tmp_path):
    circle = Circle(name='Circle', space='A01', twitter_url='https://x.com/test')
    event = Event(name='Event', url='', date=datetime(2026, 12, 1))
    staged = Circle(name=circle.name, space=circle.space, twitter_url=circle.twitter_url,
                    items=[{'name': 'book'}], item_images=[ItemImage('image.png')],
                    catalog_status='confirmed', event_monitor_provenance={'post_id': '123'})
    (tmp_path / 'image.png').write_bytes(b'image')
    path = tmp_path / 'event.json'
    data = {'event': event.to_dict(), 'circles': [{**circle.to_dict(), 'twitter_url': None}]}
    path.write_text(json.dumps(data), encoding='utf-8')
    generator = object.__new__(CircleListGenerator)
    generator.logger = logging.getLogger('test')
    assert generator._commit_event_monitor_circle(tmp_path, event, circle, staged)
    data = json.loads(path.read_text(encoding='utf-8'))
    assert data['circles'][0]['twitter_url'].lower().rstrip('/').endswith('/test')
    data['circles'][0]['twitter_url'] = 'https://x.com/other'
    path.write_text(json.dumps(data), encoding='utf-8')
    assert not generator._commit_event_monitor_circle(tmp_path, event, circle, staged)


def test_settled_catalog_restores_provenance_without_aliasing():
    from src.utils.settled_catalog import SettledCatalog
    old = {'name': 'Circle', 'space': 'A01', 'items': [{'name': 'book'}], 'event_monitor_provenance': {'analysis': {'event_match': 'match'}}}
    circle = Circle(name='Circle', space='A01')
    assert SettledCatalog([old]).apply([circle]) == 1
    circle.event_monitor_provenance['analysis']['event_match'] = 'changed'
    assert old['event_monitor_provenance']['analysis']['event_match'] == 'match'
