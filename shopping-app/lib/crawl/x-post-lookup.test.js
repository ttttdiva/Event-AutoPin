const assert = require("node:assert/strict");
const test = require("node:test");
const fs = require("node:fs");
const ts = require("typescript");
const source = ts.transpileModule(fs.readFileSync(require.resolve("./x-post-lookup.ts"), "utf8"), { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020 } }).outputText;
function load(fetch) { const exports = {}; new Function("exports", "fetch", source)(exports, fetch); return exports.fetchXPostDetail; }
test("公開投稿の本文と全写真を取得", async () => {
 const lookup = load(async url => { assert.match(url, /cdn\.syndication\.twimg\.com/); return { ok: true, json: async () => ({ id_str: "123", text: "本文", photos: [{url:"https://pbs.twimg.com/a.jpg"},{url:"https://pbs.twimg.com/b.jpg"}] }) }; });
 const post = await lookup("123");
 assert.equal(post.id, "123");
 assert.equal(post.text, "本文");
 assert.deepEqual(post.imageUrls, ["https://pbs.twimg.com/a.jpg", "https://pbs.twimg.com/b.jpg"]);
 assert.deepEqual(post.selfReplies, []);
});
test("取得不能を具体的に報告", async () => {
 await assert.rejects(load(async () => ({ok:false,status:403}))( "123"), /403/);
 await assert.rejects(load(async () => ({ok:true,json:async()=>({})}))( "123"), /非公開/);
});

test("長文と途中切れを区別", async () => {
 const make = data => load(async()=>({ok:true,json:async()=>({id_str:"123",text:"短縮",...data})}))("123");
 assert.equal((await make({truncated:true, note_tweet:{note_tweet_results:{result:{text:"長い全文"}}}})).text,"長い全文");
 await assert.rejects(make({truncated:true}),/全文/);
 await assert.rejects(make({note_tweet:{}}),/全文/);
});
test("写真の不一致や欠落を拒否", async () => {
 const make = data => load(async()=>({ok:true,json:async()=>({id_str:"123",text:"本文",...data})}))("123");
 await assert.rejects(make({mediaDetails:[{type:"photo",media_url_https:"https://pbs.twimg.com/a"}],photos:[]}),/すべて/);
 await assert.rejects(make({photos:[{}]}),/画像URL/);
 assert.deepEqual((await make({mediaDetails:[{type:"photo",media_url_https:"https://pbs.twimg.com/a"}],photos:[{url:"https://pbs.twimg.com/a"}]})).imageUrls,["https://pbs.twimg.com/a"]);
});
test("取得のタイムアウトで中断しタイマーを解除", async () => {
 let cleared = false;
 const exports = {};
 new Function("exports","fetch","setTimeout","clearTimeout",source)(exports, (_url, options) => new Promise((_resolve,reject)=>options.signal.addEventListener("abort",()=>reject(new Error("abort")))), callback => { queueMicrotask(callback); return 1; }, () => {cleared=true;});
 await assert.rejects(exports.fetchXPostDetail("123"),/タイムアウト/);
 assert.equal(cleared,true);
});

const user = { screen_name: "circle", id_str: "42" };
function relay(id, fields, conversation, { authorId = "42", resultId = id } = {}) {
 const data = { tweet_result_by_rest_id: { rest_id: id, result: {
   rest_id: resultId, core: { user_results: { result: { rest_id: authorId } } }, ...fields,
 } }, ...conversation };
 return `<script>const payload = {value:${JSON.stringify(JSON.stringify({ data }))}};</script>`;
}

test("HTMLの投稿者とNote IDを照合して短い差分の全文も復元", async () => {
 const embedded = { id_str: "123", user, text: "全文の冒頭…", note_tweet: { id: "note-1" } };
 const full = "全文の冒頭から末尾";
 const note = { note_tweet: { note_tweet_results: { id: "note-1", result: { text: full } } } };
 const calls = [];
 const lookup = load(async (url, options) => {
   calls.push(url);
   assert.equal(options.credentials, "omit");
   return url.includes("cdn.syndication")
     ? { ok: true, json: async () => embedded }
     : { ok: true, text: async () => relay("999", note) + relay("123", note, {}, { authorId: "99" }) + relay("123", note) };
 });
 assert.equal((await lookup("123")).text, full);
 assert.equal(calls.length, 2);
 await assert.rejects(load(async url => url.includes("cdn.syndication")
   ? { ok: true, json: async () => embedded }
   : { ok: true, text: async () => relay("123", note, {}, { authorId: "99" }) })("123"), /全文/);
});

test("Articleは記事IDが一致する構造化本文を採用", async () => {
 const embedded = { id_str: "123", user, text: "https://t.co/article", article: { rest_id: "987", id: "Article-987" } };
 const article = { article: { article_results: { result: { id: "Article-987", title: "題名", plain_text: "第一段落\n\n第二段落" } } } };
 const lookup = load(async url => url.includes("cdn.syndication")
   ? { ok: true, json: async () => embedded }
   : { ok: true, text: async () => relay("123", article, {}, { resultId: null }) });
 assert.equal((await lookup("123")).text, "題名\n\n第一段落\n\n第二段落");
});

test("返信は同一投稿者と親子を検証し、引用を別の投稿として保持", async () => {
 const posts = {
   123: { user, text: "イベントのお品書きの続きはツリーへ", quoted_tweet: { id_str: "999", user: { id_str: "99" }, text: "他サークル" } },
   124: { user, text: "頒布の詳細", in_reply_to_status_id_str: "123" },
   125: { user: { id_str: "99" }, text: "他人の返信", in_reply_to_status_id_str: "123" },
   126: { user, text: "関係のない投稿", in_reply_to_status_id_str: "999" },
   127: { user, text: "続報", in_reply_to_status_id_str: "124" },
 };
 const items = ["124", "125", "126", "127"].map(id => ({ item: { content: { tweet_results: { result: { rest_id: id } } } } }));
 const conversation = { threaded_conversation_with_injections_v2: { instructions: [{ entries: [{ content: { display_type: "VerticalConversation", items } }] }] } };
 const lookup = load(async url => {
   if (!url.includes("cdn.syndication")) return { ok: true, text: async () => relay("123", {}, conversation) };
   const id = new URL(url).searchParams.get("id");
   return { ok: true, json: async () => ({ id_str: id, ...posts[id] }) };
 });
 const post = await lookup("123", true);
 assert.equal(post.repliesPartial, true);
 assert.deepEqual(post.selfReplies.map(p => [p.id, p.parentId]), [["124", "123"], ["127", "124"]]);
 assert.equal(post.quotedPost.id, "999");
 assert.equal(post.quotedPost.quoteOf, "123");
 assert.equal(post.text, posts[123].text);
});

test("HTTP 429後の公開取得は即時再試行しない", async () => {
 let requests = 0;
 const lookup = load(async () => { requests++; return { ok: false, status: 429 }; });
 await assert.rejects(lookup("123"), /HTTP 429/);
 await assert.rejects(lookup("124"), /待機中/);
 assert.equal(requests, 2);
});

test("syndication 403時はFxTwitterへフォールバック", async () => {
 const calls = [];
 const lookup = load(async url => {
   calls.push(url);
   if (url.includes("cdn.syndication")) return { ok: false, status: 403 };
   assert.match(url, /api\.fxtwitter\.com\/i\/status\/123/);
   return { ok: true, json: async () => ({ code: 200, tweet: {
     id: "123", text: "お品書き本文", replying_to_status: "100",
     author: { screen_name: "circle", name: "サークル", id: "42" },
     media: { all: [
       { type: "photo", url: "https://pbs.twimg.com/media/abc.jpg?name=orig" },
       { type: "video", url: "https://video.twimg.com/ext_tw_video/1.mp4" },
     ] },
     quote: { id: "999", text: "引用本文", author: { screen_name: "other", id: "99" }, media: { all: [] } },
   } }) };
 });
 const post = await lookup("123");
 assert.equal(calls.length, 2);
 assert.equal(post.source, "fxtwitter");
 assert.equal(post.author, "circle");
 assert.equal(post.authorId, "42");
 assert.equal(post.parentId, "100");
 assert.equal(post.text, "お品書き本文");
 assert.deepEqual(post.imageUrls, ["https://pbs.twimg.com/media/abc.jpg"]);
 assert.equal(post.quotedPost.id, "999");
 assert.equal(post.quotedPost.author, "other");
 assert.deepEqual(post.selfReplies, []);
});
