# EventMonitor の投稿をおしながき候補に使う

EventMonitor で取得済みの公開イベント投稿を、通常のおしながき探索の前に確認できる。EventMonitor は名簿・元投稿・既存の添付参照を管理する。Event-AutoPin がイベントとサークルを照合し、頒布物と採用結果をイベントの `event.json` に保存する。

## 設定

1. EventMonitor 側で公開名簿を初期化し、`python -m src.event_post_candidates` に対応する版を使う。
2. Event-AutoPin の起動環境で `EVENT_AUTOPIN_EVENT_MONITOR_PATH` を EventMonitor のチェックアウトの絶対パスに設定する。Windows ではその配下の `venv/Scripts/python.exe` を使用する。
3. 既存のクロール設定で、おしながきの本文と画像の同時解析を利用できることを確認する。

パスを設定すると、既存の公開 X アカウント URL が紐付いたサークルについて先読みを試す。候補は取得済み投稿の範囲に限られる。先読みを試す前にイベント名・開催日・サークル名・既知のスペースとアカウントを渡し、開催日に近くイベント情報と一致する投稿を先に確認する。

## 採用と復帰

- 投稿本文と添付画像を既存の同時解析に渡す。対象イベントと対象サークルの一致、完成したおしながき、根拠付きの頒布物、検証済み画像、保存後の再読込を確認したときに従来探索を省く。
- 取得不可、候補なし、予告、照合不明、画像不足、通常の解析失敗、保存失敗はそれぞれ記録し、従来探索を使う。Grok Build の応答不明・取り消し時は既存の打ち切り条件が適用される。
- EventMonitor が現行ハンドルから提供する候補には、作成時点の投稿者 ID が未確認のものもある。対象サークルとの照合には既存の投稿本文と画像を使う。
- 検証済みの既存ローカル画像を優先する。利用できないときは、保存されている画像 CDN の参照を通常の画像取得に使う。
- `event.json` のサークルに `event_monitor_provenance` を保存し、候補の投稿 ID と URL、照合結果と採用根拠を再読込できる。探索の省略数やフォールバック理由はクロール結果の診断に記録する。

## 検証

EventMonitor は `src.event_post_candidates` の CLI と、既存の SQLite 内の名簿・イベント投稿・画像対応を読み取る。Event-AutoPin は `src/utils/event_monitor_client.py` で CLI を呼び、`src/processors/catalog_post.py` と通常のサークル探索を通して採否を決める。追加のテーブル移行はない。

```powershell
python -m pytest tests/unit/test_event_monitor_client.py tests/unit/test_catalog_post_joint.py -q
```

実データ上の探索時間の変化は、接続を有効にした同一対象のクロール結果にある採用数、除外理由、従来探索の呼出回数と経過時間から確認できる。
