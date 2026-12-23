"""在 fixtures/upstream 的副本里补几条人造回答，让整库刮削能跑完。

录制里没有这些请求，而两边对“请求失败”的处理本来就不同（DIFF-108），
不补就只能比出错路径。补的内容不求真实，只求两边拿到的一样。
"""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "tools/golden"))
import upstream_replay  # noqa: E402

TMDB = "https://api.themoviedb.org/3"
# 夹具媒体库刮削时会搜索、又没有录制的词。
NOTHING_FOUND = (
    "ABP1", "Sníst hada", "MACOSX", "单视频", "单视频目录", "同目录双集", "迷你系列", "好久不见",
    "损坏NFO", "损坏NFO视频", "正常子目录", "正常子目录视频", "父目录视频", "跳过目录", "资源分支视频",
)


def answers() -> dict[str, object]:
    found: dict[str, object] = {}
    for word in NOTHING_FOUND:
        for kind in ("movie", "tv"):
            found[key(f"{TMDB}/search/{kind}", language="zh-CN", query=word)] = {
                "page": 1, "results": [], "total_pages": 1, "total_results": 0}
        for extra in ({}, {"type": "6"}):
            found[key(f"https://api.bgm.tv/search/subject/{word}", responseGroup="large",
                      **extra)] = {"results": 0, "list": []}
    season = f"{TMDB}/tv/209867/season/1"
    episodes = [episode(number) for number in range(1, 29)]
    found[key(season, language="zh-CN")] = {
        "id": 1, "name": "第 1 季", "season_number": 1, "overview": "", "poster_path": None,
        "episodes": episodes}
    for one in episodes:
        found[key(f"{season}/episode/{one['episode_number']}", language="zh-CN",
                  append_to_response="credits")] = one | {"credits": {
                      "cast": [{"id": 1, "name": "演员", "character": "角色", "profile_path": None}],
                      "crew": [{"id": 2, "name": "导演", "job": "Director",
                                "department": "Directing", "profile_path": None}]}}
    return found


def episode(number: int) -> dict[str, object]:
    return {"id": 1000 + number, "episode_number": number, "season_number": 1,
            "name": f"第 {number} 话", "overview": f"第 {number} 话的简介", "runtime": 24,
            "air_date": "2023-09-29", "still_path": None, "vote_average": 8.0, "vote_count": 10}


def key(url: str, **params: str) -> str:
    return upstream_replay.replay_key("GET", url, params)


def extend(directory: Path) -> None:
    """已经录制过的请求保持原样。"""
    tape = directory / "tape.jsonl"
    recorded = {json.loads(line)["replay_key"] for line in tape.read_text().splitlines() if line}
    with tape.open("a") as out:
        for index, (replay_key, answer) in enumerate(answers().items()):
            if replay_key in recorded:
                continue
            body = json.dumps(answer, ensure_ascii=False).encode()
            name = f"responses/parity-{index}.json"
            (directory / name).write_bytes(body)
            method, url = replay_key.split(" ", 1)
            out.write(json.dumps({
                "replay_key": replay_key, "method": method, "url": url, "status": 200,
                "source": "parity", "capability": "parity", "content_type": "application/json",
                "body_path": name, "body_sha256": hashlib.sha256(body).hexdigest(),
            }, ensure_ascii=False) + "\n")
