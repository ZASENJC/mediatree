#!/usr/bin/env python3.11
"""A7 · 上游回放加载器（Python 离线模式）

把 `fixtures/upstream/tape.jsonl` 读成 "URL → 响应" 的回放表，并提供三种用法：

1. **httpx transport 替换**（推荐）：`ReplayTransport` 是一个 `httpx.BaseTransport`
   子类，直接塞进 `httpx.Client(transport=...)` 即可让冻结的 Python 代码在完全
   不联网的情况下跑完 `tmdb.py` / `bangumi.py` / `javdb.py` 的全部路径。
2. **monkeypatch 辅助**：`install_on_httpx()` 替换 `httpx.Client` / `httpx.AsyncClient`
   的默认 transport，用于那些自己 `httpx.AsyncClient(...)` 构造客户端的模块
   （`bangumi.py:23`、`javdb.py:49`、`tmdb.py:31`、`config.fetch_safe_image`）。
3. **纯查表**：`Tape.lookup()` / `Tape.require()`，给不想碰 httpx 的单元测试用。

红线 13 的落实（06-collaboration.md）：
- 构造 `Tape` 时若 `MT_NET_OFFLINE=1` **未设置**，仅打印警告（录制工具自身要用）；
  而 `ReplayTransport` / `install_on_httpx()` 在 `MT_NET_OFFLINE=1` 下构造时，
  任何未命中的请求都会抛 `OfflineMissError`，**绝不会回落到真实网络**。
- `guard_offline()` 会把 `socket.socket.connect` / `socket.create_connection`
  换成直接抛错，防止有代码绕过 httpx 直连（例如 `curl` 之外的原生 socket）。

关键设计：回放键是 `METHOD + 规范化 URL`，规范化时**查询参数排序**、
把 `api_key` / `access_token` 等个人化参数值替换为 `REDACTED`。
所以运行期请求只要 URL 语义一致（哪怕参数顺序不同、哪怕带了令牌），都能命中。
"""

from __future__ import annotations

import json
import os
import socket
import urllib.parse
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Iterable

import httpx

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_DIR = REPO_ROOT / "fixtures" / "upstream"
TAPE_NAME = "tape.jsonl"

# 与 capture_upstream.py 保持一致：这些参数的值参与录制时被替换成 REDACTED，
# 回放时同样忽略其真实值，因此"带令牌的请求"也能命中"无令牌录制"。
_PERSONAL_PARAMS = {
    "api_key",
    "apikey",
    "access_token",
    "token",
    "session_id",
    "guest_session_id",
    "user_id",
    "email",
}


class OfflineMissError(RuntimeError):
    """离线模式下请求了没有录制的 URL —— 必须失败，不得回落到真实网络。"""


# 记住原始类，供 uninstall_from_httpx() 恢复（不要在 patch 之后再读 httpx.Client）
_ORIGINAL_CLIENT = httpx.Client
_ORIGINAL_ASYNCCLIENT = httpx.AsyncClient


def canonical_url(url: str, params: dict | None = None) -> str:
    """与录制端完全相同的规范化实现（这两个函数必须保持等价）。

    关键点：**对 path 和 query 值做统一的 percent-decode 再 encode**。
    httpx 在发送时会把中文 path 编码成 `%E6%94%BB...`，而录制端写进 tape 的是
    未编码的原始字符串；不统一这一步，回放键就永远对不上。
    录制端直接 import 本函数，因此不存在两份实现漂移的可能。
    """
    if params:
        parts = urllib.parse.urlsplit(url)
        merged = urllib.parse.parse_qsl(parts.query, keep_blank_values=True)
        for k, v in params.items():
            if v is None:
                continue
            merged.append((str(k), str(v)))
        url = urllib.parse.urlunsplit(
            (parts.scheme, parts.netloc, parts.path, urllib.parse.urlencode(merged), "")
        )
    parts = urllib.parse.urlsplit(url)
    # path：解码后再按 safe 规则重编码，消除 %XX 大小写与是否编码的差异
    path = urllib.parse.quote(urllib.parse.unquote(parts.path), safe="/:@!$&'()*+,;=~")
    pairs = urllib.parse.parse_qsl(parts.query, keep_blank_values=True)
    encoded: list[tuple[str, str]] = []
    for k, v in pairs:
        ek = urllib.parse.quote(urllib.parse.unquote(k), safe="")
        if k.lower() in _PERSONAL_PARAMS:
            encoded.append((ek, "REDACTED"))
        else:
            # query 值同样"先解码再编码"，让 `zh%2Cnull` 与 `zh,null` 归一成同一个键。
            # 注意：这里已经 quote 过，最终拼接不能再走 urlencode（会二次编码成 %252C）。
            encoded.append((ek, urllib.parse.quote(urllib.parse.unquote(v), safe="")))
    query = urllib.parse.urlencode(sorted(encoded), quote_via=urllib.parse.quote, safe="%,%")
    return urllib.parse.urlunsplit((parts.scheme, parts.netloc.lower(), path, query, ""))


def replay_key(method: str, url: str, params: dict | None = None) -> str:
    return f"{method.upper()} {canonical_url(url, params)}"


@dataclass(frozen=True)
class Recording:
    replay_key: str
    source: str
    capability: str
    method: str
    url: str
    status: int
    content_type: str
    body: bytes
    recorded_at: str
    baseline_commit: str
    status_class: str
    body_path: str
    body_sha256: str

    @property
    def is_json(self) -> bool:
        return "json" in (self.content_type or "").lower()

    def json(self) -> Any:
        return json.loads(self.body)

    def text(self) -> str:
        return self.body.decode("utf-8", errors="replace")


class Tape:
    """回放表：`replay_key -> Recording`，外加一组按 capability 查询的辅助方法。"""

    def __init__(self, directory: Path | str | None = None, *, strict: bool = True):
        self.dir = Path(directory).resolve() if directory else DEFAULT_DIR
        tape_path = self.dir / TAPE_NAME
        if not tape_path.exists():
            raise FileNotFoundError(
                f"回放表不存在：{tape_path}\n"
                "先运行 `python3.11 tools/golden/capture_upstream.py --source all` 生成。"
            )
        self._records: dict[str, Recording] = {}
        self._by_capability: dict[str, list[Recording]] = {}
        self._by_source: dict[str, list[Recording]] = {}
        self.misses: list[str] = []
        self.hits: list[str] = []
        self.strict = strict

        for line in tape_path.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if not line:
                continue
            row = json.loads(line)
            body_file = self.dir / row["body_path"]
            if not body_file.exists():
                raise FileNotFoundError(f"回放表引用的响应体不存在：{body_file}")
            body = body_file.read_bytes()
            import hashlib

            actual = hashlib.sha256(body).hexdigest()
            if row.get("body_sha256") and actual != row["body_sha256"]:
                raise ValueError(
                    f"响应体校验失败：{row['body_path']}\n  tape 记录={row['body_sha256']}\n  实际={actual}"
                )
            rec = Recording(
                replay_key=row["replay_key"],
                source=row["source"],
                capability=row["capability"],
                method=row["method"],
                url=row["url"],
                status=row["status"],
                content_type=row.get("content_type", ""),
                body=body,
                recorded_at=row.get("recorded_at", ""),
                baseline_commit=row.get("baseline_commit", ""),
                status_class=row.get("status_class", "real_response"),
                body_path=row["body_path"],
                body_sha256=row.get("body_sha256", ""),
            )
            self._records[rec.replay_key] = rec
            self._by_capability.setdefault(rec.capability, []).append(rec)
            self._by_source.setdefault(rec.source, []).append(rec)

    # -- 查询 ---------------------------------------------------------------
    def __len__(self) -> int:
        return len(self._records)

    def __contains__(self, key: str) -> bool:
        return key in self._records

    def keys(self) -> Iterable[str]:
        return self._records.keys()

    def capability(self, name: str) -> list[Recording]:
        return list(self._by_capability.get(name, []))

    def source(self, name: str) -> list[Recording]:
        return list(self._by_source.get(name, []))

    def capabilities(self) -> dict[str, int]:
        return {k: len(v) for k, v in sorted(self._by_capability.items())}

    def lookup(self, method: str, url: str, params: dict | None = None) -> Recording | None:
        key = replay_key(method, url, params)
        rec = self._records.get(key)
        if rec is None:
            self.misses.append(key)
        else:
            self.hits.append(key)
        return rec

    def require(self, method: str, url: str, params: dict | None = None) -> Recording:
        rec = self.lookup(method, url, params)
        if rec is None:
            raise OfflineMissError(
                f"回放表里没有这个请求：{replay_key(method, url, params)}\n"
                f"  可用键样例：{list(self._records)[:5]}\n"
                "  离线模式不会回落到真实网络；请先补录。"
            )
        return rec


# ── httpx transport 替换 ────────────────────────────────────────────────────
class ReplayTransport(httpx.BaseTransport):
    """把 httpx 请求全部导向回放表；未命中的请求在离线模式下直接报错。"""

    def __init__(self, tape: Tape, *, allow_live: bool | None = None):
        self.tape = tape
        if allow_live is None:
            allow_live = os.environ.get("MT_NET_OFFLINE", "") != "1"
        self.allow_live = allow_live

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        url = str(request.url)
        rec = self.tape.lookup(request.method, url)
        if rec is None:
            if self.allow_live:
                # 只在显式允许联网时回落（录制工具/Python 对照跑用），
                # 测试环境必须设 MT_NET_OFFLINE=1 把这条路封死。
                return httpx.HTTPTransport().handle_request(request)
            raise OfflineMissError(
                f"离线模式下没有录制的上游请求：{replay_key(request.method, url)}\n"
                "  不会回落到真实网络。请补录到 fixtures/upstream/。"
            )
        return httpx.Response(
            status_code=rec.status,
            headers={"content-type": rec.content_type} if rec.content_type else {},
            content=rec.body,
            request=request,
            extensions={"mt_recording": {"source": rec.source, "capability": rec.capability,
                                        "recorded_at": rec.recorded_at,
                                        "baseline_commit": rec.baseline_commit}},
        )

    def close(self) -> None:
        pass


class AsyncReplayTransport(httpx.AsyncBaseTransport):
    """异步版本；`install_on_httpx()` 会同时装上同步和异步两种。"""

    def __init__(self, tape: Tape, *, allow_live: bool | None = None):
        self.sync = ReplayTransport(tape, allow_live=allow_live)

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        return self.sync.handle_request(request)

    async def aclose(self) -> None:
        pass


# ── monkeypatch：替换 httpx 客户端默认 transport ─────────────────────────────
def install_on_httpx(tape: Tape | None = None, *, allow_live: bool | None = None) -> Tape:
    """替换 `httpx.Client` / `httpx.AsyncClient` 类，使**任何**新构造的客户端都走回放。

    冻结的 Python 在四处自己构造客户端（`tmdb.py:31`、`bangumi.py:23`、
    `javdb.py:49`、`config.py:238`），它们都没有传入 transport 参数，
    所以只能从类这一层拦。返回 Tape 方便断言 misses。
    """
    tape = tape or Tape(allow_live=False if allow_live is None else allow_live)
    sync_transport = ReplayTransport(tape, allow_live=allow_live)
    async_transport = AsyncReplayTransport(tape, allow_live=allow_live)

    orig_client = _ORIGINAL_CLIENT
    orig_async_client = _ORIGINAL_ASYNCCLIENT

    class ReplayClient(orig_client):  # type: ignore[misc, valid-type]
        def __init__(self, *args, **kwargs):
            kwargs.setdefault("transport", sync_transport)
            super().__init__(*args, **kwargs)

    class ReplayAsyncClient(orig_async_client):  # type: ignore[misc, valid-type]
        def __init__(self, *args, **kwargs):
            kwargs.setdefault("transport", async_transport)
            super().__init__(*args, **kwargs)

    httpx.Client = ReplayClient  # type: ignore[misc]
    httpx.AsyncClient = ReplayAsyncClient  # type: ignore[misc]
    return tape


def uninstall_from_httpx() -> None:
    """恢复 `httpx.Client` / `httpx.AsyncClient` 为真实实现。

    不用 importlib.reload —— 那会换掉已经拿到的类对象引用，
    直接查原始模块变量最稳。
    """
    httpx.Client = _ORIGINAL_CLIENT  # type: ignore[misc]
    httpx.AsyncClient = _ORIGINAL_ASYNCCLIENT  # type: ignore[misc]


def guard_offline(*, raise_error: bool = True) -> None:
    """把原生 socket 连接禁掉。用于确保没有任何代码能绕过 httpx 直连上游。

    httpx 的 MockTransport / BaseTransport 不走真实 socket，所以这个补丁
    对回放路径没有影响。
    """

    def _blocked(*args, **kwargs):
        if raise_error:
            raise OfflineMissError(
                "MT_NET_OFFLINE=1：禁止真实网络连接（06-collaboration.md 红线 13）。"
            )
        return None

    socket.socket.connect = _blocked  # type: ignore[assignment]
    socket.create_connection = _blocked  # type: ignore[assignment]


def manifest(directory: Path | str | None = None) -> dict:
    path = (Path(directory).resolve() if directory else DEFAULT_DIR) / "MANIFEST.json"
    return json.loads(path.read_text(encoding="utf-8"))
