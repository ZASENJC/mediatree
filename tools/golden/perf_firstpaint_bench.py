#!/usr/bin/env python3.11
"""A8 · 首屏（FCP / LCP / 主包 gzip 体积）

08-verification.md §5 要求"Lighthouse（桌面端）测 FCP、LCP；主包体积（gzip 后）"。
本机没有 chromium 的 Lighthouse CLI，但有 Google Chrome；所以这里用
`lighthouse` 的 **Node API**（装在 /tmp 下的临时依赖里，不进仓库）配 `chrome-launcher`
驱动本机 Chrome，只保留 performance 类别，跑 5 次取中位数与 p95。

同时测量主包体积（gzip -9），因为 Lighthouse 的 FCP/LCP 受本机负载影响很大，
体积是更稳定的信号：

- `index.html` 里 `<script type=module src=...>` 指向的入口 JS + 入口 CSS —— 这是首屏必须下载的；
- `three.module-*.js` 只在播放页按需加载，单独列出，不计入首屏。

用法：

    python3.11 tools/golden/perf_firstpaint_bench.py --repeat 5

前置：`frontend/dist` 已构建（脚本会检查），且本机有 Chrome。
"""

from __future__ import annotations

import argparse
import glob
import gzip
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import perf_bench as pb  # noqa: E402

BASELINE_COMMIT = pb.BASELINE_COMMIT
REPO = pb.REPO_ROOT
LIGHTHOUSE_DIR = Path("/tmp/a8-tools")
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"


def bundle_sizes(dist: Path) -> dict[str, Any]:
    index_html = (dist / "index.html").read_text(encoding="utf-8")
    entry = []
    for match in re.finditer(r'(?:src|href)="(/assets/[^"]+)"', index_html):
        entry.append(match.group(1))
    rows = []
    for rel in entry:
        path = dist / rel.lstrip("/")
        if not path.is_file():
            continue
        raw = path.read_bytes()
        rows.append({
            "file": rel,
            "raw_bytes": len(raw),
            "gzip_bytes": len(gzip.compress(raw, 9)),
        })
    three = []
    for path in sorted(glob.glob(str(dist / "assets" / "three.module-*.js"))):
        raw = Path(path).read_bytes()
        three.append({"file": os.path.basename(path), "raw_bytes": len(raw),
                      "gzip_bytes": len(gzip.compress(raw, 9))})
    return {
        "entry": rows,
        "entry_raw_bytes": sum(r["raw_bytes"] for r in rows),
        "entry_gzip_bytes": sum(r["gzip_bytes"] for r in rows),
        "lazy_three": three,
        "all_js_gzip_bytes": sum(
            len(gzip.compress(Path(p).read_bytes(), 9))
            for p in glob.glob(str(dist / "assets" / "*.js"))
        ),
    }


def lighthouse_once(url: str, out_dir: Path, index: int) -> dict[str, Any]:
    script = """
const lighthouseModule = require(%(lh)r);
// lighthouse 13 是 CJS 对象，但函数挂在 .default 上（ESM 互操作）；两种都兼容
const lighthouse = typeof lighthouseModule === 'function' ? lighthouseModule : lighthouseModule.default;
const chromeLauncher = require(%(cl)r);
(async () => {
  const chrome = await chromeLauncher.launch({
    chromePath: %(chrome)r,
    chromeFlags: ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage'],
  });
  try {
    const desktopModule = require(%(desk)r);
    // desktop-config 导出的是**配置对象**（不是函数），且被 __esModule 包了一层 .default
    const config = desktopModule.default || desktopModule;
    // 它自带 formFactor=desktop / throttling / screenEmulation；这里只覆盖输出与端口。
    const result = await lighthouse(%(url)r, {
      port: chrome.port,
      output: 'json',
      logLevel: 'error',
    }, config);
    const audits = result.lhr.audits;
    const pick = (id) => (audits[id] && audits[id].numericValue !== undefined) ? audits[id].numericValue : null;
    console.log(JSON.stringify({
      fcp_ms: pick('first-contentful-paint'),
      lcp_ms: pick('largest-contentful-paint'),
      speed_index_ms: pick('speed-index'),
      tti_ms: pick('interactive'),
      tbt_ms: pick('total-blocking-time'),
      cls: pick('cumulative-layout-shift'),
      performance_score: result.lhr.categories.performance ? result.lhr.categories.performance.score : null,
      warnings: result.lhr.runWarnings || [],
    }));
  } finally {
    await chrome.kill();
  }
})().catch((err) => { console.error(String(err && err.stack || err)); process.exit(1); });
""" % {
        "lh": str(LIGHTHOUSE_DIR / "node_modules" / "lighthouse"),
        "cl": str(LIGHTHOUSE_DIR / "node_modules" / "chrome-launcher"),
        "chrome": CHROME,
        "url": url,
        "desk": str(LIGHTHOUSE_DIR / "node_modules" / "lighthouse" / "core" / "config" / "desktop-config.js"),
    }
    script_path = out_dir / f"lh-{index:02d}.cjs"
    script_path.write_text(script, encoding="utf-8")
    proc = subprocess.run(["node", str(script_path)], capture_output=True, text=True, timeout=300)
    if proc.returncode != 0:
        return {"ok": False, "error": (proc.stderr or proc.stdout)[-800:]}
    try:
        data = json.loads(proc.stdout.strip().splitlines()[-1])
    except Exception as exc:
        return {"ok": False, "error": f"parse: {exc}", "raw": proc.stdout[-400:]}
    data["ok"] = True
    return data


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description="A8 首屏 FCP/LCP + 主包 gzip")
    p.add_argument("--backend-dir", default=str(pb.python_source.root() / "backend"))
    p.add_argument("--media-root", default="/tmp/a8-corpus/10k")
    p.add_argument("--root", default="/tmp/a8-corpus/10k/Library")
    p.add_argument("--python", default=sys.executable)
    p.add_argument("--port", type=int, default=28720)
    p.add_argument("--user", default="a8perf")
    p.add_argument("--password", default="a8perf-pass-2026")
    p.add_argument("--repeat", type=int, default=5)
    p.add_argument("--log-dir", default="/tmp/a8-logs")
    p.add_argument("--data-base", default="/tmp/a8-data-firstpaint")
    p.add_argument("--out", default="/tmp/a8-results/firstpaint.json")
    args = p.parse_args(argv)

    dist = REPO / "frontend" / "dist"
    if not (dist / "index.html").is_file():
        print("perf-firstpaint: frontend/dist 不存在，先 `cd frontend && npm run build`", file=sys.stderr)
        return 2
    if not Path(CHROME).exists():
        print("perf-firstpaint: 没有找到 Google Chrome，无法测 FCP/LCP", file=sys.stderr)
        return 2
    if not (LIGHTHOUSE_DIR / "node_modules" / "lighthouse").exists():
        print("perf-firstpaint: 缺少 Lighthouse（/tmp/a8-tools）。安装命令：\n"
              "  mkdir -p /tmp/a8-tools && cd /tmp/a8-tools && npm i lighthouse chrome-launcher",
              file=sys.stderr)
        return 2

    Path(args.log_dir).mkdir(parents=True, exist_ok=True)
    out_dir = Path(tempfile.mkdtemp(prefix="a8-lh-"))
    sizes = bundle_sizes(dist)
    headers_value = None
    rows: list[dict[str, Any]] = []

    for i in range(args.repeat):
        data_dir = Path(f"{args.data_base}-{i}")
        if data_dir.exists():
            shutil.rmtree(data_dir)
        data_dir.mkdir(parents=True, exist_ok=True)
        env = pb._base_env(str(data_dir), args.media_root, args.user, args.password)
        env["MT_NET_OFFLINE"] = "1"
        proc = pb.spawn_server(args.python, Path(args.backend_dir).resolve(), args.port, env,
                               Path(args.log_dir) / f"firstpaint-{i:02d}.log", replay=True)
        if pb.wait_health(args.port, time.perf_counter() + 120) is None:
            pb.kill_server(proc)
            rows.append({"run": i, "ok": False, "reason": "health timeout"})
            continue

        import httpx

        with httpx.Client(timeout=60) as c:
            c.post(f"http://127.0.0.1:{args.port}/api/library-settings",
                   headers=pb._auth_header(args.user, args.password),
                   json={"media_root": args.root, "scraper": "none", "enabled": 1})
            # 把库扫满，这样首屏请求 /api/movies 拿到的是"有数据"的真实响应
            c.get(f"http://127.0.0.1:{args.port}/api/scan?media_root={args.root}",
                  headers=pb._auth_header(args.user, args.password), timeout=900)
            if headers_value is None:
                token = c.post(f"http://127.0.0.1:{args.port}/api/auth/login",
                               json={"username": args.user, "password": args.password}).json().get("token")
                headers_value = token

        url = f"http://127.0.0.1:{args.port}/"
        row = lighthouse_once(url, out_dir, i)
        row["run"] = i
        rows.append(row)
        if row.get("ok"):
            print(f"  采样 {i:02d}: FCP={row['fcp_ms']:.0f}ms LCP={row['lcp_ms']:.0f}ms "
                  f"SI={row['speed_index_ms']:.0f}ms TBT={row['tbt_ms']:.0f}ms "
                  f"score={row['performance_score']}", flush=True)
        else:
            print(f"  采样 {i:02d}: 失败 {row.get('error')[:200]}", flush=True)
        pb.kill_server(proc)
        time.sleep(1)

    def collect(key: str) -> list[float]:
        return [r[key] for r in rows if r.get("ok") and isinstance(r.get(key), (int, float))]

    fcp = collect("fcp_ms")
    lcp = collect("lcp_ms")
    result = {
        "metric": "first_paint",
        "baseline_commit": BASELINE_COMMIT,
        "tool": "lighthouse(Node API) + 本机 Google Chrome, desktop, simulate throttling",
        "limit": "Lighthouse 的 simulate 模式在本机高负载下会有抖动；主包 gzip 体积是更稳定的对照",
        "url": f"http://127.0.0.1:{args.port}/",
        "bundle": sizes,
        "fcp_ms": {"values": fcp, "stats": pb.summarize(fcp)},
        "lcp_ms": {"values": lcp, "stats": pb.summarize(lcp)},
        "rows": rows,
    }
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out).write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps({
        "fcp": result["fcp_ms"]["stats"],
        "lcp": result["lcp_ms"]["stats"],
        "entry_gzip_bytes": sizes["entry_gzip_bytes"],
    }, ensure_ascii=False, indent=2))
    shutil.rmtree(out_dir, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
