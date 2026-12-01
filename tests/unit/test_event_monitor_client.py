import asyncio
import base64
import hashlib

import pytest

from src.utils.event_monitor_client import EventMonitorClient, EventMonitorError


def client_with_data(data):
    client = object.__new__(EventMonitorClient)
    async def request(action, args):
        return data
    client._request = request
    return client


def test_disabled_without_configuration(monkeypatch):
    monkeypatch.delenv('EVENT_AUTOPIN_EVENT_MONITOR_PATH', raising=False)
    assert EventMonitorClient.from_environment() is None


def test_relative_path_rejected(monkeypatch):
    monkeypatch.setenv('EVENT_AUTOPIN_EVENT_MONITOR_PATH', 'relative')
    with pytest.raises(EventMonitorError):
        EventMonitorClient.from_environment()


def test_candidates_validate_urls():
    candidate = {'post_id': '123', 'url': 'https://x.com/example/status/123', 'media': [{'url': 'https://pbs.twimg.com/media/abc.jpg'}]}
    data = {'instance_id': 'id', 'candidates': [candidate]}
    assert asyncio.run(client_with_data(data).list_candidates()) == data
    candidate['media'][0]['url'] = 'https://pbs.twimg.com.evil.test/media/x'
    with pytest.raises(EventMonitorError):
        asyncio.run(client_with_data(data).list_candidates())


def test_media_integrity():
    content = b'image bytes'
    data = {'post_id': '123', 'slot': 0, 'content_type': 'image/jpeg',
            'sha256': hashlib.sha256(content).hexdigest(),
            'content_base64': base64.b64encode(content).decode()}
    client = client_with_data(data)
    assert asyncio.run(client.get_media('instance', '123', 0, 'https://pbs.twimg.com/media/fixture.jpg')) == data
    data['sha256'] = '0' * 64
    with pytest.raises(EventMonitorError):
        asyncio.run(client.get_media('instance', '123', 0, 'https://pbs.twimg.com/media/fixture.jpg'))


def test_cli_error_and_invalid_envelope_are_not_empty_results(monkeypatch, tmp_path):
    import sys
    real_spawn = asyncio.create_subprocess_exec
    client = object.__new__(EventMonitorClient)
    client.python = sys.executable
    client.root = tmp_path
    async def spawn(*args, **kwargs):
        return await real_spawn(sys.executable, '-c', 'import sys; sys.stdin.buffer.read(); print("{}")', **kwargs)
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', spawn)
    with pytest.raises(EventMonitorError, match='応答形式'):
        asyncio.run(client.list_candidates())


def test_cli_timeout_kills_and_reaps_process(monkeypatch, tmp_path):
    import sys
    real_spawn = asyncio.create_subprocess_exec
    processes = []
    client = object.__new__(EventMonitorClient)
    client.python = sys.executable
    client.root = tmp_path
    client.TIMEOUT = 0.2
    async def spawn(*args, **kwargs):
        process = await real_spawn(sys.executable, '-c', 'import time; time.sleep(10)', **kwargs)
        processes.append(process)
        return process
    monkeypatch.setattr(asyncio, 'create_subprocess_exec', spawn)
    with pytest.raises(EventMonitorError, match='タイムアウト'):
        asyncio.run(client.list_candidates())
    assert processes[0].returncode is not None
