const assert = require("node:assert/strict");
const Module = require("node:module");
const { DatabaseSync } = require("node:sqlite");
const q = require("./catalog-refs");

const uidA = "event-yuzuki-plaza-3";
const uidB = "event-akari-marche-3";
const pairing = "http://192.168.1.25:18723/catalog_refs?mode=catalog-refs&target_uid=" + uidA + "&token=synthetic";
const mediaA = "586f8cb9-0075-4570-a85e-25af6d59cb1b";
const mediaB = "119c671a-4c71-4e5b-abb2-4be89e0b2868";
function snapshot(uid, count) {
  return { schema_version: 1, event_uid: uid, as_of: "2026-12-31T00:00:00Z",
    notices: [{ platform: "twitter", post_id: "1234", source_url: "https://x.com/fixture/status/1234",
      observed_at: "2026-12-31T00:00:00Z", circle_key: "id:fixture", circle_name: "合成サークル", space: "A01",
      state: count === 2 ? "ready" : count === 1 ? "partial" : "pending",
      expected_pages: 2, verified_pages: count, pages: [mediaA, mediaB].slice(0,count).map((media_id,slot) => ({media_id,slot})),
      manual: false, hint: "" }] };
}
async function runCatalogRefsTests() {
  const session = q.parseCatalogQr(pairing, uidA, 0);
  assert.equal(session.eventUid, uidA);
  assert.throws(() => q.parseCatalogQr(pairing, uidB, 0));
  for (const raw of [pairing.replace("192.168.1.25","example.com"), pairing.replace("18723","18865"),
    pairing.replace("catalog_refs","upload"), pairing + "&target_uid=" + uidB,
    pairing + "&redirect=https://example.com"]) assert.throws(() => q.parseCatalogQr(raw, uidA, 0));
  for (const count of [0,1,2]) {
    const value = q.parseCatalogSnapshot(snapshot(uidA,count), uidA);
    assert.equal(value.notices[0].verified_pages,count);
  }
  assert.throws(() => q.parseCatalogSnapshot(snapshot(uidA,2),uidB));
  const repeated = snapshot(uidA,2); repeated.notices.push(repeated.notices[0]);
  assert.throws(() => q.parseCatalogSnapshot(repeated,uidA));
  const falseReady = snapshot(uidA,1); falseReady.notices[0].state="ready";
  assert.throws(() => q.parseCatalogSnapshot(falseReady,uidA));
  const duplicateSlot = snapshot(uidA,2); duplicateSlot.notices[0].pages[1].slot=0;
  assert.throws(() => q.parseCatalogSnapshot(duplicateSlot,uidA));
  const badUrl = snapshot(uidA,2); badUrl.notices[0].source_url="https://example.com";
  assert.throws(() => q.parseCatalogSnapshot(badUrl,uidA));
  const complete = q.parseCatalogSnapshot(snapshot(uidA,2),uidA);
  const partial = q.parseCatalogSnapshot(snapshot(uidA,1),uidA);
  assert.match(q.catalogMediaUrl(session,complete,complete.notices[0],complete.notices[0].pages[0],"thumbnail",1), /\/catalog_media\//);
  assert.throws(() => q.catalogMediaUrl(session,partial,partial.notices[0],complete.notices[0].pages[1],"content",1));
  assert.throws(() => q.catalogMediaUrl(session,complete,complete.notices[0],complete.notices[0].pages[0],"content",session.expiresAt));
  const missing = snapshot(uidA,2); missing.notices[0].state="unavailable";
  const unavailable = q.parseCatalogSnapshot(missing,uidA);
  assert.throws(() => q.catalogMediaUrl(session,unavailable,unavailable.notices[0],unavailable.notices[0].pages[0],"content",1));
  const fakeSession = q.parseCatalogQr(pairing,uidA);
  const response = await q.fetchCatalogSnapshot(fakeSession, async (url, options) => {
    assert.equal(new URL(url).searchParams.get("target_uid"),uidA);
    assert.equal(options.method,"GET");
    assert.equal(options.redirect,"error");
    return new Response(JSON.stringify(snapshot(uidA,1)),{status:200});
  });
  assert.equal(response.notices[0].state,"partial");
  await assert.rejects(q.fetchCatalogSnapshot(fakeSession, async () => new Response("",{status:401})));

  // 100の登録待ち（pending）と100に未登録（unregistered）と未紐付け（unlinked）を
  // 別の状態として扱い、どれも画像リンクを作らない。
  const unregistered = snapshot(uidA,0); unregistered.notices[0].state="unregistered";
  unregistered.notices[0].verified_pages=0; unregistered.notices[0].pages=[];
  const unregisteredValue = q.parseCatalogSnapshot(unregistered,uidA);
  assert.equal(unregisteredValue.notices[0].state,"unregistered");
  assert.equal(q.CATALOG_STATE_LABEL.unregistered,"100に未登録");
  assert.notEqual(q.CATALOG_STATE_LABEL.unregistered,q.CATALOG_STATE_LABEL.pending);
  assert.throws(() => q.catalogMediaUrl(session,unregisteredValue,unregisteredValue.notices[0],{slot:0,media_id:mediaA},"thumbnail",1));
  const unlinked = snapshot(uidA,0); unlinked.notices[0].state="unlinked";
  unlinked.notices[0].verified_pages=0; unlinked.notices[0].pages=[];
  unlinked.notices[0].hint="48の通知にイベントの記載がありません · 100に未登録";
  const unlinkedValue = q.parseCatalogSnapshot(unlinked,uidA);
  assert.equal(unlinkedValue.notices[0].hint,"48の通知にイベントの記載がありません · 100に未登録");
  assert.equal(unlinkedValue.notices[0].manual,false);
  assert.throws(() => q.catalogMediaUrl(session,unlinkedValue,unlinkedValue.notices[0],{slot:0,media_id:mediaA},"content",1));
  const falseUnregistered = snapshot(uidA,1); falseUnregistered.notices[0].state="unregistered";
  assert.throws(() => q.parseCatalogSnapshot(falseUnregistered,uidA));
  const manualReady = snapshot(uidA,2); manualReady.notices[0].manual=true;
  assert.equal(q.parseCatalogSnapshot(manualReady,uidA).notices[0].manual,true);
  const summary = q.catalogStateSummary([...q.parseCatalogSnapshot(snapshot(uidA,2),uidA).notices,
    ...unregisteredValue.notices, ...unlinkedValue.notices]);
  assert.match(summary,/閲覧可 1/);
  assert.match(summary,/100の登録待ち 0/);
  assert.match(summary,/100に未登録 1/);
  assert.match(summary,/未紐付け 1/);
  // 古い保存済みスナップショット（manual/hint なし）も読める。
  const legacy = snapshot(uidA,2); delete legacy.notices[0].manual; delete legacy.notices[0].hint;
  const legacyValue = q.parseCatalogSnapshot(legacy,uidA);
  assert.equal(legacyValue.notices[0].manual,false);
  assert.equal(legacyValue.notices[0].hint,"");

  // 100 側の受領状態（receipt）。未紐付けの行でも「100に未登録」と「100の登録待ち」を区別する。
  function unlinkedWith(postId, receipt) {
    const value = snapshot(uidA, 0);
    value.notices[0].post_id = postId;
    value.notices[0].source_url = "https://x.com/fixture/status/" + postId;
    value.notices[0].state = "unlinked";
    value.notices[0].verified_pages = 0;
    value.notices[0].pages = [];
    value.notices[0].receipt = receipt;
    return value;
  }
  const receiptNotices = [unlinkedWith("1111","unregistered"), unlinkedWith("2222","pending"),
    unlinkedWith("3333","ready"), unlinkedWith("4444","conflict")].map(v => q.parseCatalogSnapshot(v, uidA).notices[0]);
  assert.deepEqual(receiptNotices.map(n => n.receipt), ["unregistered","pending","ready","conflict"]);
  assert.equal(q.CATALOG_RECEIPT_LABEL.unregistered, "100に未登録");
  assert.equal(q.CATALOG_RECEIPT_LABEL.pending, "100の登録待ち");
  assert.equal(q.CATALOG_RECEIPT_LABEL.ready, "100受領済み");
  assert.notEqual(q.CATALOG_RECEIPT_LABEL.unregistered, q.CATALOG_RECEIPT_LABEL.pending);
  // 100 が受領済みでも、このイベントに紐付いていなければ画像リンクは作らない。
  for (const notice of receiptNotices)
    assert.throws(() => q.catalogMediaUrl(session,
      {schema_version:1,event_uid:uidA,as_of:"2026-12-31T00:00:00Z",notices:[notice]},
      notice, {slot:0,media_id:mediaA}, "thumbnail", 1));
  const receiptSummary = q.catalogStateSummary(receiptNotices);
  assert.match(receiptSummary,/100の登録待ち 1/);
  assert.match(receiptSummary,/100に未登録 1/);
  assert.match(receiptSummary,/未紐付け 4/);
  // 未登録と登録待ちは件数内訳でも別々に出る。
  assert.match(q.catalogStateSummary([receiptNotices[0]]),/100の登録待ち 0 \/ 100に未登録 1/);
  assert.match(q.catalogStateSummary([receiptNotices[1]]),/100の登録待ち 1 \/ 100に未登録 0/);
  const badReceipt = snapshot(uidA,2); badReceipt.notices[0].receipt = "queued";
  assert.throws(() => q.parseCatalogSnapshot(badReceipt,uidA));
  assert.equal(q.parseCatalogSnapshot(snapshot(uidA,2),uidA).notices[0].receipt,"");
  assert.equal(q.parseCatalogSnapshot(legacy,uidA).notices[0].receipt,"");
  // 受領状態を持たない古いスナップショットは従来どおり 40 側の状態で数える。
  assert.match(q.catalogStateSummary([q.parseCatalogSnapshot(unregistered,uidA).notices[0]]),/100に未登録 1/);

  // Real in-memory SQLite proves metadata replacement does not touch purchases.
  const db = new DatabaseSync(":memory:");
  db.exec("CREATE TABLE events(uid TEXT PRIMARY KEY,date TEXT,venue TEXT); CREATE TABLE circles(event_uid TEXT,checked INT); CREATE TABLE items(event_uid TEXT,purchase_status INT);");
  db.prepare("INSERT INTO events VALUES(?,?,?)").run(uidA,"2027-01-24","Port Messe A1-2");
  db.prepare("INSERT INTO events VALUES(?,?,?)").run(uidB,"2027-01-24","Port Messe A1-2");
  db.prepare("INSERT INTO circles VALUES(?,1)").run(uidA);
  db.prepare("INSERT INTO items VALUES(?,1)").run(uidA);
  const adapter = {
    execAsync: async sql => db.exec(sql),
    getFirstAsync: async (sql,...params) => db.prepare(sql).get(...params),
    runAsync: async (sql,...params) => db.prepare(sql).run(...params),
  };
  const original = Module._load;
  Module._load = function(name,parent,isMain) {
    if (name === "./database" && parent.filename.endsWith("catalog-refs-store.ts")) return {getDatabase:async()=>adapter};
    return original.apply(this,arguments);
  };
  try {
    const store = require("./catalog-refs-store");
    for (const count of [0,1,2,2]) await store.saveCatalogSnapshot(uidA,snapshot(uidA,count));
    assert.equal((await store.readCatalogSnapshot(uidA)).notices[0].verified_pages,2);
    assert.equal(await store.readCatalogSnapshot(uidB),null);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM catalog_ref_snapshots").get().n,1);
    assert.equal(db.prepare("SELECT checked FROM circles WHERE event_uid=?").get(uidA).checked,1);
    assert.equal(db.prepare("SELECT purchase_status FROM items WHERE event_uid=?").get(uidA).purchase_status,1);
    assert.ok(!db.prepare("SELECT snapshot_json FROM catalog_ref_snapshots").get().snapshot_json.includes("synthetic"));
    assert.equal((await store.readCatalogSnapshot(uidA)).notices[0].state,"ready");
    await assert.rejects(store.saveCatalogSnapshot(uidB,snapshot(uidA,2)));
  } finally { Module._load=original; db.close(); }
  console.log("catalog references: QR scope / state / dedup / proxy / offline metadata / purchase-preservation PASS");
}
module.exports={runCatalogRefsTests};
