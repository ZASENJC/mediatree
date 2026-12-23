"""用同一份初始状态启动 Python 与 Rust 两边，发同样的请求并逐条对比。

    <装好后端依赖的 python> tools/parity/corpus.py --report 目录 [--no-build] [--self] [--only 组]

三组请求：recorded 是 fixtures/http-corpus，first_run 从空目录开始，extra 是补充的边界情况。
contract-harness 如实报告全部差异，再由 judge.py 按 expected.yaml 判定。
退出码：0 差异都有登记，1 有未登记或待修的差异，2 没跑完。
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
from pathlib import Path

import judge
import supplement
from world import HARNESS, World, build, check_built

GROUPS = ("recorded", "first_run", "extra")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--no-build", action="store_true", help="使用上次构建的程序")
    parser.add_argument("--self", action="store_true", help="两边都用 Python，检查对比工具自身")
    parser.add_argument("--only", choices=GROUPS, action="append", help="只跑这一组，可以写多次")
    arguments = parser.parse_args()
    if arguments.no_build:
        check_built()
    else:
        build()
    codes = []
    for group in arguments.only or GROUPS:
        print(f"== {group}", flush=True)
        report = arguments.report.resolve() / group
        report.mkdir(parents=True, exist_ok=True)
        with World() as world:
            codes.append(compare(world, group, report, arguments.self))
    return max(codes)


def compare(world: World, group: str, report: Path, same_program: bool) -> int:
    left_data, right_data = world.root / "data-left", world.root / "data-right"
    corpus = world.fixtures / "http-corpus"
    if group == "recorded":
        world.corpus_data(left_data.name)
        world.corpus_data(right_data.name)
    else:
        seeded = None
        if group == "extra":
            supplement.add_media(world.fixtures)
            seeded = supplement.seed(world, left_data.name)
            shutil.copytree(seeded, right_data)
        requests = supplement.Requests(world, seeded)
        requests.add_file(group)
        if group == "extra":
            requests.add_per_route()
            requests.add_file("last")
        corpus = requests.write(world.root / "corpus", corpus / "assets")
    try:
        left = world.python(left_data)
        right = world.python(right_data) if same_program else world.rust(right_data)
        with (report / "harness.log").open("w") as log:
            code = subprocess.run([
                str(HARNESS), "run", "--left", left.url, "--right", right.url,
                "--corpus", str(corpus),
                "--left-data-dir", str(left_data), "--right-data-dir", str(right_data),
                "--db-left", str(left_data / "browser.db"),
                "--db-right", str(right_data / "browser.db"), "--report", str(report),
                *(["--same-program"] if same_program else []),
            ], timeout=3600, cwd=world.root, stdout=log, stderr=log).returncode
        if code == 2 or same_program:
            print((report / "harness.log").read_text()[-3000:])
            return code
        return judge.main(report)
    finally:
        for side in world.sides:
            shutil.copy(side.log, report / f"{side.name}.log")


if __name__ == "__main__":
    sys.exit(main())
