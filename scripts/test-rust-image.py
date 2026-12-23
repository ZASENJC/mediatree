#!/usr/bin/env python3
"""Uses a built MediaTree image the way its users do, and fails when anything is missing.

usage: test-rust-image.py <image> [--platform linux/arm64] [--python <image of the Python version>]

Starts throwaway containers on 127.0.0.1 with generated videos: sign up, scan, play,
transcode, read subtitles, save progress, back up, restore, restart, stop. Needs Docker
and Python only, and no network. With --python, one data directory also goes from that
version to this image and back.
"""

import argparse
import concurrent.futures
import gzip
import json
import pathlib
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid

ACCOUNT = {"username": "admin", "password": "a-test-password"}
FOREIGN_UID = 4321
MOVIE = "movies/Arrival (2016)/Arrival (2016)"
VIDEOS = [
    MOVIE + ".mkv",
    "movies/Dune (2021).mkv",
    "anime/葬送的芙莉莲/葬送的芙莉莲 - 01.mkv",
    "anime/葬送的芙莉莲/葬送的芙莉莲 - 02.mkv",
]


def docker(*args, check=True, timeout=300):
    done = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=timeout)
    if check and done.returncode:
        raise SystemExit(f"docker {' '.join(args[:3])}: {done.stderr.strip()}")
    return (done.stdout + done.stderr).strip()


def until(what, attempt, seconds=90):
    end = time.monotonic() + seconds
    last = None
    while time.monotonic() < end:
        try:
            last = attempt()
            if last:
                return last
        except (OSError, ValueError, KeyError, AssertionError) as error:
            last = error
        time.sleep(0.5)
    raise AssertionError(f"timed out waiting for {what}: {last}")


class Container:
    patience = 60

    def __init__(self, image, options, platform):
        self.name = f"mediatree-image-test-{uuid.uuid4().hex[:8]}"
        self.token = ""
        docker(
            "run", "-d", "--name", self.name, *platform, "--init", "--memory", "2g",
            "--security-opt", "no-new-privileges:true", "-p", "127.0.0.1::80", *options, image,
        )  # fmt: skip
        self.find_port()

    def find_port(self):
        self.port = docker("port", self.name, "80/tcp").splitlines()[0].rsplit(":", 1)[1]

    def send(self, method, path, body=None, headers=None, limit=None):
        """The status, the headers and the body, of which at most `limit` bytes are read."""
        headers = {"Authorization": f"Bearer {self.token}", **(headers or {})}
        if isinstance(body, (dict, list)):
            body, headers["Content-Type"] = json.dumps(body).encode(), "application/json"
        url = f"http://127.0.0.1:{self.port}{path}"
        request = urllib.request.Request(url, body, headers, method=method)
        try:
            with urllib.request.urlopen(request, timeout=self.patience) as answer:
                return answer.status, answer.headers, answer.read(limit)
        except urllib.error.HTTPError as error:
            return error.code, error.headers, error.read()

    def json(self, method, path, body=None):
        status, _, answer = self.send(method, path, body)
        assert status == 200, f"{method} {path}: {status} {answer[:300].decode(errors='replace')}"
        return json.loads(answer)

    def get(self, path):
        return self.json("GET", path)

    def is_answering(self):
        assert self.send("GET", "/api/health")[0] == 200
        if not self.token:
            self.token = self.json("POST", "/api/auth/setup", ACCOUNT)["token"]
        return True

    def is_serving(self):
        """Every service the image ships is ready, which the health check does not cover."""
        self.is_answering()
        modules = self.get("/api/modules")["modules"]
        missing = {module["id"]: module["state"] for module in modules if module["state"] != "ready"}
        assert modules and not missing, f"not ready: {missing}"
        return [module["id"] for module in modules]

    def movies(self):
        return self.get("/api/movies?limit=100")["movies"]

    def stop(self):
        started = time.monotonic()
        docker("stop", "--time", "20", self.name)
        took = time.monotonic() - started
        code = docker("inspect", "-f", "{{.State.ExitCode}}", self.name)
        assert code == "0" and took < 10, f"stopped with {code} after {took:.1f} s"

    def remove(self):
        docker("rm", "-f", "-v", self.name, check=False)


def make_media(image, platform, media):
    """Four short videos, one with sound and a subtitle inside and a GBK subtitle beside it."""
    (media / "subtitle.srt").write_text("1\n00:00:00,000 --> 00:00:04,000\nembedded\n")
    first, *others = (f"/media/{video}" for video in VIDEOS)
    for video in VIDEOS:
        (media / video).parent.mkdir(parents=True, exist_ok=True)
    make = (
        "ffmpeg -v error -f lavfi -i testsrc2=size=640x360:rate=24:duration=40 -f lavfi "
        "-i sine=duration=40 -i /media/subtitle.srt -map 0 -map 1 -map 2 -c:v libx264 "
        '-preset ultrafast -c:a aac -c:s srt "$0" && for copy; do cp "$0" "$copy"; done'
    )
    docker(
        "run", "--rm", *platform, "--user", "0", "--network", "none", "-v", f"{media}:/media",
        "--entrypoint", "sh", image, "-c", make, first, *others,
    )  # fmt: skip
    text = "1\n00:00:01,000 --> 00:00:03,000\n字幕测试\n"
    (media / f"{MOVIE}.zh.srt").write_bytes(text.encode("gbk"))


def scan(app):
    """Adds both libraries. Returns the number of the movie the rest is about."""
    libraries = [
        {"media_root": f"/media/{name}", "alias": name, "enabled": True, "scraper": "none"}
        for name in ("movies", "anime")
    ]
    app.json("POST", "/api/setup/save", {"libraries": libraries})
    movies = until("the scan", lambda: len(found := app.movies()) == len(VIDEOS) and found)
    print("  scanned", len(movies), "videos")
    return next(movie["id"] for movie in movies if movie["path"].endswith(f"{MOVIE}.mkv"))


def use(app):
    """The way from an empty data directory to a watched movie."""
    print("  services:", ", ".join(app.is_serving()))
    movie = scan(app)
    assert app.get("/api/folders") and app.get("/api/loose-movies")["movies"]
    assert app.get("/api/search?q=zangsong")["movies"], "pinyin search"

    info = app.get(f"/api/media-info/{movie}")
    assert "h264" in json.dumps(info), info
    status, headers, part = app.send("GET", f"/api/stream/{movie}", headers={"Range": "bytes=100-199"})
    assert status == 206 and len(part) == 100, (status, headers)
    status, _, part = app.send("GET", f"/api/stream/{movie}?transcode=1", limit=65536)
    assert status == 200 and b"ftyp" in part[:64], (status, part[:64])
    tracks = app.get(f"/api/subtitle-tracks/{movie}")
    tracks = tracks["tracks"] if isinstance(tracks, dict) else tracks
    assert len(tracks) == 2, tracks
    path = f"/api/subtitle/{movie}"
    texts = [app.send("GET", f"{path}/{track['index']}")[2].decode() for track in tracks]
    assert any("字幕测试" in text for text in texts), texts
    assert any("embedded" in text for text in texts), texts
    status, headers, still = app.send("GET", f"/api/episode-still/{movie}")
    assert status == 200 and still[:2] == b"\xff\xd8", (status, headers)
    print("  played, transcoded, read both subtitles, took a still")

    watch(app, movie)
    return movie


def loads_pages_at_once(app):
    """Several browsers fetch the scripts and a list together, each over six connections."""
    page = app.send("GET", "/")[2].decode()
    paths = [*re.findall(r'(?:src|href)="(/assets/[^"]+)"', page), "/api/movies?limit=100"]
    assert len(paths) > 1, page
    whole = {path: app.send("GET", path)[2] for path in paths}

    def fetch(path):
        status, headers, body = app.send("GET", path, headers={"Accept-Encoding": "gzip"})
        if headers.get("Content-Encoding") == "gzip":
            body = gzip.decompress(body)
        return None if status == 200 and body == whole[path] else (path, status, len(body))

    with concurrent.futures.ThreadPoolExecutor(12) as browsers:
        failed = [answer for answer in browsers.map(fetch, paths * (120 // len(paths))) if answer]
    assert not failed, f"{len(failed)} requests failed: {failed[:3]}"
    print("  served 12 connections at once")


def watch(app, movie):
    app.json("POST", f"/api/progress/{movie}", {"position": 12.0, "duration": 40.0})
    app.json("POST", f"/api/movies/{movie}/tags", {"tag": "favorite"})


def remembers(app, movie):
    assert len(app.movies()) == len(VIDEOS)
    assert app.get(f"/api/progress/{movie}")["position"] == 12.0
    assert [found["id"] for found in app.get("/api/favorites")["movies"]] == [movie]
    return True


def backs_up(app, movie):
    status, _, backup = app.send("GET", "/api/backup?backup_type=full")
    assert status == 200, backup[:300]
    app.json("POST", f"/api/progress/{movie}", {"position": 3.0, "duration": 40.0})
    boundary = uuid.uuid4().hex
    body = (
        f'--{boundary}\r\nContent-Disposition: form-data; name="file"; '
        'filename="backup.tar.gz"\r\n\r\n'
    ).encode() + backup + f"\r\n--{boundary}--\r\n".encode()
    kind = {"Content-Type": f"multipart/form-data; boundary={boundary}"}
    status, _, answer = app.send("POST", "/api/restore/upload", body, kind)
    assert status == 200, answer
    until("the restored data", lambda: remembers(app, movie))
    print("  backed up and restored")


def try_out(image, platform, title, options, patience=180):
    print(title)
    app = Container(image, options, platform)
    try:
        until("every service", app.is_serving, patience)
        movie = use(app)
        remembers(app, movie)
        loads_pages_at_once(app)
        backs_up(app, movie)
        docker("restart", "--time", "20", app.name)
        app.find_port()
        until("every service after a restart", app.is_serving, 180)
        until("the data after a restart", lambda: remembers(app, movie))
        print("  uses", docker("stats", "--no-stream", "--format", "{{.MemUsage}}", app.name))
        app.stop()
        print("  kept everything across a restart and stopped in time")
    except BaseException:
        print(docker("logs", "--tail", "60", app.name, check=False), file=sys.stderr)
        raise
    finally:
        app.remove()


def switch(python, image, platform, options):
    """The same data directory in the Python version, in this image and in Python again."""
    print("From the Python version to this one and back:")
    token, movie, before = "", None, None
    for version, serving in ((python, "is_answering"), (image, "is_serving"), (python, "is_answering")):
        app = Container(version, options, platform)
        app.token = token
        try:
            until("the service", getattr(app, serving), 180)
            token = app.token
            if movie is None:
                movie = scan(app)
                watch(app, movie)
            until("the data", lambda: remembers(app, movie))
            now = {one["id"]: (one["path"], one["title"], one["tags"]) for one in app.movies()}
            assert before in (None, now), (before, now)
            before = now
            assert app.json("POST", "/api/auth/login", ACCOUNT)["token"]
            docker("stop", "--time", "20", app.name)
        except BaseException:
            print(docker("logs", "--tail", "60", app.name, check=False), file=sys.stderr)
            raise
        finally:
            app.remove()
    print("  kept the account, the sign-in, the movies, the progress and the favourites")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("image")
    parser.add_argument("--platform")
    parser.add_argument("--python")
    args = parser.parse_args()
    platform = ["--platform", args.platform] if args.platform else []
    with tempfile.TemporaryDirectory(prefix="mediatree-image-test-") as folder:
        folder = pathlib.Path(folder)
        folder.chmod(0o755)
        media, data, shared = folder / "media", folder / "data", folder / "shared"
        media.mkdir()
        for writable in (data, shared):
            writable.mkdir()
            writable.chmod(0o777)
        make_media(args.image, platform, media)
        mount = ["-v", f"{media}:/media:ro"]
        try:
            if args.python:
                switch(args.python, args.image, platform,
                       [*mount, "-v", f"{shared}:/app/data", "--user", f"{FOREIGN_UID}:{FOREIGN_UID}"])
            try_out(args.image, platform, "As in docker-compose.example.yml, with a PUID the image does not know, on two processors:",
                    [*mount, "-v", f"{data}:/app/data", "--user", f"{FOREIGN_UID}:{FOREIGN_UID}", "--cpus", "2"])
            try_out(args.image, platform, "With a read-only file system and a named volume:",
                    [*mount, "-v", "/app/data", "--read-only", "--tmpfs", "/tmp", "--cap-drop", "ALL"])
        finally:
            # The containers' files belong to other users.
            docker("run", "--rm", *platform, "--user", "0", "--network", "none", "-v", f"{folder}:/folder",
                   "--entrypoint", "sh", args.image, "-c", "rm -rf /folder/media/* /folder/data /folder/shared", check=False)
    print("The image works.")


if __name__ == "__main__":
    main()
