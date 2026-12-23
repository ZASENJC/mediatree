#!/usr/bin/env python3
"""Measures two MediaTree images on the same machine and the same library.

usage: compare_images.py <image> <image> --media <folder> [--rounds 5] [--out result.json]
       compare_images.py <image> --media <folder> --soak 600

The images take turns, so that whatever else the machine is doing affects both. Each round
starts from an empty data directory. Create the library with tools/golden/perf_corpus.py
--placement copy. The soak plays ten transcoded streams that keep seeking, and fails when an
ffmpeg process is left or the memory keeps growing.

Needs containers whose processes belong to the user running this, to read their memory.
"""

import argparse
import concurrent.futures
import importlib.util
import json
import os
import pathlib
import random
import statistics
import tempfile
import threading
import time

SCRIPTS = pathlib.Path(__file__).resolve().parents[2] / "scripts"
SPEC = importlib.util.spec_from_file_location("image", SCRIPTS / "test-rust-image.py")
image_test = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(image_test)
docker, until = image_test.docker, image_test.until

STREAMS = 10
# What a scan ends with: the last one belongs to libraries that are not scraped.
FINISHED = ("done", "idle", "disabled")


class Server(image_test.Container):
    patience = 1200

    def __init__(self, image, media, data, cpus):
        started = time.monotonic()
        super().__init__(image, [
            "--cpus", str(cpus), "--user", f"{os.getuid()}:{os.getgid()}",
            "-v", f"{media}:/media/library:ro", "-v", f"{data}:/app/data",
            "-e", "SCAN_ON_STARTUP=false", "-e", "FILE_WATCHER_ENABLED=false",
        ], [])  # fmt: skip
        while self.quiet("/api/health") != 200:
            assert time.monotonic() - started < 120, "it does not start"
            time.sleep(0.01)
        self.cold_start = time.monotonic() - started

    def quiet(self, path):
        try:
            return self.send("GET", path)[0]
        except OSError:
            return 0

    def processes(self):
        """`(name, resident, proportional, threads)` of every process, memory in MiB."""
        found = []
        for line in docker("top", self.name, "-o", "pid,comm").splitlines()[1:]:
            pid, name = line.split(None, 1)
            try:
                memory = pathlib.Path(f"/proc/{pid}/smaps_rollup").read_text()
                threads = len(os.listdir(f"/proc/{pid}/task"))
            except OSError:
                continue  # it just ended
            sizes = [int(memory.split(f"{key}:")[1].split()[0]) / 1024 for key in ("Rss", "Pss")]
            found.append((name.strip(), *sizes, threads))
        return found

    def scan(self):
        started = time.monotonic()
        self.get("/api/scan")
        until("the scan", self.is_settled, 1200)
        return time.monotonic() - started

    def is_settled(self):
        roots = self.get("/api/scan/status")["roots"].values()
        return bool(roots) and all(root["status"] in FINISHED for root in roots)


def latency(server, seconds, rate=50, until_done=None):
    """Response times in milliseconds of the first page of the library, `rate` a second."""
    times, lock = [], threading.Lock()

    def ask(at):
        time.sleep(max(0.0, at - time.monotonic()))
        started = time.monotonic()
        server.get("/api/movies?limit=60")
        with lock:
            times.append((time.monotonic() - started) * 1000)

    begin = time.monotonic()
    with concurrent.futures.ThreadPoolExecutor(16) as pool:
        for number in range(int(seconds * rate)):
            if until_done is not None and until_done.done():
                break
            at = begin + number / rate
            time.sleep(max(0.0, at - time.monotonic()))
            pool.submit(ask, at)
    times.sort()
    return {"p50": statistics.median(times), "p95": times[int(len(times) * 0.95)], "requests": len(times)}


def measure(image, media, cpus):
    with tempfile.TemporaryDirectory(prefix="mediatree-perf-") as data:
        server = Server(image, media, data, cpus)
        try:
            server.token = server.json("POST", "/api/auth/setup", image_test.ACCOUNT)["token"]
            if "rust" in image:
                until("every service", server.is_serving)
            library = {"media_root": "/media/library", "alias": "library", "enabled": True, "scraper": "none"}
            started = time.monotonic()
            server.json("POST", "/api/setup/save", {"libraries": [library]})
            until("the first scan", lambda: has_library(server), 1800)
            result = {"first_scan_s": time.monotonic() - started}
            idle = latency(server, 10)
            with concurrent.futures.ThreadPoolExecutor(1) as pool:
                scanning = pool.submit(server.scan)
                busy = latency(server, 600, until_done=scanning)
                result["next_scan_s"] = scanning.result()
            result |= {f"idle_{key}_ms": idle[key] for key in ("p50", "p95")}
            result |= {f"scanning_{key}_ms": busy[key] for key in ("p50", "p95")}
            time.sleep(20)
            processes = server.processes()
            result["memory_mib"] = sum(size for _, _, size, _ in processes)
            result["threads"] = sum(threads for *_, threads in processes)
            docker("restart", "--time", "20", server.name)
        finally:
            server.remove()
        # Again, now with a library: this is the start its users wait for.
        server = Server(image, media, data, cpus)
        result["cold_start_s"] = server.cold_start
        server.remove()
    return result


def has_library(server):
    return server.is_settled() and server.get("/api/movies?limit=1")["movies"]


def soak(image, media, cpus, seconds):
    with tempfile.TemporaryDirectory(prefix="mediatree-perf-") as data:
        server = Server(image, media, data, cpus)
        try:
            server.token = server.json("POST", "/api/auth/setup", image_test.ACCOUNT)["token"]
            until("every service", server.is_serving)
            library = {"media_root": "/media/library", "alias": "library", "enabled": True, "scraper": "none"}
            server.json("POST", "/api/setup/save", {"libraries": [library]})
            until("the scan", lambda: has_library(server), 600)
            movies = [movie["id"] for movie in server.get("/api/movies?limit=100")["movies"]]
            end, seeks, failures = time.monotonic() + seconds, [], []

            def watch(seed):
                pick = random.Random(seed)
                while time.monotonic() < end:
                    path = f"/api/stream/{pick.choice(movies)}?transcode=full&start={pick.uniform(0, 30):.1f}"
                    status, _, body = server.send("GET", path, limit=pick.choice([1, 65536, 4 << 20]))
                    (seeks if status == 200 and body else failures).append(path)

            samples = []
            with concurrent.futures.ThreadPoolExecutor(STREAMS) as pool:
                streams = [pool.submit(watch, seed) for seed in range(STREAMS)]
                while time.monotonic() < end:
                    time.sleep(10)
                    ours = [one for one in server.processes() if "ffmpeg" not in one[0]]
                    samples.append((sum(one[2] for one in ours), sum(one[3] for one in ours)))
            for stream in streams:
                stream.result()
            time.sleep(2)
            left = [name for name, *_ in server.processes() if "ffmpeg" in name]
        finally:
            server.remove()
    quarter = max(1, len(samples) // 4)
    early, late = (statistics.median(size for size, _ in part) for part in (samples[:quarter], samples[-quarter:]))
    print(json.dumps({"seeks": len(seeks), "failures": len(failures), "ffmpeg_left": len(left),
                      "memory_early_mib": round(early, 1), "memory_late_mib": round(late, 1),
                      "threads_max": max(threads for _, threads in samples)}))  # fmt: skip
    assert not left and not failures and late < early * 1.25, "the soak failed"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("images", nargs="+")
    parser.add_argument("--media", required=True, type=pathlib.Path)
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--cpus", type=float, default=4)
    parser.add_argument("--soak", type=int, help="seconds")
    parser.add_argument("--out", type=pathlib.Path)
    args = parser.parse_args()
    media = args.media.resolve()
    if args.soak:
        return soak(args.images[0], media, args.cpus, args.soak)
    results = {image: [] for image in args.images}
    for number in range(args.rounds):
        for image in args.images[:: 1 if number % 2 == 0 else -1]:
            result = measure(image, media, args.cpus) | {"load": os.getloadavg()[0]}
            results[image].append(result)
            print(image, json.dumps({key: round(value, 2) for key, value in result.items()}), flush=True)
    if args.out:
        args.out.write_text(json.dumps(results, indent=1))
    for key in results[args.images[0]][0]:
        medians = (statistics.median(round_[key] for round_ in results[image]) for image in args.images)
        print(f"{key:20}", *(f"{median:12.2f}" for median in medians))


if __name__ == "__main__":
    main()
