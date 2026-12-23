#!/usr/bin/env python3
"""用同一份初始状态启动 Python 与 Rust 两边，回放请求语料并逐条对比。

  <装好后端依赖的 python> tools/parity/corpus.py --report <目录> [--no-build] [--self]

contract-harness 如实报告全部差异，再由 judge.py 按 expected.yaml 判定。
退出码：0 差异都有登记，1 有未登记的差异，2 无法运行。
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
from pathlib import Path

import judge
from world import HARNESS, World, build


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--no-build", action="store_true", help="使用上次构建的程序")
    parser.add_argument("--self", action="store_true", help="两边都用 Python，检查对比工具自身")
    arguments = parser.parse_args()
    if not arguments.no_build:
        build()
    report = arguments.report.resolve()
    report.mkdir(parents=True, exist_ok=True)
    with World() as world:
        try:
            left = world.python(world.corpus_data("data-left"))
            right_data = world.corpus_data("data-right")
            right = world.python(right_data) if arguments.self else world.rust(right_data)
            with (report / "harness.log").open("w") as log:
                code = subprocess.run([
                    str(HARNESS), "run", "--left", left.url, "--right", right.url,
                    "--corpus", str(world.fixtures / "http-corpus"),
                    "--left-data-dir", str(left.data), "--right-data-dir", str(right.data),
                    "--db-left", str(left.data / "browser.db"),
                    "--db-right", str(right.data / "browser.db"), "--report", str(report),
                    *(["--same-program"] if arguments.self else []),
                ], timeout=1800, cwd=world.root, stdout=log, stderr=log).returncode
            if code == 2 or arguments.self:
                print((report / "harness.log").read_text()[-3000:])
                return code
            return judge.main(report)
        finally:
            for side in world.sides:
                shutil.copy(side.log, report / f"{side.name}.log")


if __name__ == "__main__":
    sys.exit(main())
