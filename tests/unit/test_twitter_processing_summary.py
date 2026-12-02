import asyncio
from datetime import datetime, timedelta, timezone
from types import SimpleNamespace

from src.models import Circle, Event
from src.processors.twitter_post_processor import TwitterPostProcessor


class FakeProgress:
    def start_task(self, *_args):
        pass

    def end_task(self):
        pass

    def update_progress(self, *_args):
        pass


def test_twscrape_failure_is_exposed_in_run_summary():
    processor = object.__new__(TwitterPostProcessor)
    processor.config = SimpleNamespace(
        enabled=True,
        debug_limit=None,
        event_date="2026-07-12",
        additional_prompt="",
    )
    processor.grok_client = None
    processor.progress = FakeProgress()
    processor.twitter_extractor = SimpleNamespace(_twscrape_unavailable_reason=None)
    processor._print_summary = lambda _circles: None
    calls = []

    async def fail_first(circle, *_args):
        calls.append(circle.name)
        processor.twitter_extractor._twscrape_unavailable_reason = (
            "IndexError: list index out of range"
        )
        return circle

    processor._process_single_circle = fail_first
    circles = [
        Circle(name="A", twitter_url="https://twitter.com/example_a"),
        Circle(name="B", twitter_url="https://x.com/example_b"),
    ]

    asyncio.run(
        processor.process_circles(
            circles,
            Event(name="イベント", url="https://example.com", date=None),
        )
    )

    assert calls == ["A"]
    assert processor.last_run_summary["status"] == "failed"
    assert processor.last_run_summary["target_count"] == 2
    assert processor.last_run_summary["processed_count"] == 0
    assert processor.last_run_summary["failed_count"] == 2
    assert processor.last_run_summary["reason"] == (
        "twscrape: IndexError: list index out of range"
    )


def test_unexpected_processing_exception_is_exposed_in_run_summary():
    processor = object.__new__(TwitterPostProcessor)
    processor.config = SimpleNamespace(
        enabled=True,
        debug_limit=None,
        event_date="2026-07-12",
        additional_prompt="",
    )
    processor.grok_client = None
    processor.progress = FakeProgress()
    processor.twitter_extractor = SimpleNamespace(_twscrape_unavailable_reason=None)
    processor._print_summary = lambda _circles: None

    async def raise_error(*_args):
        raise RuntimeError("network failure")

    processor._process_single_circle = raise_error
    circles = [Circle(name="A", twitter_url="https://x.com/example_a")]

    asyncio.run(
        processor.process_circles(
            circles,
            Event(name="イベント", url="https://example.com", date=None),
        )
    )

    assert processor.last_run_summary["status"] == "failed"
    assert processor.last_run_summary["failed_count"] == 1
    assert processor.last_run_summary["reason"] == "RuntimeError: network failure"


def test_fetch_success_counters_are_aggregated_per_target():
    processor = object.__new__(TwitterPostProcessor)
    processor.config = SimpleNamespace(
        enabled=True,
        debug_limit=None,
        event_date="2026-09-13",
        additional_prompt="",
    )
    processor.grok_client = None
    processor.progress = FakeProgress()
    processor.twitter_extractor = SimpleNamespace(
        _twscrape_unavailable_reason=None,
        _last_fetch_stats={},
    )
    processor._print_summary = lambda _circles: None

    async def process_one(circle, *_args):
        processor.twitter_extractor._last_fetch_stats = {
            "outcome": (
                "catalog_found"
                if circle.name == "A"
                else "no_catalog_found"
            ),
            "reason": None,
            "user_lookup_success_count": 1,
            "tweet_fetch_success_count": 1,
        }
        return circle

    processor._process_single_circle = process_one

    circles = [
        Circle(name="A", twitter_url="https://x.com/example_a"),
        Circle(name="B", twitter_url="https://x.com/example_b"),
    ]

    asyncio.run(
        processor.process_circles(
            circles,
            Event(
                name="イベント",
                url="https://example.com",
                date=None,
            ),
        )
    )

    summary = processor.last_run_summary

    assert summary["status"] == "ok"
    assert summary["target_count"] == 2
    assert summary["attempted_count"] == 2
    assert summary["processed_count"] == 2
    assert summary["user_lookup_success_count"] == 2
    assert summary["tweet_fetch_success_count"] == 2
    assert summary["catalog_found_count"] == 1
    assert summary["no_catalog_found_count"] == 1
    outcomes = summary["target_outcomes"]
    assert [item["fetch_outcome"] for item in outcomes] == [
        "catalog_found",
        "no_catalog_found",
    ]
    assert [item["processing_status"] for item in outcomes] == [
        "processed",
        "processed",
    ]
    assert all(len(item["circle_identity_sha256"]) == 64 for item in outcomes)
    assert all("circle_name" not in item and "twitter_url" not in item for item in outcomes)


def test_fetch_success_counters_preserve_partial_stage_success():
    processor = object.__new__(TwitterPostProcessor)
    processor.config = SimpleNamespace(
        enabled=True,
        debug_limit=None,
        event_date="2026-09-13",
        additional_prompt="",
    )
    processor.grok_client = None
    processor.progress = FakeProgress()
    processor.twitter_extractor = SimpleNamespace(
        _twscrape_unavailable_reason=None,
        _last_fetch_stats={},
    )
    processor._print_summary = lambda _circles: None

    async def unresolved(circle, *_args):
        processor.twitter_extractor._last_fetch_stats = {
            "outcome": "timeline_unresolved",
            "reason": "user_tweets yielded no parsed tweets",
            "user_lookup_success_count": 1,
            "tweet_fetch_success_count": 0,
        }
        return circle

    processor._process_single_circle = unresolved

    circles = [
        Circle(name="A", twitter_url="https://x.com/example_a")
    ]

    asyncio.run(
        processor.process_circles(
            circles,
            Event(
                name="イベント",
                url="https://example.com",
                date=None,
            ),
        )
    )

    summary = processor.last_run_summary

    assert summary["user_lookup_success_count"] == 1
    assert summary["tweet_fetch_success_count"] == 0
    assert summary["timeline_unresolved_count"] == 1
    assert summary["failed_count"] == 1
    assert summary["status"] == "failed"


def test_queue_unavailable_is_separate_from_transport_failure():
    processor = object.__new__(TwitterPostProcessor)
    processor.config = SimpleNamespace(
        enabled=True,
        debug_limit=None,
        event_date="2026-09-13",
        additional_prompt="",
    )
    processor.grok_client = None
    processor.progress = FakeProgress()
    processor.twitter_extractor = SimpleNamespace(
        _twscrape_unavailable_reason="queue unavailable for UserTweets",
        _last_fetch_stats={},
    )
    processor._print_summary = lambda _circles: None

    async def queue_exhausted(circle, *_args):
        processor.twitter_extractor._last_fetch_stats = {
            "outcome": "queue_unavailable",
            "reason": "no eligible account in request queue",
            "user_lookup_success_count": 1,
            "tweet_fetch_success_count": 0,
            "failure_stage": "timeline_fetch",
            "failure_queue": "UserTweets",
            "failure_code": "NO_ACCOUNT_AVAILABLE",
            "exception_type": "NoAccountError",
            "failed_request_dispatched": False,
            "response_status_code": None,
            "partial_tweet_count": 0,
        }
        return circle

    processor._process_single_circle = queue_exhausted
    circles = [Circle(name="A", twitter_url="https://x.com/example_a")]

    asyncio.run(
        processor.process_circles(
            circles,
            Event(name="イベント", url="https://example.com", date=None),
        )
    )

    summary = processor.last_run_summary
    assert summary["status"] == "failed"
    assert summary["queue_unavailable_count"] == 1
    assert summary["transport_failure_count"] == 0
    assert summary["timeline_unresolved_count"] == 0
    assert summary["queue_failure_details"] == [
        {
            "target_number": 1,
            "stage": "timeline_fetch",
            "queue": "UserTweets",
            "code": "NO_ACCOUNT_AVAILABLE",
            "exception_type": "NoAccountError",
            "failed_request_dispatched": False,
            "response_status_code": None,
            "partial_tweet_count": 0,
        }
    ]


def test_partial_analysis_keeps_successes_and_prior_data_separate():
    processor = object.__new__(TwitterPostProcessor)
    processor.config = SimpleNamespace(
        enabled=True, debug_limit=None, event_date="2025-06-01", additional_prompt="",
        continue_on_error=True, use_grok_rescue=False,
    )
    processor.grok_client = None
    processor.progress = FakeProgress()
    processor.twitter_extractor = SimpleNamespace(_twscrape_unavailable_reason=None)
    processor._print_summary = lambda _circles: None
    completed = []

    async def process_one(circle, *_args):
        assert not processor.twitter_extractor._last_fetch_stats
        processor.twitter_extractor._last_fetch_stats = {
            "outcome": "catalog_found", "ai_filter_call_count": 1, "ai_checked_post_count": 2,
            "catalog_detected_count": 1,
        }
        circle.memo = "新しいメモ"
        circle.items.append({"name": "新しい商品"})
        circle._checked_tweet_ids = [10]
        if circle.name == "B":
            raise ValueError("解析結果が不正です")
        return circle

    processor._process_single_circle = process_one
    circles = [
        Circle(name="対象外"),
        Circle(name="A", twitter_url="https://x.com/fixture_a"),
        Circle(name="B", twitter_url="https://x.com/fixture_b", memo="以前のメモ", items=[{"name": "以前の商品"}]),
    ]
    circles[2]._checked_tweet_ids = [9]
    circles[2]._circle_index = 19
    asyncio.run(processor.process_circles(
        circles, Event(name="合成イベント", url="https://example.invalid"), on_circle_complete=completed.append,
    ))

    summary = processor.last_run_summary
    assert summary["status"] == "partial"
    assert (summary["processed_count"], summary["failed_count"]) == (1, 1)
    assert (summary["catalog_found_count"], summary["catalog_detected_count"]) == (1, 2)
    assert (summary["ai_filter_call_count"], summary["ai_checked_post_count"], summary["analysis_failed_count"]) == (2, 4, 1)
    assert [(row["circle_index"], row["fetch_outcome"]) for row in summary["target_outcomes"]] == [
        (1, "catalog_found"), (19, "analysis_failed"),
    ]
    assert completed == [circles[1]]
    assert circles[1].items == [{"name": "新しい商品"}]
    assert circles[2].items == [{"name": "以前の商品"}]
    assert circles[2].memo == "以前のメモ"
    assert circles[2]._checked_tweet_ids == [9]


def test_future_only_search_skips_all_sources_with_existing_zero_offsets():
    processor = object.__new__(TwitterPostProcessor)
    tomorrow = (datetime.now(timezone.utc) + timedelta(days=1)).date()
    processor.config = SimpleNamespace(
        enabled=True, debug_limit=None, event_date=tomorrow.isoformat(), additional_prompt="",
        days_before_event=0, days_after_event=0,
    )
    processor.grok_client = None
    processor.progress = FakeProgress()

    async def no_network(*_args):
        raise AssertionError("未来だけの期間は取得しない")

    processor._process_single_circle = no_network
    circle = Circle(name="A", twitter_url="https://x.com/fixture_a")
    asyncio.run(processor.process_circles(
        [circle], Event(name="合成イベント", url="https://example.invalid"), on_event_monitor_commit=no_network,
    ))
    summary = processor.last_run_summary
    assert summary["status"] == "skipped"
    assert summary["attempted_count"] == summary["ai_filter_call_count"] == 0
    assert summary["target_outcomes"][0]["fetch_outcome"] == "future_period"
    assert summary["search_window"]["start_utc"].startswith(tomorrow.isoformat())
    assert summary["search_window"]["end_exclusive_utc"].startswith((tomorrow + timedelta(days=1)).isoformat())


def test_grok_search_keeps_internal_counts_unknown_and_records_fallback():
    processor = object.__new__(TwitterPostProcessor)
    processor.config = SimpleNamespace(
        enabled=True, debug_limit=None, event_date="2025-06-01", additional_prompt="",
        days_before_event=30, days_after_event=7, rate_limit_seconds=0, use_grok_rescue=False,
    )
    processor.effective_additional_prompt = ""
    processor.progress = FakeProgress()
    processor.twitter_extractor = SimpleNamespace(_twscrape_unavailable_reason=None)
    processor._print_summary = lambda _circles: None

    async def search(*, username, **_kwargs):
        return {
            "fixture_a": {"found": True, "is_preview": True},
            "fixture_b": {"found": False},
            "fixture_c": {"error": "合成エラー"},
        }[username]

    async def timeline_fallback(circle, *_args):
        processor.twitter_extractor._last_fetch_stats = {"outcome": "no_keyword_candidates"}
        return circle

    processor.grok_client = SimpleNamespace(search_catalog_tweet=search)
    processor._process_with_twscrape = timeline_fallback
    circles = [Circle(name=key, twitter_url=f"https://x.com/{key}") for key in ("fixture_a", "fixture_b", "fixture_c")]
    asyncio.run(processor.process_circles(circles, Event(name="合成イベント", url="https://example.invalid")))

    summary = processor.last_run_summary
    assert summary["grok_search_call_count"] == 3
    assert summary["grok_search_failed_count"] == 1
    assert summary["raw_timeline_post_count"] == summary["ai_checked_post_count"] == 0
    assert summary["catalog_detected_count"] == 1
    assert [row["fetch_outcome"] for row in summary["target_outcomes"]] == [
        "catalog_found", "no_catalog_found", "no_keyword_candidates",
    ]
    assert [row["grok_search_failed_count"] for row in summary["target_outcomes"]] == [0, 0, 1]


def test_grok_build_rescue_counts_shared_batch_once_and_adopted_post_analysis(monkeypatch):
    from src.utils import grok_build_x_search
    from src.utils.grok_build_x_search import GrokBuildXSearch

    monkeypatch.delenv(grok_build_x_search.DISABLE_ENV, raising=False)
    processor = object.__new__(TwitterPostProcessor)
    processor.config = SimpleNamespace(
        enabled=True, debug_limit=None, event_date="2025-06-01", additional_prompt="", use_grok_rescue=True,
    )
    processor.grok_client = None
    processor.progress = FakeProgress()
    processor.twitter_extractor = SimpleNamespace(_twscrape_unavailable_reason=None)
    processor._print_summary = lambda _circles: None
    processor.x_account_status = {}
    processor.grok_rescue_searcher = GrokBuildXSearch(
        runner=lambda *_args, **_kwargs: (
            "@fixture_a | 存在:あり | お品書き:https://x.com/fixture_a/status/42 | 合成おしながき\n"
            "@fixture_b | 存在:なし | お品書き:未発見 | 合成アカウント", "fixture-grok",
        ),
        availability=lambda: (True, ""),
    )

    async def timeline(circle, *_args):
        processor.twitter_extractor._last_fetch_stats = {"outcome": "timeline_unresolved"}
        return circle

    async def direct(circle, *_args, **_kwargs):
        circle.catalog_status = "confirmed"
        circle.items = [{"name": "品目", "catalog_evidence": {"model": "fixture-model"}}]
        processor._last_direct_catalog_stats = {
            "ai_checked_post_count": 1, "ai_filter_call_count": 1, "catalog_detected_count": 1,
        }
        return True

    processor._process_single_circle = timeline
    processor.process_circle_from_post_url = direct
    circles = [Circle(name=key, twitter_url=f"https://x.com/{key}") for key in ("fixture_a", "fixture_b")]
    asyncio.run(processor.process_circles(circles, Event(name="合成イベント", url="https://example.invalid")))

    summary = processor.last_run_summary
    assert summary["grok_search_call_count"] == 1
    assert summary["ai_checked_post_count"] == summary["ai_filter_call_count"] == summary["catalog_detected_count"] == 1
    first, second = summary["target_outcomes"]
    assert first["fetch_outcome"] == "catalog_found" and first["ai_filter_call_count"] == 1
    assert second["fetch_outcome"] == "account_not_found" and second["ai_filter_call_count"] == 0
    assert first["grok_search_call_count"] == second["grok_search_call_count"] == 0


def test_grok_unparseable_answers_do_not_count_as_explicit_not_found():
    from src.utils.grok_search_client import GrokSearchClient

    client = object.__new__(GrokSearchClient)
    for response in ("", "解析できない応答", '```json\n{"status":\n```', '{"status":"unknown"}'):
        assert client._parse_response(response)["error"] == "invalid_search_response"

    no_match = client._parse_response('{"status":"not_found"}')
    assert no_match["found"] is False and "error" not in no_match
    found_by_url = client._parse_response("候補 https://x.com/fixture_a/status/42")
    assert found_by_url["found"] is True and found_by_url["tweet_id"] == "42"
