"""お品書き投稿探索の候補保持ゲート。外部・41・ネットワークへは接続せず、偽クライアントで検証する。"""

import asyncio
import hashlib
import json
from datetime import datetime, timedelta, timezone
from pathlib import Path
from types import SimpleNamespace

import pytest

import src.utils.catalog_decision_client as decision_client
import src.utils.twitter_extractor as twitter_extractor_module
from src.utils.catalog_post_gate import (
    LABELS,
    QUESTION,
    CatalogPostGate,
    Verdict,
    failure_verdict,
    has_photos,
    meaningful_text,
    plan_post,
    verdict_from_answer,
    verdict_from_decision,
)
from src.utils.llm_client import LLMClient
from src.utils.twitter_extractor import TwitterExtractor


def answer(winner="unrelated", probability=0.95, confidence=0.9):
    rest = (1 - probability) / (len(LABELS) - 1)
    return {"type": "choice", "choice": winner, "confidence": confidence,
            "probabilities": {key: probability if key == winner else rest for key in LABELS}}


def decision(status="ok", winner="unrelated", route="jev", provider="", reason="", **kwargs):
    answers = {"post_kind": answer(winner, **kwargs)} if status == "ok" else {}
    return SimpleNamespace(status=status, answers=answers, route=route, provider=provider or route,
                           reason_code=reason)


def strong(label="unrelated", route="jev"):
    return Verdict(label=label, probability=0.95, confidence=0.9, route=route)


# --- 回答の検証 -------------------------------------------------------------------------

@pytest.mark.parametrize("winner", LABELS)
def test_single_winner_becomes_verdict(winner):
    verdict = verdict_from_answer(answer(winner), route="jev")
    assert verdict.usable and verdict.label == winner and verdict.route == "jev"


@pytest.mark.parametrize("change", [
    lambda a: a.update(choice="catalog"),
    lambda a: a["probabilities"].update(unrelated=True),
    lambda a: a["probabilities"].update(unrelated=float("nan")),
    lambda a: a["probabilities"].update(unrelated=0.5),
    lambda a: a["probabilities"].pop("absence"),
    lambda a: a.update(confidence=1.5),
    lambda a: a.update(confidence="0.9"),
    lambda a: a.update(choice="other"),
    lambda a: a.update(probabilities=None),
])
def test_invalid_or_inconsistent_answer_is_a_failure_not_a_negative(change):
    data = answer()
    change(data)
    verdict = verdict_from_answer(data)
    assert not verdict.usable and verdict.failure and not verdict.strong_negative()


def test_tied_answer_is_ambiguous():
    probs = {"catalog": 0.45, "absence": 0.05, "unrelated": 0.45, "insufficient": 0.05}
    verdict = verdict_from_answer({"type": "choice", "choice": "unrelated", "probabilities": probs, "confidence": 0.9})
    assert verdict.failure == "ambiguous_answer"


@pytest.mark.parametrize("status", ["denied", "quota", "cooldown", "unavailable", "invalid"])
def test_non_ok_decision_is_a_failure_and_never_a_negative(status):
    verdict = verdict_from_decision(decision(status, reason="reason_code_x"))
    assert verdict.failure == "reason_code_x" and not verdict.usable and not verdict.strong_negative()
    assert verdict_from_decision(decision(status, reason="")).failure == status


def test_decision_via_gateway_uses_actual_provider_as_route():
    assert verdict_from_decision(decision(route="41", provider="torchcast")).route == "torchcast"
    assert verdict_from_decision(decision(route="jev")).route == "jev"
    assert verdict_from_decision(SimpleNamespace(status="ok", answers=None, route="jev", provider="")).failure


# --- 1投稿の扱い ------------------------------------------------------------------------

def test_strong_negative_thresholds_and_local_route():
    assert strong().strong_negative()
    assert not Verdict(label="unrelated", probability=0.84, confidence=0.95, route="jev").strong_negative()
    assert not Verdict(label="unrelated", probability=0.95, confidence=0.84, route="jev").strong_negative()
    assert not strong(route="torchcast").strong_negative()
    assert not strong(route="d1").strong_negative()
    assert strong(route="torchcast").strong_negative(allow_local=True)
    assert not strong("insufficient").strong_negative()


@pytest.mark.parametrize("photos,keyword,verdict,pool,rank,reason", [
    # 本文だけ: キーワード一致でも強い否定のときだけ除外。弱い否定・不明・障害・ローカルは保持。
    (False, True, strong(), False, None, "decision_negative"),
    (False, True, strong(route="torchcast"), True, None, "keyword"),
    (False, True, Verdict(label="unrelated", probability=0.6, confidence=0.9), True, None, "keyword"),
    (False, True, failure_verdict("unavailable"), True, None, "keyword"),
    (False, True, None, True, None, "keyword"),
    (False, True, strong("catalog"), True, None, "decision_positive"),
    # キーワードなしの本文だけ: 肯定だけが新たに候補へ入る。それ以外は従来どおり対象外。
    (False, False, strong("catalog"), True, None, "decision_positive"),
    (False, False, strong("absence"), True, None, "decision_positive"),
    (False, False, strong(), False, None, "no_signal"),
    (False, False, failure_verdict("quota"), False, None, "no_signal"),
    (False, False, None, False, None, "no_signal"),
    # 画像付き: 本文の否定・障害・本文不足でも画像候補から外さない。
    (True, True, strong(), True, 0, "keyword"),
    (True, False, strong(), False, 2, "image_retained"),
    (True, False, strong("insufficient"), False, 1, "image_retained"),
    (True, False, failure_verdict("denied"), False, 1, "image_retained"),
    (True, False, None, False, 1, "image_retained"),
    (True, False, strong("catalog"), True, 0, "decision_positive"),
])
def test_plan_post_matrix(photos, keyword, verdict, pool, rank, reason):
    plan = plan_post(photos=photos, keyword_hit=keyword, verdict=verdict)
    assert (plan.in_pool, plan.image_rank, plan.reason) == (pool, rank, reason)


def test_plan_allows_local_negative_only_when_enabled():
    assert plan_post(photos=False, keyword_hit=True, verdict=strong(route="torchcast")).in_pool
    assert not plan_post(photos=False, keyword_hit=True, verdict=strong(route="torchcast"),
                         allow_local_negative=True).in_pool


def test_text_helpers():
    assert meaningful_text("  https://t.co/x @user  あ い\n") == "あい"
    assert meaningful_text(None) == ""
    assert not has_photos(SimpleNamespace(media=None))
    assert not has_photos(SimpleNamespace(media=SimpleNamespace(photos=[])))
    assert has_photos(SimpleNamespace(media=SimpleNamespace(photos=[SimpleNamespace(url="u")])))
    assert not has_photos(SimpleNamespace())


def test_question_defines_every_label_with_exclusions():
    assert set(QUESTION["criteria"]) == set(LABELS) and QUESTION["type"] == "choice"
    assert all({"description", "examples", "exclude"} <= set(item) for item in QUESTION["criteria"].values())


# --- ゲート全体 -------------------------------------------------------------------------

BASE = datetime(2026, 12, 1, tzinfo=timezone.utc)


def tweet(id_, text="今日はいい天気ですね", *, photos=0, day=0, keyword=False):
    media = SimpleNamespace(photos=[SimpleNamespace(url=f"https://pbs.twimg.com/media/{id_}-{i}.jpg") for i in range(photos)]) if photos else None
    return SimpleNamespace(id=id_, date=BASE + timedelta(days=day), rawContent=text, media=media,
                           user=SimpleNamespace(id=1, username="circle"), keyword=keyword, retweetedTweet=None)


def run(coro):
    return asyncio.run(coro)


def select(gate, tweets, **kwargs):
    return run(gate.select(tweets, is_keyword=lambda t: t.keyword, **kwargs))


class Script:
    """本文ごとの Verdict を返す偽クライアント。送信内容を記録する。"""

    def __init__(self, table=None, default=None):
        self.table, self.default, self.calls = table or {}, default, []

    async def __call__(self, text, posted_at, event_name, event_date):
        self.calls.append((text, posted_at, event_name, event_date))
        value = self.table.get(text, self.default)
        if isinstance(value, Exception):
            raise value
        return value if value is not None else strong()


def test_positive_without_keyword_enters_pool_and_negative_drops_keyword_text_only():
    ask = Script({"新刊の予定です": strong("catalog"), "頒布の雑談": strong()})
    tweets = [tweet(1, "新刊の予定です"), tweet(2, "頒布の雑談", keyword=True), tweet(3, "雑談です雑談", keyword=False)]
    selection = select(CatalogPostGate(ask), tweets, event_name="テスト祭", event_date="2026-12-31")
    assert [t.id for t in selection.pool] == [1]
    assert selection.counts["dropped_negative"] == 1 and selection.counts["positive"] == 1
    assert ask.calls[0][2:] == ("テスト祭", "2026-12-31")
    assert ask.calls[0][1] == BASE.isoformat()


def test_image_post_is_never_dropped_by_text_negation_and_is_not_queried_when_keyword_hit():
    ask = Script({"否定される本文": strong()})
    tweets = [tweet(1, "否定される本文", photos=1), tweet(2, "新刊のお品書き", photos=2, keyword=True)]
    selection = select(CatalogPostGate(ask), tweets)
    assert [t.id for t in selection.pool] == [2]
    assert [call[0] for call in ask.calls] == ["否定される本文"]  # キーワード一致+画像は問い合わせない
    assert [t.id for t in selection.image_only((), 5)] == [2, 1]  # 本文判定の対象(順位0)が先、強い否定(順位2)が後


def test_insufficient_text_with_image_is_kept_without_asking_and_text_only_is_dropped():
    ask = Script()
    tweets = [tweet(1, "👍", photos=1), tweet(2, "👍"), tweet(3, "https://t.co/x @a", photos=1)]
    selection = select(CatalogPostGate(ask), tweets)
    assert ask.calls == [] and selection.pool == []
    assert [t.id for t in selection.image_only((), 5)] == [1, 3]  # 同順位・同時刻は入力順
    assert selection.counts["insufficient_text"] == 3


def test_failures_keep_candidates_and_stop_after_consecutive_failures():
    ask = Script(default=failure_verdict("unavailable"))
    tweets = [tweet(i, f"本文その{i}です", keyword=(i % 2 == 0), photos=(1 if i == 7 else 0)) for i in range(1, 9)]
    selection = select(CatalogPostGate(ask, concurrency=1), tweets)
    assert [t.id for t in selection.pool] == [2, 4, 6, 8]  # キーワード一致は従来どおり、障害で落とさない
    assert len(ask.calls) == 3 and selection.counts["unknown"] == 8
    assert [t.id for t in selection.image_only((), 5)] == [7]


def test_client_exception_is_unknown_not_negative_and_cancellation_propagates():
    ask = Script(default=RuntimeError("SECRET_PROVIDER_DETAIL"))
    selection = select(CatalogPostGate(ask), [tweet(1, "新刊です予定", keyword=True)])
    assert [t.id for t in selection.pool] == [1] and selection.counts["unknown"] == 1

    async def cancelled(*_):
        raise asyncio.CancelledError

    with pytest.raises(asyncio.CancelledError):
        select(CatalogPostGate(cancelled), [tweet(1, "新刊です予定", keyword=True)])


def test_non_verdict_result_is_unknown():
    async def odd(*_):
        return {"label": "unrelated"}

    selection = select(CatalogPostGate(odd), [tweet(1, "新刊です予定", keyword=True)])
    assert [t.id for t in selection.pool] == [1] and selection.counts["unknown"] == 1


def test_image_only_excludes_chosen_ids_orders_by_rank_then_recency_and_respects_limit():
    ask = Script({"肯定です告知": strong("catalog"), "弱い否定です": Verdict(label="unrelated", probability=0.5, confidence=0.9),
                  "強い否定です": strong()})
    tweets = [tweet(1, "強い否定です", photos=1, day=5), tweet(2, "弱い否定です", photos=1, day=1),
              tweet(3, "肯定です告知", photos=1, day=2), tweet(4, "新しい弱否定です", photos=1, day=9)]
    ask.table["新しい弱否定です"] = Verdict(label="insufficient", probability=0.9, confidence=0.9)
    selection = select(CatalogPostGate(ask, image_only_limit=3), tweets)
    assert [t.id for t in selection.pool] == [3]
    assert [t.id for t in selection.image_only({3}, 3)] == [4, 2, 1]  # 順位1(新しい順)→順位2
    assert [t.id for t in selection.image_only({3, 4}, 1)] == [2]
    assert selection.image_only((), 0) == []


def test_local_negative_is_not_used_to_drop_and_max_queries_is_bounded():
    ask = Script(default=strong(route="torchcast"))
    selection = select(CatalogPostGate(ask, max_queries=2), [tweet(i, f"新刊本文{i}です", keyword=True) for i in range(5)])
    assert len(ask.calls) == 2 and len(selection.pool) == 5
    assert selection.counts["dropped_negative"] == 0


# --- 抽出器への結線 ---------------------------------------------------------------------

ACCOUNT = SimpleNamespace(id=1, username="circle")


def extractor_with(posts, gate, llm_response, calls):
    class Timeline:
        async def user_by_login(self, _name):
            return ACCOUNT

        async def user_tweets(self, _id, limit):
            for post in posts:
                yield post

    extractor = object.__new__(TwitterExtractor)
    extractor._initialized = True
    extractor.api_instances = [Timeline()]
    extractor.current_account_index = 0
    extractor._twscrape_unavailable_reason = None
    extractor.effective_additional_prompt = ""
    extractor._is_catalog_tweet = lambda t: t.keyword
    extractor._is_absence_tweet = lambda _t: False
    extractor.decision_gate = gate
    llm = object.__new__(LLMClient)
    llm.logger = twitter_extractor_module.logger
    llm.extract_data = lambda prompt, **_o: calls.append(prompt) or llm_response
    extractor.llm_client = llm
    return extractor


def extract(extractor, **kwargs):
    return asyncio.run(extractor.extract_catalog_tweets(
        "circle", datetime(2026, 12, 1), days_before=1, days_after=1, event_name="テスト祭", **kwargs))


def posts_for_gate():
    return [
        tweet(10, "お品書きです新刊あり", photos=1, keyword=True, day=0),
        tweet(11, "ありがとうございました感想", photos=1, day=0),
        tweet(12, "日常のつぶやきです", day=0),
        tweet(13, "今夜の食事の話です", photos=2, day=0),
    ]


def test_gate_is_not_used_unless_requested_even_when_attached():
    ask = Script()
    calls = []
    extractor = extractor_with(posts_for_gate(), CatalogPostGate(ask), '{"catalog_indices":[0],"absence_indices":[],"best_index":0}', calls)
    result = extract(extractor)
    assert [t["id"] for t in result] == [10] and ask.calls == []
    assert "decision_gate" not in result.fetch_stats and result.fetch_stats["keyword_candidate_count"] == 1


def test_gate_retains_image_posts_after_text_judgement_without_changing_detected_counts():
    ask = Script({"ありがとうございました感想": strong(), "今夜の食事の話です": strong("insufficient")})
    calls = []
    extractor = extractor_with(posts_for_gate(), CatalogPostGate(ask, image_only_limit=2),
                               '{"catalog_indices":[],"absence_indices":[],"best_index":null}', calls)
    result = extract(extractor, use_decision_gate=True, image_candidates=True)
    stats = result.fetch_stats
    # 本文判定は「お品書き無し」だが、画像付き投稿は既存の画像解析用に保持される（最大2件、順位→新しい順）。
    assert stats["outcome"] == "no_catalog_found" and stats["catalog_detected_count"] == 0
    assert stats["keyword_candidate_count"] == 1 and stats["decision_image_candidate_count"] == 2
    assert [(t["id"], t.get("candidate_source")) for t in result] == [(10, "image_retained"), (13, "image_retained")]
    assert all(not t["is_absence"] and not t["is_best"] and t["media"] for t in result)
    assert sorted(result.checked_tweet_ids) == [10, 11, 12, 13]
    assert len(calls) == 1 and "ありがとうございました" not in calls[0]


def test_gate_text_confirmed_candidates_come_first_and_are_not_duplicated():
    ask = Script({"日常のつぶやきです": strong("catalog")})
    calls = []
    extractor = extractor_with(posts_for_gate(), CatalogPostGate(ask), '{"catalog_indices":[0,1],"absence_indices":[],"best_index":1}', calls)
    result = extract(extractor, use_decision_gate=True, image_candidates=True)
    stats = result.fetch_stats
    assert stats["outcome"] == "catalog_found" and stats["catalog_detected_count"] == 2
    confirmed = [t for t in result if t.get("candidate_source") != "image_retained"]
    assert [t["id"] for t in confirmed] == [12, 10] and confirmed[0]["is_best"]
    retained = [t["id"] for t in result if t.get("candidate_source") == "image_retained"]
    assert retained == [11, 13] and len(result) == len(set(t["id"] for t in result))


def test_gate_without_image_candidates_flag_never_adds_image_only_posts():
    ask = Script({"日常のつぶやきです": strong("catalog")})
    extractor = extractor_with(posts_for_gate(), CatalogPostGate(ask), '{"catalog_indices":[],"absence_indices":[],"best_index":null}', [])
    result = extract(extractor, use_decision_gate=True)
    assert list(result) == [] and "decision_image_candidate_count" not in result.fetch_stats


def test_gate_only_image_posts_still_reach_image_analysis_when_no_keyword_candidate():
    posts = [tweet(21, "日常のつぶやきです", day=0), tweet(22, "景色の写真です", photos=1, day=0)]
    extractor = extractor_with(posts, CatalogPostGate(Script()), "{}", [])
    result = extract(extractor, use_decision_gate=True, image_candidates=True)
    assert [t["id"] for t in result] == [22] and result[0]["candidate_source"] == "image_retained"
    assert result.fetch_stats["outcome"] == "no_catalog_found" and result.fetch_stats["ai_filter_call_count"] == 0


def test_gate_failure_falls_back_to_keyword_selection():
    class Broken:
        image_only_limit = 2

        async def select(self, *args, **kwargs):
            raise RuntimeError("SECRET")

    calls = []
    extractor = extractor_with(posts_for_gate(), Broken(), '{"catalog_indices":[0],"absence_indices":[],"best_index":0}', calls)
    result = extract(extractor, use_decision_gate=True, image_candidates=True)
    assert [t["id"] for t in result] == [10] and result.fetch_stats["keyword_candidate_count"] == 1


# --- 後段（本文+全画像の同時解析）への結線 ---------------------------------------------------

def processor_with(tmp_path, monkeypatch, responses, candidates, gate=True):
    from tests.unit.test_catalog_post_joint import prepare_processor

    processor, requests, downloads, _ = prepare_processor(tmp_path, monkeypatch, responses)
    seen = []

    class Candidates(list):
        checked_tweet_ids = [1, 2, 3]
        fetch_stats = {"outcome": "no_catalog_found", "catalog_detected_count": 0}

    async def extract_catalog_tweets(**kwargs):
        seen.append(kwargs)
        return Candidates(candidates)

    processor.twitter_extractor.extract_catalog_tweets = extract_catalog_tweets
    if gate:
        processor.twitter_extractor.decision_gate = CatalogPostGate(Script())
    processor._test_stats = Candidates.fetch_stats
    return processor, requests, downloads, seen


def retained(id_, url):
    from tests.unit.test_catalog_post_joint import MEDIA

    return {"id": id_, "text": "今日の一枚", "media": MEDIA, "url": url, "is_absence": False,
            "is_best": False, "candidate_source": "image_retained"}


def test_image_retained_candidate_adopted_by_image_analysis_updates_outcome(tmp_path, monkeypatch):
    from src.models import Circle
    from tests.unit.test_catalog_post_joint import result

    processor, requests, downloads, seen = processor_with(
        tmp_path, monkeypatch, [result()], [retained(2, "https://x.com/c/status/2")])
    circle = Circle(name="circle")
    asyncio.run(processor._process_with_twscrape(circle, "user", datetime(2026, 9, 13), "event"))
    assert seen[0]["use_decision_gate"] is True and seen[0]["image_candidates"] is True
    assert len(requests) == 1 and circle.catalog_status == "confirmed" and circle.items
    assert processor._test_stats["outcome"] == "catalog_found" and processor._test_stats["catalog_detected_count"] == 1


def test_image_retained_non_catalog_changes_nothing_and_keeps_outcome(tmp_path, monkeypatch):
    from src.models import Circle
    from tests.unit.test_catalog_post_joint import result

    processor, requests, _, _ = processor_with(
        tmp_path, monkeypatch,
        [result(items=[], classification="not_catalog", event_match="mismatch", catalog_image_indices=[])],
        [retained(2, "https://x.com/c/status/2")])
    circle = Circle(name="circle")
    before = dict(circle.__dict__)
    asyncio.run(processor._process_with_twscrape(circle, "user", datetime(2026, 9, 13), "event"))
    after = dict(circle.__dict__)
    assert after.pop("_checked_tweet_ids") == [1, 2, 3]  # 画像解析で非該当と確認した投稿は既読になる
    assert len(requests) == 1 and after == before
    assert processor._test_stats["outcome"] == "no_catalog_found" and processor._test_stats["catalog_detected_count"] == 0


def test_absence_only_stays_decisive_and_retained_images_are_not_analyzed(tmp_path, monkeypatch):
    from src.models import Circle

    absence = {"id": 1, "text": "今回はテスト祭は不参加です", "media": [], "url": "https://x.com/c/status/1",
               "is_absence": True, "is_best": False}
    processor, requests, _, _ = processor_with(
        tmp_path, monkeypatch, [], [absence, retained(2, "https://x.com/c/status/2")])
    circle = Circle(name="circle")
    asyncio.run(processor._process_with_twscrape(circle, "user", datetime(2026, 9, 13), "テスト祭"))
    assert circle.absence_status == "欠席" and requests == []


def test_gate_flags_are_not_sent_without_a_real_gate_or_to_old_extractors(tmp_path, monkeypatch):
    from src.models import Circle
    from tests.unit.test_catalog_post_joint import MEDIA, result

    processor, _, _, seen = processor_with(
        tmp_path, monkeypatch, [result()], [{"id": 1, "text": "完成版", "media": MEDIA,
                                              "url": "https://x.com/c/status/1", "is_absence": False, "is_best": True}],
        gate=False)
    processor.twitter_extractor.decision_gate = object()  # CatalogPostGate ではない
    asyncio.run(processor._process_with_twscrape(Circle(name="c"), "user", datetime(2026, 9, 13), "event"))
    assert set(seen[0]) == {"username", "event_date", "days_before", "days_after", "event_name", "skip_tweet_ids"}


def test_text_confirmed_candidate_keeps_existing_outcome_ownership(tmp_path, monkeypatch):
    from src.models import Circle
    from tests.unit.test_catalog_post_joint import MEDIA, result

    confirmed = {"id": 1, "text": "完成版の本文", "media": MEDIA, "url": "https://x.com/c/status/1",
                 "is_absence": False, "is_best": True}
    processor, _, _, _ = processor_with(tmp_path, monkeypatch, [result()], [confirmed])
    processor._test_stats["outcome"] = "catalog_found"
    processor._test_stats["catalog_detected_count"] = 1
    asyncio.run(processor._process_with_twscrape(Circle(name="c"), "user", datetime(2026, 9, 13), "event"))
    assert processor._test_stats["outcome"] == "catalog_found" and processor._test_stats["catalog_detected_count"] == 1


def test_retained_image_failure_keeps_text_preview_result(tmp_path, monkeypatch):
    """本文候補が予告でも、保持した画像候補の一時失敗で全体を失敗にせず、保持候補だけ再確認に回す。"""
    from src.models import Circle
    from tests.unit.test_catalog_post_joint import MEDIA, result

    preview = result(items=[], classification="preview", catalog_image_indices=[])
    text = {"id": 1, "text": "予告の本文", "media": MEDIA, "url": "https://x.com/c/status/1",
            "is_absence": False, "is_best": True}
    processor, requests, _, _ = processor_with(
        tmp_path, monkeypatch, [preview, OSError("image offline")],
        [text, retained(2, "https://x.com/c/status/2")])
    processor.catalog_post_analyzer.attempts = processor.catalog_post_analyzer.attempts[:1]
    circle = Circle(name="circle")
    asyncio.run(processor._process_with_twscrape(circle, "user", datetime(2026, 9, 13), "event"))
    assert len(requests) == 2  # 本文候補に加え、保持候補も既存の画像解析へ渡した
    assert circle.catalog_status == "preview" and circle.items == []
    assert 1 in circle._checked_tweet_ids and 2 not in circle._checked_tweet_ids
    assert circle._catalog_recheck_tweet_ids == {2}


def test_retained_image_failure_without_text_candidate_still_raises(tmp_path, monkeypatch):
    """本文候補が無いときは、画像保持候補の失敗を従来どおりエラーとして表面化する。"""
    from src.models import Circle

    processor, requests, _, _ = processor_with(
        tmp_path, monkeypatch, [OSError("image offline")],
        [retained(2, "https://x.com/c/status/2")])
    processor.catalog_post_analyzer.attempts = processor.catalog_post_analyzer.attempts[:1]
    circle = Circle(name="circle")
    circle._checked_tweet_ids = [9]
    with pytest.raises(RuntimeError):
        asyncio.run(processor._process_with_twscrape(circle, "user", datetime(2026, 9, 13), "event"))
    assert len(requests) == 1 and circle.catalog_status is None and circle.items == []
    assert circle._checked_tweet_ids == [9]


# --- クライアントの組み立て -------------------------------------------------------------

class FakeClient:
    instances = []

    def __init__(self, app_id, config=None):
        self.app_id, self.config, self.requests = app_id, config, []
        self.reply = decision("ok", "catalog")
        FakeClient.instances.append(self)

    async def evaluate(self, purpose_id, state, questions, timeout_s=12.0):
        self.requests.append((purpose_id, state, questions, timeout_s))
        return self.reply


def test_gate_is_disabled_by_switch_invalid_config_or_missing_client(tmp_path):
    assert decision_client.create_catalog_post_gate(tmp_path, environ={"EVENT_AUTOPIN_DECISION_GATE": "off"}, client_factory=FakeClient) is None
    assert decision_client.create_catalog_post_gate(tmp_path, environ={}) is None  # vendor 無し
    (tmp_path / "decision.config.json").write_text("{broken", encoding="utf-8")
    assert decision_client.create_catalog_post_gate(tmp_path, environ={}, client_factory=FakeClient) is None
    (tmp_path / "decision.config.json").write_text('{"enabled": false}', encoding="utf-8")
    assert decision_client.create_catalog_post_gate(tmp_path, environ={}, client_factory=FakeClient) is None
    (tmp_path / "decision.config.json").write_text("[]", encoding="utf-8")
    assert decision_client.create_catalog_post_gate(tmp_path, environ={}, client_factory=FakeClient) is None


def test_gate_sends_only_public_text_time_and_event_through_registered_purpose(tmp_path):
    FakeClient.instances.clear()
    (tmp_path / "decision.config.json").write_text(json.dumps(
        {"image_only_limit": 3, "allow_local_negative": True, "decision": {"external_allowed": True}}), encoding="utf-8")
    gate = decision_client.create_catalog_post_gate(tmp_path, environ={}, client_factory=FakeClient)
    assert isinstance(gate, CatalogPostGate) and gate.image_only_limit == 3 and gate.allow_local_negative
    client = FakeClient.instances[0]
    assert client.app_id == "event-autopin"
    assert client.config == {"external_allowed": True, "torchcast": {"autostart": False}}
    selection = select(gate, [tweet(1, "新刊のお知らせです")], event_name="テスト祭", event_date="2026-12-31")
    assert [t.id for t in selection.pool] == [1]
    purpose, state, questions, timeout = client.requests[0]
    assert purpose == "catalog_post_candidate" and timeout == 12.0
    assert state == {"text": "新刊のお知らせです", "posted_at": BASE.isoformat(),
                     "event_name": "テスト祭", "event_date": "2026-12-31"}
    assert list(questions) == ["post_kind"] and questions["post_kind"] is QUESTION


def test_default_config_never_autostarts_torchcast_but_can_be_overridden(tmp_path):
    FakeClient.instances.clear()
    decision_client.create_catalog_post_gate(tmp_path, environ={}, client_factory=FakeClient)
    assert FakeClient.instances[0].config == {"torchcast": {"autostart": False}}
    (tmp_path / "decision.config.json").write_text(json.dumps(
        {"decision": {"torchcast": {"autostart": True, "startup_timeout_s": 5}, "openai": {"enabled": False}}}), encoding="utf-8")
    decision_client.create_catalog_post_gate(tmp_path, environ={}, client_factory=FakeClient)
    assert FakeClient.instances[1].config == {"torchcast": {"autostart": True, "startup_timeout_s": 5},
                                              "openai": {"enabled": False}}


def test_client_failure_status_reaches_the_gate_as_unknown(tmp_path):
    FakeClient.instances.clear()
    gate = decision_client.create_catalog_post_gate(tmp_path, environ={}, client_factory=FakeClient)
    FakeClient.instances[0].reply = decision("quota", reason="free_quota_exhausted")
    selection = select(gate, [tweet(1, "新刊のお知らせです", keyword=True)])
    assert [t.id for t in selection.pool] == [1] and selection.counts["unknown"] == 1


PROJECT_ROOT = Path(__file__).resolve().parents[2]
ALL_ROUTES_OFF = {"gateway": {"enabled": False}, "jev": {"enabled": False}, "openai": {"enabled": False},
                  "gemini": {"enabled": False}, "torchcast": {"enabled": False, "autostart": False}}
# 同梱クライアントを含まない配布形態（公開同期先など）では、実クライアントの試験だけを省く。
requires_vendored_client = pytest.mark.skipif(
    not (PROJECT_ROOT / "vendor" / "aoitalk_decision" / "__init__.py").is_file(),
    reason="vendor/aoitalk_decision が同梱されていない配布形態",
)


@requires_vendored_client
def test_vendored_decision_client_matches_0_2_0_distribution_manifest():
    """同梱クライアントが41の0.2.0配布物と同一（VERSION・MANIFEST・全23ファイル）であること。"""
    vendor = PROJECT_ROOT / "vendor" / "aoitalk_decision"
    assert (vendor / "VERSION").read_text(encoding="utf-8").strip() == "0.2.0"
    # checkout の改行（core.autocrlf）を吸収し、配布物と同じ LF で照合する。
    manifest_bytes = (vendor / "MANIFEST.sha256").read_bytes().replace(b"\r\n", b"\n")
    # published.json (aoitalk_decision 0.2.0) の manifest_sha256 と一致する固定値。
    assert hashlib.sha256(manifest_bytes).hexdigest() == \
        "d44ac716f1f9e9a3d78979f5a62865115885f6de7e114ff7ed2c2862f7e11cc5"
    entries = {}
    for line in manifest_bytes.decode("utf-8").splitlines():
        if line.strip():
            digest, rel = line.split(None, 1)
            entries[rel.strip()] = digest.lower()
    assert len(entries) == 23
    files = {
        path.relative_to(vendor).as_posix()
        for path in vendor.rglob("*")
        if path.is_file() and path.name != "MANIFEST.sha256" and "__pycache__" not in path.parts
    }
    assert files == set(entries)
    for rel, digest in entries.items():
        data = (vendor / rel).read_bytes().replace(b"\r\n", b"\n")
        assert hashlib.sha256(data).hexdigest() == digest, rel


@requires_vendored_client
def test_real_vendored_client_loads_and_constructs_without_touching_disk(tmp_path, monkeypatch):
    monkeypatch.setenv("AOITALK_DECISION_STATE_DIR", str(tmp_path / "state"))
    monkeypatch.setenv("AOITALK_DECISION_STANDALONE_ONLY", "1")
    gate = decision_client.create_catalog_post_gate(PROJECT_ROOT, environ={})
    assert isinstance(gate, CatalogPostGate)
    assert not (tmp_path / "state").exists()  # 構築は副作用なし（ファイルは最初の呼び出し時）


@requires_vendored_client
def test_real_client_with_every_route_unavailable_is_an_outage_not_a_negative(tmp_path, monkeypatch):
    monkeypatch.setenv("AOITALK_DECISION_STATE_DIR", str(tmp_path / "state"))
    monkeypatch.setenv("AOITALK_DECISION_STANDALONE_ONLY", "1")
    (tmp_path / "decision.config.json").write_text(json.dumps({"decision": ALL_ROUTES_OFF}), encoding="utf-8")
    client_class = decision_client._import_client_class(PROJECT_ROOT)
    gate = decision_client.create_catalog_post_gate(tmp_path, environ={}, client_factory=client_class)
    selection = select(gate, [tweet(1, "新刊のお知らせです", keyword=True), tweet(2, "景色の写真です", photos=1),
                              tweet(3, "ただの雑談の投稿です")])
    assert [t.id for t in selection.pool] == [1]  # 従来のキーワード判定のまま。除外はしない
    assert [t.id for t in selection.image_only((), 5)] == [2]
    assert selection.counts["unknown"] == 3 and selection.counts["dropped_negative"] == 0
    log_text = "".join(path.read_text(encoding="utf-8") for path in (tmp_path / "state" / "logs").glob("*.jsonl"))
    assert "event-autopin" in log_text and "unavailable" in log_text
    assert "新刊のお知らせ" not in log_text and "景色" not in log_text  # 本文は秘匿ログへ書かれない


def test_client_constructor_error_disables_gate_without_raising(tmp_path):
    def broken(**_):
        raise RuntimeError("SECRET")

    assert decision_client.create_catalog_post_gate(tmp_path, environ={}, client_factory=broken) is None
