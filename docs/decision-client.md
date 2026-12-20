# 共通判断クライアント（お品書き投稿の候補判定）

イベント参加サークルのお品書き投稿探索（`TwitterExtractor.extract_catalog_tweets`）は、キーワード判定に加えて、
版固定の共通判断クライアント `vendor/aoitalk_decision/`（41_AoiTalk を正本とする同梱物）で投稿を分類し、
既存の本文判定・画像解析へ渡す候補を決める。判断そのもの（モデル選択・フォールバック・利用枠・送信審査・
クールダウン）はクライアント側の責務で、このリポジトリには複製しない。ポリシーは `src/utils/catalog_post_gate.py`、
クライアントの組み立ては `src/utils/catalog_decision_client.py`。

## 候補保持の方針

分類は4択 `catalog`（お品書き・頒布告知）/ `absence`（不参加・欠席・委託のみ）/ `unrelated`（無関係）/
`insufficient`（本文だけでは判断不能）。アプリID `event-autopin`、用途ID `catalog_post_candidate`、質問ID `post_kind`。
投稿本文・投稿時刻・イベント名・開催日だけを送り、画像・URLは送らない。

| 投稿 | 扱い |
| --- | --- |
| 分類が `catalog` / `absence`（強さは問わない） | 本文判定の候補に加える（キーワードに一致しなくても） |
| キーワード一致・本文だけ・強い否定（`unrelated` で確率・confidence とも 0.85 以上、単独最多） | 候補から除外する |
| 画像付き | 分類が否定でも、障害・不明・本文不足でも候補から外さない。本文判定が拾わなかった画像付き投稿は、順位（本文判定対象→不明/不足→強い否定）と新しさで最大 2 件、既存の本文+全画像の同時解析へ回す |
| 本文が短い（URL・メンションを除いて 4 文字未満）・投稿時刻不明 | 問い合わせず、画像があれば候補、なければ従来どおり |
| 分類の障害（`denied` / `quota` / `cooldown` / `unavailable` / `invalid`）・同点・不正応答 | 否定にしない。キーワード一致は従来どおり候補、画像付きは保持 |
| ローカル小型モデル（Torchcast/d1）の否定 | 未較正のため除外に使わない（`allow_local_negative: true` にした場合だけ使う） |

- 画像付き投稿の保持は、本文+全画像の同時解析（`oshinagaki_post` など API 設定）が有効なときだけ行う。
  従来の本文のみの経路は変えない。保持した画像の解析が非該当なら、サークルの状態は何も変えない。
  保持候補の解析が失敗したときは、本文由来の候補があればその結果（確定・予告など）を維持し、
  失敗した保持候補だけを再確認に回す（既読にしない）。本文由来の候補が無いときは従来どおり例外にし、既読にしない。
- `fetch_stats.outcome` / `catalog_detected_count` は本文判定の結果のままで、画像解析で採用されたときだけ
  `catalog_found` に更新する。`fetch_stats.decision_gate` に分類件数、`decision_image_candidate_count` に保持件数を残す。
- 分類の呼び出しは 1 回の探索で最大 120 件、4 並列。連続 3 回失敗したら以降の問い合わせを止める。

## 接続先

41_AoiTalk が稼働していれば認証付きローカルAPIへ渡し、利用量・クレジット・送信審査は41側で一元化される。
41が不在・停止中のときだけ、単体経路 Jev → OpenAI Decisions API → Gemini Decision v2 → Torchcast Decision 4B を
固定順で試し、41が復旧すると次の呼び出しから41へ戻る。41が `denied` / `quota` を返した場合は迂回しない（候補保持の
方針どおり、障害として扱う）。鍵は設定へ書かず環境変数（`.env` 可）で渡す: `JEV_API_KEY` /
`OPENAI_DECISION_API_KEY` / `GEMINI_DECISION_API_KEY`。OpenAI は既定で無効（無料枠の確認値か明示した有料上限があるときだけ）。

## 設定

任意の `decision.config.json`（Git管理外・秘密を含めない）をリポジトリ直下に置く。

```json
{
  "enabled": true,
  "image_only_limit": 2,
  "allow_local_negative": false,
  "decision": {
    "external_allowed": true,
    "openai": {"enabled": false},
    "torchcast": {"enabled": true, "autostart": false}
  }
}
```

- `decision` は共通クライアントの設定（キーは `vendor/aoitalk_decision` の契約 `contract=1`）をそのまま渡す。
- 環境変数 `EVENT_AUTOPIN_DECISION_GATE=0` または `"enabled": false` で判定ゲートを使わず、従来のキーワード判定だけに戻る。
  同梱クライアントが無い・読めない・設定が不正な場合も従来のキーワード判定のまま動く。
- Torchcast は常駐処理を邪魔しないよう、既定では自動起動しない（`autostart: false` は 41/単体ランタイムが
  起動済みのときだけ使う）。

## 同梱クライアントの更新と検査

`vendor/aoitalk_decision/` は手編集しない（`VERSION` と `MANIFEST.sha256` 付き）。41 のツリーがある環境で更新する:

```powershell
python <41_AoiTalk>\scripts\sync_decision_client.py --target . --write   # 更新
python <41_AoiTalk>\scripts\sync_decision_client.py --target . --check    # 差分検査（書き込まない）
```

41 が無い環境でも、同梱物自身で整合（`MANIFEST.sha256` と実ファイル）を検査できる。`scripts/check.ps1` から自動で呼ばれる:

```powershell
$env:PYTHONPATH = "vendor"; python -m aoitalk_decision.vendor check --dir vendor/aoitalk_decision
```

## 試験

- 単体試験は偽クライアントだけを使い、41・外部には接続しない（`tests/conftest.py` が既定でゲートを無効にする）:
  `python -m pytest tests/unit/test_catalog_post_gate.py -q`
- 実機疎通・停止/復帰・枠・秘匿の確認は、`python -m aoitalk_decision status`（41到達性と経路ごとの状態）と
  クライアントの秘匿ログ `%LOCALAPPDATA%\AoiTalk\decision\logs\decision-YYYYMMDD.jsonl`
  （モデル・経路・理由コードのみ。本文は書かれない）で行う。
