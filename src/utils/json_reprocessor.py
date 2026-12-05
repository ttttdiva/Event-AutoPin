#!/usr/bin/env python3
"""
event.json再処理ユーティリティ
既存のevent.jsonを読み込み、おしながきリンクが未記載のサークルを抽出して再処理
"""

import json
import re
from pathlib import Path
from typing import List, Dict, Optional, Any
import logging

from .circle_cut_policy import KIND_DEFAULT_CUT, KIND_SUBSTITUTE, make_origin
from .circle_master import CircleMasterManager
from .atomic_json import atomic_write_json
from .url_validation import normalize_twitter_profile_url
from .reprocess_helpers import (
    REASON_NO_CATALOG,
    REASON_PREVIEW_ONLY,
    append_unique_line,
    catalog_item_identity,
    reason_counts,
    text_value,
    valid_index,
)

TERMINAL_NO_ITEM_CATALOG_STATUSES = {"no_extractable_items"}


class JSONReprocessor:
    """event.json再処理クラス"""

    def __init__(self, json_path: str = "", logger: Optional[logging.Logger] = None, output_dir: str = ""):
        self.json_path = Path(json_path)
        self.logger = logger or logging.getLogger(__name__)
        self.output_dir = Path(output_dir)
        self.circle_master = CircleMasterManager()

    def load_existing_json(self) -> Optional[Dict[str, Any]]:
        """既存のevent.jsonを読み込む"""
        if not self.json_path.exists():
            self.logger.warning(f"event.jsonが見つかりません: {self.json_path}")
            return None
        try:
            with open(self.json_path, 'r', encoding='utf-8') as f:
                data = json.load(f)
            circles = data.get('circles', [])
            self.logger.info(f"既存のevent.jsonを読み込みました: {len(circles)}サークル")
            return data
        except Exception as e:
            self.logger.error(f"event.json読み込みエラー: {e}")
            return None

    def extract_circles_without_catalog(self, data: Dict[str, Any]) -> List[Dict[str, Any]]:
        """おしながきリンクが未記載、またはおしながき予告のみのサークルを抽出"""
        circles = data.get('circles', [])
        result = []

        for idx, circle in enumerate(circles):
            name = circle.get('name', '')
            if not name or circle.get('absence_status'):
                continue

            # memo URLだけでは完了扱いにしない。アイテム本体が必要。
            items = circle.get('items', [])
            has_item_details = any(
                text_value(item.get('type', ''))
                or text_value(item.get('name', ''))
                for item in items
            ) if items else False

            memo = circle.get('memo', '')
            memo_catalog_urls = re.findall(
                r"https?://(?:twitter\.com|x\.com)/[^\s]+/status(?:es)?/\d+",
                memo,
            )

            has_catalog = has_item_details
            catalog_status = circle.get('catalog_status')
            is_needs_recheck = catalog_status == 'needs_recheck'
            is_terminal_no_item = catalog_status in TERMINAL_NO_ITEM_CATALOG_STATUSES

            is_preview = catalog_status == 'preview' or (
                not catalog_status and any(
                    'おしながき予告' in text_value(tag)
                    for tag in circle.get('tags', [])
                )
            )

            needs_reprocess = False
            reason = ''
            if is_needs_recheck:
                needs_reprocess = True
                reason = REASON_NO_CATALOG
            elif is_preview:
                needs_reprocess = True
                reason = REASON_PREVIEW_ONLY
            elif not has_catalog and not is_terminal_no_item:
                needs_reprocess = True
                reason = REASON_NO_CATALOG

            if needs_reprocess:
                twitter_url = circle.get('twitter_url', '')
                if twitter_url or memo_catalog_urls:
                    result.append({
                        'name': name,
                        'space': circle.get('space', ''),
                        'twitter_url': twitter_url,
                        'circle_index': idx,
                        'reason': reason,
                        'catalog_urls': memo_catalog_urls,
                    })

        counts = reason_counts(result)
        no_catalog = counts[REASON_NO_CATALOG]
        preview_only = counts[REASON_PREVIEW_ONLY]
        self.logger.info(
            f"再処理対象サークル: {len(result)}件 "
            f"(未取得: {no_catalog}, 予告のみ: {preview_only})"
        )
        return result

    def update_catalog_links(self, data: Dict[str, Any], update_data: List[Dict]) -> Dict[str, Any]:
        """おしながきリンクを更新"""
        circles = data.get('circles', [])

        for update in update_data:
            idx = update.get('circle_index')
            if valid_index(idx, len(circles)):
                circle = circles[idx]
                previous_status = circle.get('catalog_status')
                new_status = update.get('catalog_status')

                count = update.get('follower_count')
                account = normalize_twitter_profile_url(circle.get('twitter_url'))
                update_account = normalize_twitter_profile_url(update.get('twitter_url'))
                if (isinstance(count, int) and not isinstance(count, bool) and count >= 0
                        and account and update_account and account.lower() == update_account.lower()):
                    for key in ('follower_count', 'follower_observed_at', 'follower_source'):
                        circle[key] = update.get(key)

                if update.get('catalog_url'):
                    # memoにお品書きURL追加
                    circle['memo'] = append_unique_line(
                        circle.get('memo', ''),
                        update['catalog_url'],
                    )

                for line in update.get('catalog_memo_lines', []):
                    circle['memo'] = append_unique_line(circle.get('memo', ''), line)

                images = update.get('catalog_images')
                if images is None:
                    images = [{'path': update['catalog_image'], 'source': 'twitter'}] if update.get('catalog_image') else []
                for img_entry in images:
                    existing_images = circle.setdefault('item_images', [])
                    if not any(
                        image.get('path') == img_entry['path']
                        and image.get('source') == img_entry['source']
                        for image in existing_images
                        if isinstance(image, dict)
                    ):
                        existing_images.append(img_entry)

                if update.get('items'):
                    if 'needs_recheck' in (new_status, previous_status):
                        items = circle.setdefault('items', [])
                        known = {catalog_item_identity(item) for item in items}
                        for item in update['items']:
                            key = catalog_item_identity(item)
                            if key not in known:
                                items.append(item)
                                known.add(key)
                    else:
                        circle['items'] = update['items']

                if update.get('event_monitor_provenance'):
                    circle['event_monitor_provenance'] = update['event_monitor_provenance']

                if new_status and (previous_status != 'needs_recheck' or new_status == 'confirmed'):
                    circle['catalog_status'] = new_status

                if update.get('existing_only_status'):
                    circle['existing_only_status'] = update['existing_only_status']

                if update.get('absence_status'):
                    circle['absence_status'] = update['absence_status']

                if update.get('catalog_type'):
                    # tagsに追加
                    if 'tags' not in circle:
                        circle['tags'] = []
                    if update['catalog_type'] not in circle['tags']:
                        circle['tags'].append(update['catalog_type'])

        return data

    def apply_default_cuts_for_missing(self, data: Dict[str, Any]) -> Dict[str, Any]:
        """サークルカットがないサークルにデフォルトカットを適用"""
        circles = data.get('circles', [])
        updated_count = 0
        fallback_count = 0

        for idx, circle in enumerate(circles):
            name = circle.get('name', '')
            if not name:
                continue

            cut_filename = text_value(circle.get('circle_cut_filename', ''))
            if cut_filename:
                continue

            default_cut_path = self.circle_master.copy_default_cut(
                name, self.output_dir, prefix=f"{idx:04d}_default_"
            )
            if default_cut_path:
                circle['circle_cut_filename'] = default_cut_path.name
                master_kind = self.circle_master.get_default_cut_kind(name)
                circle['circle_cut_origin'] = make_origin(
                    KIND_SUBSTITUTE if master_kind == KIND_SUBSTITUTE else KIND_DEFAULT_CUT,
                    reason='no_site_cut_in_event',
                    master_kind=master_kind or 'legacy_unknown',
                )
                updated_count += 1
            else:
                # お品書き画像で代用 + デフォルトカットとして登録
                item_images = circle.get('item_images', [])
                if item_images:
                    item_path = text_value(item_images[0].get('path', ''))
                    if not item_path:
                        continue
                    circle['circle_cut_filename'] = item_path
                    circle['circle_cut_origin'] = make_origin(
                        KIND_SUBSTITUTE, reason='no_site_cut_found', item_image=item_path
                    )
                    fallback_count += 1
                    # 代用画像として登録（本来のカットが取れたら置き換えられる）
                    if item_path:
                        full_path = self.output_dir / item_path
                        penname = circle.get('penname', '')
                        self.circle_master.register_default_cut(
                            name, penname, full_path, kind=KIND_SUBSTITUTE
                        )

        if updated_count > 0:
            self.logger.info(f"✅ {updated_count}サークルにデフォルトカットを適用しました")
        if fallback_count > 0:
            self.logger.info(f"✅ {fallback_count}サークルにおしながき画像をサークルカットとして設定しました")

        return data

    def save_updated_json(self, data: Dict[str, Any], output_path: Optional[str] = None, *, expected_sha256: Optional[str] = None):
        """更新されたevent.jsonを保存"""
        save_path = Path(output_path) if output_path else self.json_path
        try:
            atomic_write_json(save_path, data, expected_sha256=expected_sha256)
            self.logger.info(f"✅ event.jsonを更新しました: {save_path}")
        except Exception as e:
            self.logger.error(f"event.json保存エラー: {e}")
            raise
