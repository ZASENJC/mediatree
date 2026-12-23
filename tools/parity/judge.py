"""按 expected.yaml 判定 contract-harness 报告里的每处差异。

expected.yaml 的每一条都要指向 09-diff-registry.md 里已批准的 DIFF，并写明是哪个请求、哪些字段、
新版应该回答什么。没有写到的差异、写了却没有出现的差异，都算不通过。
pending.yaml 格式相同，列的是已经决定要修、还没修好的差异：单独列出，但同样不算通过。
"""

from __future__ import annotations

import json
import re
import sys
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path

import yaml

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
ANY = "<any>"


@dataclass
class Verdict:
    same: int = 0
    explained: Counter = field(default_factory=Counter)  # DIFF → 差异数
    pending: Counter = field(default_factory=Counter)
    unexplained: list[str] = field(default_factory=list)
    unused: list[str] = field(default_factory=list)

    @property
    def ok(self) -> bool:
        return not self.unexplained and not self.unused and not self.pending

    def text(self) -> str:
        lines = [f"相同的请求 {self.same} 条"]
        lines += [f"{diff}：{count} 处" for diff, count in sorted(self.explained.items())]
        lines += [f"已知待修 {diff}：{count} 处" for diff, count in sorted(self.pending.items())]
        lines += [f"未登记：{line}" for line in self.unexplained]
        lines += [f"写在 expected.yaml 里但没有出现：{line}" for line in self.unused]
        return "\n".join(lines)


def approved_diffs() -> set[str]:
    """登记表里已批准、并且 contracts/diff-rules.yaml 里也有的编号。"""
    registry = (REPO / "docs/rust-refactor/09-diff-registry.md").read_text()
    rows = (line.split("|") for line in registry.splitlines() if line.startswith("| DIFF-"))
    approved = {row[1].strip() for row in rows if row[-2].strip().startswith("已批准")}
    rules = (REPO / "contracts/diff-rules.yaml").read_text()
    return approved & set(re.findall(r"^    diff: (DIFF-\d+)$", rules, re.M))


def load(path: Path) -> dict[str, list[dict]]:
    expected = yaml.safe_load(path.read_text())
    unknown = {entry["diff"] for part in ("responses", "database")
               for entry in expected[part]} - approved_diffs()
    if unknown:
        raise SystemExit(f"{path.name} 引用了未批准的差异：{sorted(unknown)}")
    pending = yaml.safe_load((HERE / "pending.yaml").read_text())
    for part in ("responses", "database"):
        expected[part] += [entry | {"pending": True} for entry in pending[part] or []]
    return expected


def judge(report: dict, expected: dict[str, list[dict]]) -> Verdict:
    verdict = Verdict()
    used: set[int] = set()
    for case in report["entries"]:
        differences = [one for one in case["differences"] if not same_moment(one)]
        if not differences:
            verdict.same += 1
            continue
        entries = [entry for entry in expected["environment"] + expected["responses"]
                   if names(entry["cases"], case["case_id"])]
        unexplained = []
        for difference in differences:
            match = next((entry for entry in entries if explains(entry, case, difference)), None)
            if match is None:
                unexplained.append(f"{difference['path'].removeprefix('response.')}："
                                   f"{short(difference['left'])} → {short(difference['right'])}")
            else:
                record(verdict, used, match)
        if unexplained:
            verdict.unexplained.append(f"[{case['seq']}] {case['case_id']} {len(unexplained)} 处，例如 {unexplained[0]}")
    judge_database(report["database"]["differences"], expected["database"], verdict, used)
    seen = {case["case_id"] for case in report["entries"]}
    for entry in expected["responses"] + expected["database"]:
        wanted = entry.get("cases") or entry.get("since") or []
        if id(entry) not in used and any(names(wanted, case_id) for case_id in seen):
            verdict.unused.append(json.dumps(entry, ensure_ascii=False))
    return verdict


def judge_database(differences: list[dict], expected: list[dict], verdict: Verdict,
                   used: set[int]) -> None:
    known = set()
    unexplained: dict[tuple, list[str]] = {}
    for difference in differences:
        if same_moment(difference):
            continue
        key, _, label = difference["key"].partition(" @ ")
        change = (key, *(difference[name] for name in ("table", "column", "kind", "left", "right")))
        if change in known:  # 同一处差异会在之后每个快照里重复出现
            continue
        known.add(change)
        match = next((entry for entry in expected if explains_row(entry, difference, key, label)), None)
        if match is None:
            group = tuple(difference[name] for name in ("table", "column", "kind"))
            unexplained.setdefault(group, []).append(
                f"[{key}] 自 {label}：{short(difference['left'])} → {short(difference['right'])}")
        else:
            record(verdict, used, match)
    for (table, column, kind), lines in unexplained.items():
        verdict.unexplained.append(f"数据库 {table}.{column} {kind} {len(lines)} 处，例如 {lines[0]}")


def same_moment(difference: dict) -> bool:
    """两边先后处理同一个请求，写下的时间会差几秒。开始后五分钟内的都写成 `<now>`，之后才带秒数。"""
    seconds = [re.fullmatch(r"<now(?:\+(\d+)s)?>", str(difference[side])) for side in ("left", "right")]
    if not all(seconds):
        return False
    left, right = (int(one[1] or 300) for one in seconds)
    return abs(left - right) <= 5


def record(verdict: Verdict, used: set[int], match: dict) -> None:
    used.add(id(match))
    counts = verdict.pending if match.get("pending") else verdict.explained
    counts[match.get("diff") or match["reason"]] += 1


def explains(entry: dict, case: dict, difference: dict) -> bool:
    path, right = difference["path"], difference["right"]
    if path.startswith("response.headers."):
        name = path.removeprefix("response.headers.")
        if name in entry.get("headers", {}):
            return matches(entry["headers"][name], right)
        # 正文不同，长度和类型自然不同。
        return name in ("content-length", "content-type") and bool(
            {"fields", "body"} & entry.keys())
    if "status" in entry and entry["status"] != [case["left"]["status"], case["right"]["status"]]:
        return False
    if path in ("response.status", "response.error"):
        return "status" in entry
    if "body" in entry:
        text = case["right"]["excerpt"]  # 太长时是截断的，只能用正则比较
        return matches(entry["body"], text if isinstance(entry["body"], str) else json.loads(text))
    return any(re.fullmatch(pattern(name), path) and matches(value, right)
               for name, value in entry.get("fields", {}).items())


def explains_row(entry: dict, difference: dict, key: str, label: str) -> bool:
    return (entry["table"] == difference["table"]
            and difference["kind"] == entry.get("kind", "value")
            and difference["column"] in entry.get("columns", ["*"])
            and key.endswith(entry.get("row", ""))
            and ("since" not in entry or names(entry["since"], label.partition("-")[2])))


def names(wanted: list[str] | str, case_id: str) -> bool:
    """`re:` 开头的是正则，其余要求全等。"""
    wanted = [wanted] if isinstance(wanted, str) else wanted
    return any(matches(name, case_id) for name in wanted)


def pattern(name: str) -> str:
    """`[*]` 代表数组里或对象里的任意一项。"""
    return re.escape(name).replace(r"\[\*\]", r"\[[^\]]+\]")


def matches(want, got) -> bool:
    if want == ANY:
        return got != "<absent>"
    if isinstance(want, dict) and isinstance(got, dict):
        return want.keys() == got.keys() and all(matches(want[name], got[name]) for name in want)
    if isinstance(want, str) and want.startswith("re:"):
        return re.fullmatch(want[3:], str(got)) is not None
    # 报告里的单个字段是写成文字的，例如 `0(int)`。
    if isinstance(got, str) and not isinstance(want, str):
        return json.dumps(want) == re.sub(r"\((int|float)\)$", "", got)
    return want == got


def short(text) -> str:
    text = str(text)
    return text if len(text) <= 160 else text[:157] + "…"


def main(report: Path, expected: Path = REPO / "tools/parity/expected.yaml") -> int:
    verdict = judge(json.loads((report / "report.json").read_text()), load(expected))
    (report / "verdict.txt").write_text(verdict.text() + "\n")
    print(verdict.text())
    return 0 if verdict.ok else 1


if __name__ == "__main__":  # 重新判定一份已有的报告
    sys.exit(main(*map(Path, sys.argv[1:])))
