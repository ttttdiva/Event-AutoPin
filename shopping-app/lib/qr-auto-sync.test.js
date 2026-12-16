const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const ts = require('typescript');
const vm = require('node:vm');
const { createHash } = require('node:crypto');
const {
  parseSingleEventSyncUploadUrl, redactSyncUrl, redactSyncText,
  resolveSingleEventSyncIdentity, validateSingleEventSyncSession,
} = require('./single-event-sync');

async function runQrAutoSyncTests() {
  const source = fs.readFileSync(path.join(__dirname, '../app/(tabs)/index.tsx'), 'utf8');
  const start = source.indexOf('  async function runSingleEventSync(');
  const end = source.indexOf('\n  const handleEventPress', start);
  assert.ok(start >= 0 && end > start);
  const js = ts.transpileModule(source.slice(start, end) + '\nthis.scan = onSendQRCodeScanned;', {
    compilerOptions: { target: ts.ScriptTarget.ES2020 },
  }).outputText;
  const url = 'http://192.168.1.25:43123/upload?token=secret&target_uid=private';
  async function run({ status = 200, error = null } = {}) {
    const calls = [], logs = [], alerts = [];
    let releaseExport;
    const exportReady = new Promise((resolve) => { releaseExport = resolve; });
    const context = {
      URL, redactSyncUrl, redactSyncText, sendQrScannedRef: { current: false },
      sendToPCTarget: { id: 7, name: 'Test' },
      setShowSendQRScanner() {}, setSendToPCTarget() {}, setExporting() {},
      setSyncMessage() {}, setLastSyncLogPath() {}, setExportProgress() {}, setCanCancelSync() {},
      createSyncLog: async (kind, details) => { logs.push(details); return 'log'; },
      appendSyncLog: async (log, event, details) => { logs.push({ event, details }); },
      exportEventAsZip: async (id) => { calls.push(['export', id]); await exportReady; return 'event.zip'; },
      getFileSize: async () => 10, Platform: { OS: 'test' },
      FileSystem: { FileSystemUploadType: { BINARY_CONTENT: 1 },
        uploadAsync: async (target, zip, options) => {
          calls.push(['upload', target, zip, options]);
          if (error) throw error;
          return { status, body: `response ${url}` };
        },
      },
      fetchWithTimeout: async () => { throw new Error('unexpected fetch'); },
      fetch: async () => { throw new Error('unexpected fetch'); },
      Alert: { alert: (title) => alerts.push(title) }, shareSyncLog() {},
    };
    vm.runInNewContext(js, context);
    const first = context.scan({ data: url });
    await context.scan({ data: url });
    releaseExport();
    await first;
    assert.equal(calls.length, 2);
    assert.deepEqual(calls[0], ['export', 7]);
    assert.equal(calls[1][0], 'upload');
    assert.equal(calls[1][1], url);
    assert.equal(calls[1][2], 'event.zip');
    assert.equal(calls[1][3].httpMethod, 'POST');
    assert.equal(calls[1][3].uploadType, 1);
    assert.equal(calls[1][3].headers['Content-Type'], 'application/octet-stream');
    assert.doesNotMatch(JSON.stringify(logs), /secret|private/);
    return alerts;
  }
  assert.deepEqual(await run(), ['同期完了']);
  assert.deepEqual(await run({ status: 403 }), ['送信エラー']);
  const error = new Error(`failed ${url}`);
  error.stack = `stack ${url}`;
  assert.deepEqual(await run({ error }), ['送信エラー']);

  async function runComparison({
    direction = 'send',
    selectedUid = null,
    acceptPreview = true,
    ackFails = false,
    wrongDownloadHost = false,
  } = {}) {
    const calls = [], logs = [], alerts = [];
    const token = 'private-upload-token';
    const sessionId = createHash('sha256').update(token).digest('hex');
    const targetUid = 'qa-event-uid';
    const qr = `http://192.168.1.25:18722/upload?token=${token}&mode=single-event-sync&target_uid=${targetUid}&target_name=Test&target_date=2026-05-01&direction=${direction}`;
    const host = wrongDownloadHost ? '192.168.1.26' : '192.168.1.25';
    const download = `http://${host}:18721/mobile_export.zip?token=private-download-token&mode=single-event-sync&target_uid=${targetUid}`;
    const reply = (state, extra) => ({
      ok: true,
      status: state === 'pending' ? 202 : 200,
      text: JSON.stringify({ state, target_uid: targetUid, sessionId, ...extra }),
    });
    let reads = 0;
    const context = {
      URL, parseSingleEventSyncUploadUrl, redactSyncUrl, redactSyncText,
      resolveSingleEventSyncIdentity, validateSingleEventSyncSession,
      sendQrScannedRef: { current: false }, cancelSyncRef: { current: false },
      sendToPCTarget: { id: 7, name: 'Test' },
      setShowSendQRScanner() {}, setSendToPCTarget() {}, setExporting() {},
      setSyncMessage() {}, setLastSyncLogPath() {}, setExportProgress() {}, setCanCancelSync() {},
      createSyncLog: async (kind, details) => { logs.push(details); return 'log'; },
      appendSyncLog: async (log, event, details) => { logs.push({ event, details }); },
      PC_SYNC_REQUEST_MS: 10000, PC_SYNC_WAIT_MS: 1200000,
      setTimeout: (callback) => queueMicrotask(callback),
      readEventSyncIdentity: async () => ({ syncUid: selectedUid, name: 'Test', date: '2026-05-01' }),
      confirmSyncAction: async (title) => {
        const linking = title.includes('紐づける');
        calls.push(linking ? 'confirm-link' : 'confirm-preview');
        return linking || acceptPreview;
      },
      linkEventSyncUidForPairing: async (id, uid) => {
        assert.equal(id, 7);
        assert.equal(uid, targetUid);
        calls.push('link');
      },
      exportEventAsZip: async (id, progress, options) => {
        assert.equal(id, 7);
        assert.equal(options.includeSharedSettings, false);
        calls.push('export-event-only');
        return 'outgoing.zip';
      },
      FileSystem: {
        FileSystemUploadType: { BINARY_CONTENT: 1 },
        cacheDirectory: 'file:///cache/',
        uploadAsync: async (url, file) => {
          assert.equal(url, qr);
          assert.equal(file, 'outgoing.zip');
          calls.push('upload');
          assert.equal(alerts.length, 0, '202の前に完了表示してはいけない');
          return { status: 202 };
        },
        downloadAsync: async (url, file) => {
          assert.equal(url, download);
          assert.match(file, /event_sync_in_7_/);
          calls.push('download');
          return { status: 200 };
        },
        deleteAsync: async (file) => { calls.push(file === 'outgoing.zip' ? 'remove-outgoing' : 'remove-incoming'); },
      },
      previewSingleEventSyncZip: async (file, id, uid) => {
        assert.match(file, /event_sync_in_7_/);
        assert.equal(id, 7);
        assert.equal(uid, targetUid);
        calls.push('preview');
        return { eventName: 'Test', revision: 'preview-revision', diff: {} };
      },
      summarizeSyncDiff: () => '差分',
      applySingleEventSyncZip: async (file, id, uid, revision) => {
        assert.equal(id, 7);
        assert.equal(uid, targetUid);
        assert.equal(revision, 'preview-revision');
        calls.push('apply');
      },
      invalidateListLoad: () => calls.push('invalidate'),
      loadData: async () => { calls.push('reload'); },
      fetchWithTimeout: async (url, init) => {
        assert.equal(url, qr);
        if (init.method === 'GET') {
          calls.push('read');
          assert.equal(alerts.length, 0, 'PCの確定を待つ間は完了表示しない');
          if (++reads <= 2) return reply('pending');
          return direction === 'receive' ? reply('mobile-applied') : reply('pc-ready', { download_url: download });
        }
        const body = JSON.parse(init.body);
        assert.equal(body.target_uid, targetUid);
        assert.equal(body.mode, 'single-event-sync');
        calls.push(body.state);
        if (ackFails) throw new Error('connection lost');
        return reply(body.state);
      },
      Platform: { OS: 'test' },
      Alert: { alert: (title, description) => alerts.push({ title, description }) },
      shareSyncLog() {},
    };
    vm.runInNewContext(js, context);
    await context.scan({ data: qr });
    assert.doesNotMatch(JSON.stringify(logs), /private-upload-token|private-download-token/);
    return { calls, alerts };
  }

  const receive = await runComparison({ direction: 'receive' });
  assert.deepEqual(receive.calls, ['read', 'confirm-link', 'link', 'export-event-only', 'upload', 'read', 'read', 'remove-outgoing']);
  assert.deepEqual(receive.alerts, [{ title: '同期完了', description: 'PCに反映しました。' }]);

  const send = await runComparison({ selectedUid: 'qa-event-uid' });
  assert.deepEqual(send.calls, ['read', 'export-event-only', 'upload', 'read', 'read',
    'download', 'preview', 'confirm-preview', 'apply', 'invalidate', 'mobile-applied', 'reload',
    'remove-outgoing', 'remove-incoming']);
  assert.deepEqual(send.alerts, [{ title: '同期完了', description: '端末に反映しました。' }]);

  const cancel = await runComparison({ acceptPreview: false });
  assert.equal(cancel.calls.includes('apply'), false);
  assert.equal(cancel.calls.filter((call) => call === 'cancelled').length, 1);
  assert.equal(cancel.alerts[0].title, '同期を中止しました');

  const ackLost = await runComparison({ ackFails: true });
  assert.equal(ackLost.calls.filter((call) => call === 'mobile-applied').length, 1);
  assert.equal(ackLost.alerts[0].title, '送信エラー');
  assert.match(ackLost.alerts[0].description, /端末への反映は完了/);

  const wrongHost = await runComparison({ wrongDownloadHost: true });
  assert.equal(wrongHost.calls.includes('download'), false);
  assert.match(wrongHost.alerts[0].description, /接続先が一致しません/);

  const wrongEvent = await runComparison({ selectedUid: 'a-different-event' });
  assert.deepEqual(wrongEvent.calls, ['read']);
  assert.match(wrongEvent.alerts[0].description, /選択したイベントのUID/);
}
module.exports = { runQrAutoSyncTests };
