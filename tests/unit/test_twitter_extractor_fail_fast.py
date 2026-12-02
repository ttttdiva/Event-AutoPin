import asyncio
from datetime import datetime, timezone
from pathlib import Path
from types import SimpleNamespace

import pytest

import src.utils.twitter_extractor as twitter_extractor_module
from src.utils.llm_client import LLMClient
from src.utils.twitter_extractor import CatalogTweetResult, TWITTER_POST_COUNT_FIELDS, TwitterExtractor


class FailingUserLookupApi:
    def __init__(self, exc):
        self.exc = exc
        self.calls = 0

    async def user_by_login(self, _username):
        self.calls += 1
        raise self.exc


def make_extractor(api_instances):
    extractor = object.__new__(TwitterExtractor)
    extractor._initialized = True
    extractor.api_instances = api_instances
    extractor.current_account_index = 0
    extractor._twscrape_unavailable_reason = None
    return extractor


def test_extract_catalog_tweets_stops_after_twscrape_index_error():
    apis = [FailingUserLookupApi(IndexError("list index out of range")) for _ in range(3)]
    extractor = make_extractor(apis)

    result = asyncio.run(
        extractor.extract_catalog_tweets(
            username="broken_user",
            event_date=datetime(2026, 7, 4),
            event_name="event",
        )
    )

    assert isinstance(result, CatalogTweetResult)
    assert result == []
    assert [api.calls for api in apis] == [1, 1, 1]
    assert "IndexError" in extractor._twscrape_unavailable_reason


def test_extract_catalog_tweets_circuits_after_no_account_error():
    api = FailingUserLookupApi(
        Exception('No account available for queue "UserByScreenName"')
    )
    extractor = make_extractor([api])

    first = asyncio.run(
        extractor.extract_catalog_tweets(
            username="locked_user",
            event_date=datetime(2026, 7, 4),
            event_name="event",
        )
    )
    first_stats = dict(extractor._last_fetch_stats)
    second = asyncio.run(
        extractor.extract_catalog_tweets(
            username="skipped_user",
            event_date=datetime(2026, 7, 4),
            event_name="event",
        )
    )

    assert first == []
    assert second == []
    assert api.calls == 1
    assert extractor._twscrape_unavailable_reason == (
        "queue unavailable for UserByScreenName"
    )
    assert first_stats["failure_stage"] == "user_lookup"
    assert first_stats["failure_queue"] == "UserByScreenName"


def test_timeline_queue_exhaustion_is_classified_without_exception_text():
    secret_marker = "credential-canary-must-not-be-recorded"
    no_account = twitter_extractor_module.NoAccountError(
        f'No account available for queue "UserTweets"; token={secret_marker}'
    )

    class TimelineQueueExhaustedApi:
        async def user_by_login(self, _username):
            return SimpleNamespace(id=123)

        async def user_tweets(self, _user_id, limit=-1):
            raise no_account
            yield  # Make this an async generator, as twscrape's method is.

    extractor = make_extractor([TimelineQueueExhaustedApi()])

    result = asyncio.run(
        extractor.extract_catalog_tweets(
            username="sample_profile",
            event_date=datetime(2026, 7, 4),
            event_name="sample event",
        )
    )

    assert isinstance(result, CatalogTweetResult)
    assert result == []
    assert extractor._last_fetch_stats == {
        **dict.fromkeys(TWITTER_POST_COUNT_FIELDS, 0),
        "outcome": "queue_unavailable",
        "reason": "no eligible account in request queue",
        "user_lookup_success_count": 1,
        "tweet_fetch_success_count": 0,
        "catalog_tweet_count": 0,
        "failure_stage": "timeline_fetch",
        "failure_queue": "UserTweets",
        "failure_code": "NO_ACCOUNT_AVAILABLE",
        "exception_type": "NoAccountError",
        "failed_request_dispatched": False,
        "response_status_code": None,
        "partial_tweet_count": 0,
        "search_window": {
            "start_utc": "2026-06-04T00:00:00+00:00",
            "end_exclusive_utc": "2026-07-12T00:00:00+00:00",
            "timezone": "UTC",
        },
    }
    assert extractor._twscrape_unavailable_reason == (
        "queue unavailable for UserTweets"
    )
    assert secret_marker not in repr(extractor._last_fetch_stats)
    assert secret_marker not in extractor._twscrape_unavailable_reason


@pytest.mark.parametrize(("response", "outcome", "detected"), [
    ('{"catalog_indices":[0],"absence_indices":[],"best_index":0}', "catalog_found", 1),
    ('{"catalog_indices":[],"absence_indices":[],"best_index":null}', "no_catalog_found", 0),
    ('{"catalog_indices":[99],"absence_indices":[]}', "ai_filter_failed", 0),
    ('{}', "ai_filter_failed", 0),
    ('不正な応答', "ai_filter_failed", 0),
])
def test_extract_counts_each_stage_and_does_not_mark_failed_ai_posts_checked(response, outcome, detected):
    account = SimpleNamespace(id=1, username="fixture_circle")

    def post(id_, day, hour=0, *, keyword=False, retweet=False):
        return SimpleNamespace(
            id=id_, date=datetime(2025, 7, day, hour, tzinfo=timezone.utc), user=account,
            rawContent="合成投稿", media=None, keyword=keyword,
            retweetedTweet=object() if retweet else None,
        )

    posts = [
        post(10, 5), post(11, 4, 23, keyword=True), post(11, 4, 23, keyword=True),
        post(12, 4), post(13, 4, retweet=True), post(14, 3),
    ]

    class Timeline:
        async def user_by_login(self, _name):
            return account

        async def user_tweets(self, _id, limit):
            assert limit == 10
            for tweet in posts:
                yield tweet

    extractor = make_extractor([Timeline()])
    extractor.effective_additional_prompt = ""
    extractor._is_catalog_tweet = lambda tweet: tweet.keyword
    extractor._is_absence_tweet = lambda _tweet: False
    llm = object.__new__(LLMClient)
    llm.logger = twitter_extractor_module.logger
    calls = []

    def respond(prompt, **_options):
        calls.append(prompt)
        return response

    llm.extract_data = respond
    extractor.llm_client = llm
    result = asyncio.run(extractor.extract_catalog_tweets(
        "fixture_circle", datetime(2025, 7, 4), days_before=0, days_after=0, event_name="fixture event",
    ))
    stats = result.fetch_stats
    assert stats["outcome"] == outcome
    assert {key: stats[key] for key in TWITTER_POST_COUNT_FIELDS} == {
        "raw_timeline_post_count": 6, "in_period_post_count": 4, "original_post_count": 2,
        "keyword_candidate_count": 1, "ai_checked_post_count": 1, "ai_filter_call_count": 1,
        "catalog_detected_count": detected,
    }
    assert len(calls) == 1
    assert result.checked_tweet_ids == ([] if outcome == "ai_filter_failed" else [11, 12])
    assert len(result) == detected


@pytest.mark.parametrize(("day", "outcome"), [(3, "empty_period"), (4, "no_keyword_candidates")])
def test_extraction_with_no_ai_call_records_why(day, outcome):
    account = SimpleNamespace(id=1)

    class Timeline:
        async def user_by_login(self, _name):
            return account

        async def user_tweets(self, _id, limit):
            yield SimpleNamespace(
                id=1, date=datetime(2025, 7, day, 12, tzinfo=timezone.utc), user=account,
                rawContent="合成投稿", retweetedTweet=None,
            )

    extractor = make_extractor([Timeline()])
    extractor._is_catalog_tweet = extractor._is_absence_tweet = lambda _tweet: False
    result = asyncio.run(extractor.extract_catalog_tweets(
        "fixture_circle", datetime(2025, 7, 4), days_before=0, days_after=0, event_name="fixture event",
    ))
    assert result.fetch_stats["outcome"] == outcome
    assert result.fetch_stats["raw_timeline_post_count"] == 1
    assert result.fetch_stats["ai_filter_call_count"] == 0


def test_rate_limit_during_timeline_preserves_received_post_counts():
    class RateLimit(Exception):
        response = SimpleNamespace(status_code=429)

    class Timeline:
        async def user_by_login(self, _name):
            return SimpleNamespace(id=1)

        async def user_tweets(self, _id, limit):
            yield SimpleNamespace(date=datetime(2025, 7, 4, 12, tzinfo=timezone.utc))
            raise RateLimit("外部サービスの取得制限")

    result = asyncio.run(make_extractor([Timeline()]).extract_catalog_tweets(
        "fixture_circle", datetime(2025, 7, 4), days_before=0, days_after=0,
    ))
    assert result.fetch_stats["outcome"] == "rate_limited"
    assert result.fetch_stats["failure_stage"] == "timeline_fetch"
    assert result.fetch_stats["raw_timeline_post_count"] == 1
    assert result.fetch_stats["in_period_post_count"] == 1
    assert result.fetch_stats["ai_filter_call_count"] == 0
    assert result.checked_tweet_ids == []


def test_create_api_instance_requests_no_account_exception(monkeypatch):
    calls = []

    class FakeApi:
        def __init__(self, pool=None, **kwargs):
            calls.append((pool, kwargs))

    monkeypatch.setattr(twitter_extractor_module, "API", FakeApi)
    extractor = object.__new__(TwitterExtractor)

    api = extractor._create_api_instance()

    assert isinstance(api, FakeApi)
    expected_db = str(
        Path(twitter_extractor_module.__file__).resolve().parents[2] / "accounts.db"
    )
    assert calls == [(expected_db, {"raise_when_no_account": True})]


def test_create_api_instance_keeps_project_pool_when_cwd_is_temporary(monkeypatch, tmp_path):
    calls = []

    class FakeApi:
        def __init__(self, pool=None, **kwargs):
            calls.append((pool, kwargs))

    monkeypatch.setattr(twitter_extractor_module, "API", FakeApi)
    monkeypatch.chdir(tmp_path)
    extractor = object.__new__(TwitterExtractor)

    extractor._create_api_instance()

    expected_db = str(
        Path(twitter_extractor_module.__file__).resolve().parents[2] / "accounts.db"
    )
    assert Path(expected_db).is_absolute()
    assert Path(expected_db).parent != tmp_path
    assert calls == [(expected_db, {"raise_when_no_account": True})]


def test_timeline_scan_continues_past_isolated_old_tweet():
    """固定ポストやRTの塊で日付順が崩れても、後ろの期間内ポストまで読み進める。"""
    def tweet(day, month=10):
        return SimpleNamespace(
            id=day, date=datetime(2026, month, day, tzinfo=timezone.utc), rawContent="", retweetedTweet=None,
            media=None, quotedTweet=None, inReplyToTweetId=None, url="",
        )

    order = [tweet(18, 5), tweet(3), tweet(3), tweet(18, 5), tweet(29), tweet(29)]

    class UnorderedTimelineApi:
        consumed = 0

        async def user_by_login(self, _username):
            return SimpleNamespace(id=1)

        async def user_tweets(self, _user_id, limit=-1):
            for t in order:
                UnorderedTimelineApi.consumed += 1
                yield t

    extractor = make_extractor([UnorderedTimelineApi()])
    try:
        asyncio.run(
            extractor.extract_catalog_tweets(
                username="sample_profile",
                event_date=datetime(2026, 11, 1),
                event_name="sample event",
            )
        )
    except Exception:
        pass  # 後段の判定が未設定でも、タイムラインを最後まで読んだかだけを確認する。

    assert UnorderedTimelineApi.consumed == len(order)


def test_follower_observation_reuses_normal_lookup_without_extra_requests():
    class Api:
        def __init__(self, count):
            self.count = count
            self.lookups = 0
            self.timelines = 0

        async def user_by_login(self, _username):
            self.lookups += 1
            return SimpleNamespace(id=123, followersCount=self.count)

        async def user_tweets(self, _user_id, limit=-1):
            self.timelines += 1
            if False:
                yield None

    for count in (0, 1234, -1, True, "42", None):
        api = Api(count)
        result = asyncio.run(make_extractor([api]).extract_catalog_tweets(
            username="sample", event_date=datetime(2026, 7, 4), event_name="event"
        ))
        assert (api.lookups, api.timelines) == (1, 1)
        if type(count) is int and count >= 0:
            assert result.fetch_stats["follower_count"] == count
            assert result.fetch_stats["follower_source"] == "twscrape_user_by_login"
            assert datetime.fromisoformat(result.fetch_stats["follower_observed_at"]).utcoffset().total_seconds() == 0
        else:
            assert "follower_count" not in result.fetch_stats


def test_processor_carries_lookup_observation_when_timeline_unresolved():
    from src.models import Circle
    from src.processors.twitter_post_processor import TwitterPostProcessor

    async def extract_catalog_tweets(**_kwargs):
        return CatalogTweetResult(fetch_stats={
            "outcome": "timeline_unresolved", "follower_count": 0,
            "follower_observed_at": "2026-01-01T00:00:00+00:00",
            "follower_source": "twscrape_user_by_login",
        })

    processor = object.__new__(TwitterPostProcessor)
    processor.config = SimpleNamespace(days_before_event=30, days_after_event=7)
    processor.twitter_extractor = SimpleNamespace(extract_catalog_tweets=extract_catalog_tweets)
    circle = asyncio.run(processor._process_with_twscrape(
        Circle(name="A"), "sample", datetime(2026, 7, 4), "event"
    ))
    assert circle.follower_count == 0
    assert circle.to_dict()["follower_source"] == "twscrape_user_by_login"
