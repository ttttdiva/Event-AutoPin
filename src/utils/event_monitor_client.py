import asyncio
import base64
import binascii
import contextlib
import hashlib
import json
import os
import re
import subprocess
from pathlib import Path
from urllib.parse import urlsplit


class EventMonitorError(RuntimeError):
    """EventMonitor の設定、実行、または応答が不正。"""


class EventMonitorClient:
    MAX_OUTPUT = 24 * 1024 * 1024
    MAX_MEDIA = 8 * 1024 * 1024
    MAX_INPUT = 64 * 1024
    TIMEOUT = 60
    _semaphore = asyncio.Semaphore(3)

    def __init__(self, path):
        root = Path(path)
        if not root.is_absolute():
            raise EventMonitorError('EventMonitor のパスは絶対パスで指定してください')
        root = root.resolve(strict=True)
        python = root / 'venv' / ('Scripts/python.exe' if os.name == 'nt' else 'bin/python')
        module = root / 'src' / 'event_post_candidates.py'
        if not root.is_dir() or not module.is_file() or not python.is_file():
            raise EventMonitorError('EventMonitor の CLI または venv が見つかりません')
        if not module.resolve(strict=True).is_relative_to(root):
            raise EventMonitorError('EventMonitor の CLI が指定先の外にあります')
        self.root = root
        self.python = python.resolve(strict=True)
        if not self.python.is_relative_to(root):
            raise EventMonitorError('EventMonitor の Python が指定先の外にあります')

    @classmethod
    def from_environment(cls):
        path = os.environ.get('EVENT_AUTOPIN_EVENT_MONITOR_PATH')
        if not path:
            return None
        try:
            return cls(path)
        except (OSError, ValueError) as exc:
            raise EventMonitorError('EventMonitor のパスが不正です') from exc

    async def _read_bounded(self, stream, limit):
        result = bytearray()
        while True:
            chunk = await stream.read(min(65536, limit + 1 - len(result)))
            if not chunk:
                return bytes(result)
            result.extend(chunk)
            if len(result) > limit:
                raise EventMonitorError('EventMonitor の出力が上限を超えました')

    async def _request(self, action, args):
        payload = json.dumps({'schema_version': 1, 'action': action, 'args': args}, ensure_ascii=False).encode('utf-8')
        if len(payload) > self.MAX_INPUT:
            raise EventMonitorError('EventMonitor の入力が上限を超えました')
        async with self._semaphore:
            process = None
            try:
                process = await asyncio.create_subprocess_exec(
                    str(self.python), '-m', 'src.event_post_candidates', cwd=str(self.root),
                    stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
                    stderr=asyncio.subprocess.DEVNULL,
                    creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0),
                )
                async def exchange():
                    process.stdin.write(payload)
                    await process.stdin.drain()
                    process.stdin.close()
                    stdout = await self._read_bounded(process.stdout, self.MAX_OUTPUT)
                    await process.wait()
                    return stdout
                stdout = await asyncio.wait_for(exchange(), self.TIMEOUT)
                if process.returncode != 0:
                    raise EventMonitorError(f'EventMonitor CLI が失敗しました (exit {process.returncode})')
                try:
                    envelope = json.loads(stdout.decode('utf-8'))
                except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                    raise EventMonitorError('EventMonitor の応答 JSON が不正です') from exc
                if (not isinstance(envelope, dict) or set(envelope) != {'schema_version', 'ok', 'data', 'error'}
                        or type(envelope['schema_version']) is not int or envelope['schema_version'] != 1
                        or type(envelope['ok']) is not bool):
                    raise EventMonitorError('EventMonitor の応答形式が不正です')
                if not envelope['ok']:
                    raise EventMonitorError(f"EventMonitor CLI エラー: {str(envelope['error'])[:500]}")
                if envelope['error'] is not None or not isinstance(envelope['data'], dict):
                    raise EventMonitorError('EventMonitor の応答データが不正です')
                return envelope['data']
            except asyncio.TimeoutError as exc:
                raise EventMonitorError('EventMonitor CLI がタイムアウトしました') from exc
            except OSError as exc:
                raise EventMonitorError('EventMonitor CLI を起動できません') from exc
            finally:
                if process is not None and process.returncode is None:
                    with contextlib.suppress(ProcessLookupError):
                        process.kill()
                    async def discard(stream):
                        while await stream.read(65536):
                            pass
                    await asyncio.gather(discard(process.stdout), process.wait())
                    if process.stdin is not None:
                        process.stdin.close()
                        with contextlib.suppress(BrokenPipeError, ConnectionResetError):
                            await process.stdin.wait_closed()

    @staticmethod
    def _url(value, hosts, pattern=None):
        if not isinstance(value, str) or any(ord(char) < 32 or ord(char) == 127 for char in value):
            return False
        try:
            parsed = urlsplit(value)
            return (parsed.scheme == 'https' and parsed.hostname in hosts and parsed.port in (None, 443)
                    and not parsed.username and not parsed.password and not parsed.fragment
                    and (pattern is None or re.fullmatch(pattern, parsed.path) is not None))
        except ValueError:
            return False

    async def list_candidates(self, **args):
        data = await self._request('list_event_post_candidates', args)
        if not isinstance(data.get('instance_id'), str) or not isinstance(data.get('candidates'), list):
            raise EventMonitorError('EventMonitor の候補形式が不正です')
        for candidate in data['candidates']:
            if not isinstance(candidate, dict):
                raise EventMonitorError('EventMonitor の投稿候補が不正です')
            post_id = candidate.get('post_id')
            url = candidate.get('url')
            if (not isinstance(post_id, str) or not re.fullmatch(r'[0-9]+', post_id)
                    or not self._url(url, {'x.com', 'twitter.com', 'www.x.com', 'www.twitter.com'},
                                     rf'/[A-Za-z0-9_]{{1,15}}/status/{post_id}/?')
                    or not isinstance(candidate.get('media'), list)):
                raise EventMonitorError('EventMonitor の投稿 URL または候補が不正です')
            for media in candidate['media']:
                if not isinstance(media, dict) or not self._url(media.get('url'), {'pbs.twimg.com'}, r'/media/[^/]+'):
                    raise EventMonitorError('EventMonitor の画像 URL が不正です')
        return data

    async def get_media(self, instance_id, post_id, slot, url):
        data = await self._request('get_post_media', {
            'instance_id': instance_id, 'post_id': post_id, 'slot': slot, 'url': url,
        })
        try:
            if data['post_id'] != post_id or data['slot'] != slot or not isinstance(data['content_type'], str):
                raise ValueError('identity')
            encoded = data['content_base64']
            if not isinstance(encoded, str) or len(encoded) > ((self.MAX_MEDIA + 2) // 3) * 4:
                raise ValueError('size')
            content = base64.b64decode(encoded, validate=True)
            if len(content) > self.MAX_MEDIA or not isinstance(data['sha256'], str) or hashlib.sha256(content).hexdigest() != data['sha256']:
                raise ValueError('digest')
        except (KeyError, ValueError, binascii.Error) as exc:
            raise EventMonitorError('EventMonitor の画像データが不正です') from exc
        return data
