"""短時間のブリッジ呼び出しでは解析用 SDK を読み込まない。"""

from importlib import import_module


_EXPORTS = {
    "setup_logger": "logger",
    "ProgressLogger": "logger",
    "Downloader": "downloader",
    "LLMClient": "llm_client",
    "GrokSearchClient": "grok_search_client",
    "Archiver": "archiver",
    "PatternManager": "pattern_manager",
    "get_cost_tracker": "api_cost_tracker",
    "ApiCostTracker": "api_cost_tracker",
}
__all__ = list(_EXPORTS)


def __getattr__(name: str):
    module = _EXPORTS.get(name)
    if module is None:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    value = getattr(import_module(f".{module}", __name__), name)
    globals()[name] = value
    return value
