"""Xで投稿を検索するUTCの暦日範囲。"""

from dataclasses import dataclass
from datetime import date, datetime, time, timedelta, timezone


MAX_TWITTER_SEARCH_DAYS = 3650


@dataclass(frozen=True)
class TwitterSearchWindow:
    start: datetime
    end_exclusive: datetime

    def contains(self, timestamp: datetime) -> bool:
        return self.start <= timestamp < self.end_exclusive

    def is_future(self, now: datetime | None = None) -> bool:
        if now is None:
            now = datetime.now(timezone.utc)
        elif now.tzinfo is not None:
            now = now.astimezone(timezone.utc)
        return self.start.date() > now.date()

    def as_metadata(self) -> dict[str, str]:
        return {
            "start_utc": self.start.isoformat(),
            "end_exclusive_utc": self.end_exclusive.isoformat(),
            "timezone": "UTC",
        }


def build_twitter_search_window(
    event_date: date, days_before: int, days_after: int
) -> TwitterSearchWindow:
    """入力の開催日を暦日として扱い、最終日の全時刻を含める。"""
    day = event_date.date() if isinstance(event_date, datetime) else event_date
    first_day = day - timedelta(days=days_before)
    next_day = day + timedelta(days=days_after + 1)
    return TwitterSearchWindow(
        start=datetime.combine(first_day, time.min, tzinfo=timezone.utc),
        end_exclusive=datetime.combine(next_day, time.min, tzinfo=timezone.utc),
    )
