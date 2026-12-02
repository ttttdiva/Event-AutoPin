import asyncio
import json
import sys
from datetime import date, datetime, timedelta, timezone
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock

import pytest

from src.utils.twitter_search_window import build_twitter_search_window


UTC = timezone.utc


def test_search_window_includes_the_whole_event_day_with_explicit_zero():
    event_date = datetime(2025, 5, 17, 1, tzinfo=timezone(timedelta(hours=9)))
    window = build_twitter_search_window(event_date, 0, 0)

    assert not window.contains(datetime(2025, 5, 16, 23, 59, 59, tzinfo=UTC))
    assert window.contains(datetime(2025, 5, 17, tzinfo=UTC))
    assert window.contains(datetime(2025, 5, 17, 23, 59, 59, 999999, tzinfo=UTC))
    assert not window.contains(datetime(2025, 5, 18, tzinfo=UTC))


def test_search_window_reports_an_exclusive_utc_end_and_distinguishes_future_days():
    window = build_twitter_search_window(date(2025, 5, 17), 2, 3)

    assert window.as_metadata() == {
        "start_utc": "2025-05-15T00:00:00+00:00",
        "end_exclusive_utc": "2025-05-21T00:00:00+00:00",
        "timezone": "UTC",
    }
    jst = timezone(timedelta(hours=9))
    assert window.is_future(datetime(2025, 5, 15, 8, 59, tzinfo=jst))
    assert not window.is_future(datetime(2025, 5, 15, 9, tzinfo=jst))


@pytest.fixture
def extractor_v2(monkeypatch):
    monkeypatch.setitem(sys.modules, "pysqlite3", None)
    from src.utils.twitter_extractor_v2 import TwitterExtractorV2

    extractor = TwitterExtractorV2.__new__(TwitterExtractorV2)
    extractor.initialize = AsyncMock()
    extractor.catalog_keywords = ["お品書き"]
    extractor.absence_keywords = []
    return extractor


def test_v2_extractor_filters_on_both_edges_of_the_search_window(extractor_v2):
    async def user_tweets(_user_id, *, limit):
        assert limit == 100
        for index, timestamp in enumerate(
            (
                datetime(2025, 5, 16, 23, 59, 59, tzinfo=UTC),
                datetime(2025, 5, 17, tzinfo=UTC),
                datetime(2025, 5, 17, 23, 59, 59, tzinfo=UTC),
                datetime(2025, 5, 18, tzinfo=UTC),
            )
        ):
            yield SimpleNamespace(id=index, date=timestamp, rawContent="お品書き", media=None)

    extractor_v2.api = SimpleNamespace(
        user_by_login=AsyncMock(return_value=SimpleNamespace(id=1)),
        user_tweets=user_tweets,
    )
    result = asyncio.run(extractor_v2.extract_catalog_tweets("fixture", datetime(2025, 5, 17), 0, 0))

    assert [tweet["id"] for tweet in result] == [1, 2]


def test_v2_extractor_skips_account_initialization_for_a_future_only_window(extractor_v2, monkeypatch):
    from src.utils import twitter_extractor_v2

    warning = Mock()
    monkeypatch.setattr(twitter_extractor_v2.logger, "warning", warning)
    tomorrow = datetime.now(UTC).date() + timedelta(days=1)

    assert asyncio.run(extractor_v2.extract_catalog_tweets("fixture", tomorrow, 0, 0)) == []
    assert asyncio.run(extractor_v2.process_multiple_circles([{"name": "fixture"}], tomorrow, 0, 0)) == {
        "fixture": [],
    }
    extractor_v2.initialize.assert_not_awaited()
    assert warning.call_count == 2
    assert all(call.args[1]["start_utc"].startswith(tomorrow.isoformat()) for call in warning.call_args_list)


@pytest.mark.parametrize(
    ("flags", "expected"),
    [([], (30, 7)), (["--days-before", "0", "--days-after", "4"], (0, 4))],
)
def test_cli_forwards_default_and_explicit_search_days(monkeypatch, tmp_path, flags, expected):
    from src.commands import extract_twitter_catalogs as cli

    event_path = tmp_path / "event.json"
    event_path.write_text("{}", encoding="utf-8")
    extract = AsyncMock(return_value={})
    monkeypatch.setattr(cli, "TwitterExtractor", lambda: SimpleNamespace(extract_catalogs=extract))
    monkeypatch.setattr(cli, "CatalogUpdater", Mock())
    monkeypatch.setattr(sys, "argv", ["extract_twitter_catalogs", str(event_path), "--event-date", "2025-05-17", *flags])

    assert asyncio.run(cli.main()) == 0
    extract.assert_awaited_once_with(
        event_file=str(event_path), event_date=datetime(2025, 5, 17),
        output_dir="twitter_catalogs", days_before=expected[0], days_after=expected[1],
    )


@pytest.mark.parametrize("value", ["-1", "3651", "1.5", "1_0", "false"])
def test_cli_rejects_invalid_search_days_before_creating_an_extractor(monkeypatch, value):
    from src.commands import extract_twitter_catalogs as cli

    extractor_factory = Mock()
    monkeypatch.setattr(cli, "TwitterExtractor", extractor_factory)
    monkeypatch.setattr(sys, "argv", ["extract_twitter_catalogs", "fixture.json", "--event-date", "2025-05-17", "--days-before", value])

    with pytest.raises(SystemExit) as exc:
        asyncio.run(cli.main())
    assert exc.value.code == 2
    extractor_factory.assert_not_called()


def test_cli_future_only_window_leaves_the_event_unopened(monkeypatch, tmp_path):
    from src.commands import extract_twitter_catalogs as cli

    tomorrow = datetime.now(UTC).date() + timedelta(days=1)
    event_path = tmp_path / "event.json"
    event_path.touch()
    extractor_factory = Mock()
    updater_factory = Mock()
    monkeypatch.setattr(cli, "TwitterExtractor", extractor_factory)
    monkeypatch.setattr(cli, "CatalogUpdater", updater_factory)
    monkeypatch.setattr(sys, "argv", [
        "extract_twitter_catalogs", str(event_path), "--event-date", tomorrow.isoformat(),
        "--days-before", "0", "--days-after", "0",
    ])

    assert asyncio.run(cli.main()) == 2
    extractor_factory.assert_not_called()
    updater_factory.assert_not_called()


def test_catalog_updater_accepts_confirmed_absence_and_protects_earlier_items(tmp_path):
    from src.utils.catalog_updater import CatalogUpdater

    event_path = tmp_path / "event.json"
    items = [{"name": "保存済みの本", "price": 0}]
    event_path.write_text(
        json.dumps({"circles": [{"name": "検証用", "catalog_status": "お品書きあり", "items": items}]}),
        encoding="utf-8",
    )
    updater = CatalogUpdater(str(event_path))

    assert not updater.update_catalog("検証用", {"status": "お品書きなし", "fetch_outcome": "empty_period"})
    assert updater.circles[0]["catalog_status"] == "お品書きあり"
    assert updater.update_catalog("検証用", {"status": "不参加/委託", "fetch_outcome": "absence_found"})
    assert updater.circles[0]["catalog_status"] == "不参加/委託"
    assert updater.circles[0]["items"] == items
