const assert = require("node:assert/strict");
const test = require("node:test");
const Module = require("node:module");
const { DatabaseSync } = require("node:sqlite");

const account = "fixture";
const postUrl = "https://x.com/fixture/status/123456789";
const sourceImage = "https://pbs.twimg.com/media/source.jpg";
let response, post, network, lookupCalls, enabled = true, apiKey = "dummy-test";
const settings = {
  isGrokEnabled: async () => enabled,
  getApiKey: async () => apiKey,
  getGrokSearchModelSelection: async () => ({ id: "grok-4.3", apiType: "xai" }),
};
const lookup = {
  fetchXPostDetail: async id => {
    lookupCalls.push(id);
    if (post instanceof Error) throw post;
    return post;
  },
};

function loadWithMocks(mocks, load) {
  const original = Module._load;
  Module._load = function(request, parent, isMain) {
    if (Object.hasOwn(mocks, request)) return mocks[request];
    return original.call(this, request, parent, isMain);
  };
  try {
    return load();
  } finally {
    Module._load = original;
  }
}

const { fetchOshinagaki } = loadWithMocks({
  "../settings-store": settings,
  "./x-post-lookup": lookup,
}, () => require("./twitter-grok"));
function reset(classification, text = "ug4v 欠席します") {
  enabled = true; apiKey = "dummy-test";
  network = []; lookupCalls = [];
  post = { id: "123456789", author: account, text, imageUrls: [sourceImage] };
  const result = { classification, tweet_url: classification === "not_found" ? null : postUrl, items: [] };
  response = { status: "completed", output: [
    { type: "custom_tool_call", name: "x_keyword_search" },
    { type: "message", content: [{ type: "output_text", text: JSON.stringify(result) }] },
  ] };
  return result;
}
async function search() {
  const old = global.fetch;
  global.fetch = async (url, init) => {
    network.push({url, body: JSON.parse(init.body)});
    return { ok: true, status: 200, json: async () => response };
  };
  try { return await fetchOshinagaki("サークル", "https://x.com/fixture", "ug4v", "2026-12-06"); }
  finally { global.fetch = old; }
}

test("X検索を実行し本人の欠席投稿を取得、商品や画像として扱わない", async () => {
  reset("absence");
  const result = await search();
  assert.equal(result.status, "success");
  assert.equal(result.data.classification, "absence");
  assert.equal(result.data.tweetUrl, postUrl);
  assert.deepEqual(result.data.items, []);
  assert.deepEqual(result.data.imageUrls, []);
  assert.equal(network[0].url, "https://api.x.ai/v1/responses");
  assert.deepEqual(network[0].body.tools, [{
    type: "x_search", allowed_x_handles: [account],
    from_date: "2026-11-06", to_date: "2026-12-14", enable_image_understanding: true,
  }]);
  assert.equal(network[0].body.store, false);
  assert.deepEqual(lookupCalls, ["123456789"]);
});

test("検索未実行・別人・別イベント・欠席否定・取得不能を欠席保存しない", async () => {
  reset("absence");
  response.output.shift();
  assert.equal((await search()).status, "error");
  assert.deepEqual(lookupCalls, []);
  reset("absence"); post.author = "other";
  assert.equal((await search()).status, "error");
  reset("absence", "別イベント 欠席します");
  assert.equal((await search()).status, "error");
  reset("absence", "ug4v 欠席しません");
  assert.equal((await search()).status, "error");
  reset("absence"); post = new Error("公開投稿が取得できない");
  assert.equal((await search()).status, "error");
});

test("予告・確定版・未発見を区別、画像URLは実在投稿から取得する", async () => {
  reset("preview", "ug4v お品書きは明日公開");
  let result = await search();
  assert.equal(result.data.classification, "preview");
  assert.deepEqual(result.data.imageUrls, []);
  const value = reset("confirmed", "ug4v お品書き");
  value.items = [{ name: "新刊", price: 500, type: "本" }];
  value.image_urls = ["https://example.invalid/wrong.jpg"];
  response.output[1].content[0].text = JSON.stringify(value);
  result = await search();
  assert.equal(result.status, "success");
  assert.equal(result.data.classification, "confirmed");
  assert.deepEqual(result.data.imageUrls, [sourceImage]);
  assert.equal(result.data.items.length, 1);
  reset("not_found");
  assert.equal((await search()).status, "not_found");
  assert.deepEqual(lookupCalls, []);
});

test("新規クロールで欠席・予告・確定の根拠とDB状態、集計が一致する", async () => {
  const db = new DatabaseSync(":memory:");
  db.exec("CREATE TABLE events (id INTEGER PRIMARY KEY, name,url,date,venue,organizer,memo,raw_json,metadata_json); CREATE TABLE circles (id INTEGER PRIMARY KEY,event_id,name,penname,space,hall,twitter_url,website_url,pixiv_url,description,genres,tags,circle_cut_filename,priority_color,memo,absence_status,existing_only_status,catalog_status,checked,raw_json,name_key,penname_key); CREATE TABLE items (id INTEGER PRIMARY KEY,circle_id,name,price,type,description,purchase_status,name_key); CREATE TABLE item_images (circle_id,filename,source);");
  const adapter = { runAsync: async (sql, ...params) => {
    const r = db.prepare(sql).run(...params);
    return { lastInsertRowId: Number(r.lastInsertRowid) };
  }};
  const outcomes = { "欠席": "absence", "予告": "preview", "確定": "confirmed" };
  const { crawlCommit } = loadWithMocks({
    "expo-file-system/legacy": { documentDirectory: "file:///test/" },
    "expo-keep-awake": { activateKeepAwakeAsync: async () => {}, deactivateKeepAwake: () => {} },
    "./adapter-factory": {},
    "./image-downloader": {},
    "./vision-analyzer": {},
    "./site-schema-store": {},
    "../database": { getDatabase: async () => adapter, normalizePurchaseLookupKey: value => value ?? "", refreshItemSearchIndexForCircle: async () => {} },
    "./twitter-grok": { fetchOshinagaki: async (name, url, event, date) => {
      assert.equal(event, "ug4v"); assert.equal(date, "2026-12-06");
      return { status: "success", data: {
        classification: outcomes[name], tweetUrl: postUrl, imageUrls: [], items: name === "確定" ? [{ name: "本", price: 500 }] : [],
      }};
    }},
  }, () => require("./pipeline"));
  try {
    const result = await crawlCommit({
      event: { name: "ug4v", url: "https://example.invalid/", date: "2026-12-06" },
      circles: Object.keys(outcomes).map(name => ({name, twitter_url: "https://x.com/fixture"})),
      adapterName: "test",
    }, { url: "https://example.invalid/", downloadImages: false, fetchTwitterCatalog: true });
    const rows = db.prepare("SELECT name,absence_status,catalog_status,memo FROM circles ORDER BY id").all();
    assert.deepEqual(rows.map(r => [r.name,r.absence_status,r.catalog_status,r.memo]), [
      ["欠席","欠席",null,postUrl],["予告",null,"preview",postUrl],["確定",null,"confirmed",postUrl],
    ]);
    assert.equal(db.prepare("SELECT COUNT(*) AS n FROM items").get().n, 1);
    assert.equal(result.twitterProcessing.absenceCount, 1);
    assert.equal(result.twitterProcessing.previewCount, 1);
    assert.equal(result.twitterProcessing.successCount, 1);
    assert.deepEqual(JSON.parse(db.prepare("SELECT metadata_json FROM events").get().metadata_json).twitter_processing, result.twitterProcessing);
  } finally { db.close(); }
});
