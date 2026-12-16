"""モバイル同期 HTTP ポーリング契約（旧 Tauri 0.1.54 凍結応答）と Axum 同期サーバーを照合する。"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile


def frozen_mobile_sync_poll_contract():
    """旧 Tauri 0.1.54 receive_sync_session_response(&uid) の 4 状態の正規契約。

    Android モバイルアプリ (shopping-app/) のポーリング互換性を保つため凍結している。
    """
    session_id = hashlib.sha256(b"fixture").hexdigest()
    base = {
        "targetEventUid": "ev1",
        "target_uid": "ev1",
        "sessionId": session_id,
    }
    return [
        [202, {**base, "state": "pending", "status": "pending"}],
        [202, {**base, "state": "pending", "status": "pending", "uploadId": "id"}],
        [
            200,
            {
                **base,
                "state": "pc-ready",
                "status": "pc-ready",
                "source": "pc",
                "downloadUrl": "url",
                "download_url": "url",
            },
        ],
        [
            200,
            {
                **base,
                "state": "mobile-applied",
                "status": "mobile-applied",
                "source": "mobile",
            },
        ],
    ]


def run(*args, **kwargs):
    proc = subprocess.run(
        args,
        stderr=subprocess.PIPE,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        **kwargs,
    )
    if proc.stderr:
        print(proc.stderr.decode("utf-8", "replace"))
    if proc.returncode:
        raise SystemExit(proc.returncode)
    return proc


def main():
    root = Path(__file__).resolve().parents[1]
    assert Path.cwd().resolve() == root
    scratch = (root / ".local/tmp").resolve()
    scratch.relative_to(root)
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=scratch) as tmp:
        env = dict(os.environ, TEMP=tmp, TMP=tmp, TMPDIR=tmp)
        env["EAP_LEGACY_RESPONSES"] = json.dumps(frozen_mobile_sync_poll_contract())
        run(
            "cargo",
            "test",
            "--locked",
            "-p",
            "eap-pipeline",
            "--test",
            "pipeline",
            "sync_to_phone",
            "--",
            "--exact",
            env=env,
        )


if __name__ == "__main__":
    main()
