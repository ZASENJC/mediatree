#!/usr/bin/env python3.11
"""Golden generator for task card B9 (updater and delivery).

Runs the **frozen** Python implementation of

  * ``backend/app/updater.py``            (1953 lines)
  * ``backend/app/routers/update.py``     (69 lines)
  * ``docker/entrypoint.sh``              (142 lines, replayed in Python)

and writes one deterministic JSON document per section plus ``MANIFEST.json``.

Usage
-----
    MT_PARITY_PYTHON=../mediatree-python TZ=UTC python3.11 -I tools/golden/updater_delivery.py \
        --out fixtures/golden/updater_delivery/

Why this card exists
--------------------
The full-image rebuild path destroys and recreates the user's container, so the
compose file and the ``docker run`` script are the two most dangerous pieces of
text the project generates. Both are pure functions of ``docker inspect``
output, which makes them ideal byte-level goldens: the Rust port must produce
the *same characters*, not merely the same flags.

Design rules (see ``docs/rust-refactor/08-verification.md`` §3):

* no network access — every upstream call is patched out;
* no dependence on the local timezone (``TZ=UTC`` is asserted);
* no dependence on the local clock — ``time.time`` is pinned and the shell
  banner timestamp is normalised;
* no ``docker`` binary required — only pure functions are called and the shell
  behaviour section uses a ``docker`` stub on ``PATH``;
* output files are written with ``sort_keys=True``, UTF-8, ``\\n`` newlines.

One external requirement: ``/bin/dash`` must exist. The container-swap script
is a BusyBox/dash script, and two of its historical defects only reproduce
under a POSIX-strict shell (bash silently tolerates both). The script fails
loudly rather than emitting machine-dependent goldens.
"""

from __future__ import annotations

import argparse
import asyncio
import hashlib
import json
import os
import re
import io
import shlex
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
PYTHON_SOURCE = python_source.root()
BACKEND_DIR = PYTHON_SOURCE / "backend"

SCHEMA_VERSION = "mediatree.golden.updater_delivery/1"

#: ``updater.DATA_DIR`` is read from the repo when running outside a container.
#: Pinning it makes ``_helper_log_mount`` machine-independent.
PINNED_DATA_DIR = "/app/data"
#: ``_write_update_status`` stamps ``updated_at = int(time.time())``.
PINNED_NOW = 1700000000

SOURCE_FILES = [
    "backend/app/updater.py",
    "backend/app/routers/update.py",
    "docker/entrypoint.sh",
    "scripts/build-app-package.sh",
    "scripts/push-docker-release.sh",
    "backend/tests/test_docker_update_safety.py",
]

#: The strict shell used for the executable parts of the swap script.
STRICT_SH = "/bin/dash"

UTC_STAMP_RE = re.compile(r"\[\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z\]")


# ── helpers ─────────────────────────────────────────────────────────────────


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _sha256_file(path: Path) -> str:
    return _sha256_bytes(path.read_bytes())


def _write_json(path: Path, payload) -> str:
    text = json.dumps(payload, ensure_ascii=False, indent=1, sort_keys=True)
    data = (text + "\n").encode("utf-8")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return _sha256_bytes(data)


def _text_section(text: str) -> dict:
    return {
        "text": text,
        "sha256": _sha256_bytes(text.encode("utf-8")),
        "chars": len(text),
        "lines": text.splitlines(),
        "line_count": len(text.splitlines()),
    }


def _normalise_stamp(text: str) -> str:
    return UTC_STAMP_RE.sub("[<UTC-TIMESTAMP>]", text)


def _normalise_tmp(text: str, tmp: Path) -> str:
    """Replace a run-specific temp directory with a stable placeholder."""
    for candidate in {str(tmp), str(tmp.resolve())}:
        text = text.replace(candidate, "<TMP>")
    text = re.sub(r"/var/folders/[A-Za-z0-9_/.-]+", "<TMP>", text)
    text = re.sub(r"/private/var/folders/[A-Za-z0-9_/.-]+", "<TMP>", text)
    text = re.sub(r"/tmp/[A-Za-z0-9_.-]{6,}", "<TMP>", text)
    return text


def _load_modules():
    if str(BACKEND_DIR) not in sys.path:
        sys.path.insert(0, str(BACKEND_DIR))
    if sys.version_info < (3, 10):
        raise SystemExit("python3.10+ required")
    from app import updater
    from app.routers import update as update_router

    return updater, update_router


# ── docker inspect scenarios ────────────────────────────────────────────────


def _inspect_payload(**overrides) -> dict:
    """The baseline container from ``docker-compose.example.yml``.

    Kept identical to ``backend/tests/test_docker_update_safety.py`` so the
    golden and the regression test describe the same deployment.
    """
    payload = {
        "Name": "/mediatree",
        "Config": {
            "Env": ["AUTH_USER=admin", "AUTH_PASS=s3cr3t", "TMDB_ACCESS_TOKEN=tok123"],
            "Labels": {"com.docker.compose.project": ""},
            "User": "1000:1000",
            "StopTimeout": 30,
        },
        "HostConfig": {
            "PortBindings": {"80/tcp": [{"HostIp": "", "HostPort": "27580"}]},
            "RestartPolicy": {"Name": "unless-stopped"},
            "Binds": [],
            "NetworkMode": "bridge",
            "Privileged": False,
            "CapAdd": [],
            "SecurityOpt": ["no-new-privileges:true"],
            "GroupAdd": ["video"],
            "Init": True,
            "LogConfig": {"Type": "json-file", "Config": {"max-size": "10m"}},
            "Devices": [
                {"PathOnHost": "/dev/dri", "PathInContainer": "/dev/dri", "CgroupPermissions": "rwm"}
            ],
            "ExtraHosts": ["host.docker.internal:host-gateway"],
        },
        "Mounts": [
            {"Type": "volume", "Name": "mediatree_data", "Destination": "/app/data", "Mode": "z", "RW": True},
            {"Type": "bind", "Source": "/host/movies", "Destination": "/media/movies", "Mode": "ro", "RW": False},
        ],
    }
    payload.update(overrides)
    return payload


def _scenario(
    scenario_id: str,
    note: str,
    *,
    name: str = "mediatree",
    config: dict | None = None,
    host_config: dict | None = None,
    mounts: list | None = None,
) -> dict:
    """Build one inspect scenario as the three raw sections it is assembled from."""
    base = _inspect_payload()
    cfg = dict(base["Config"])
    cfg.update(config or {})
    host = dict(base["HostConfig"])
    host.update(host_config or {})
    return {
        "id": scenario_id,
        "note": note,
        "payload": {
            "Name": name,
            "Config": cfg,
            "HostConfig": host,
            "Mounts": base["Mounts"] if mounts is None else mounts,
        },
    }


def _scenarios() -> list[dict]:
    minimal_host = {
        "PortBindings": {},
        "RestartPolicy": {},
        "NetworkMode": "bridge",
        "Privileged": False,
        "CapAdd": [],
        "SecurityOpt": [],
        "GroupAdd": [],
        "Init": False,
        "LogConfig": {"Type": "json-file", "Config": {}},
        "Devices": [],
        "ExtraHosts": [],
    }
    minimal_cfg = {"Env": ["AUTH_USER=admin", "AUTH_PASS=s3cr3t"], "Labels": {}, "User": "", "StopTimeout": 0}

    return [
        _scenario(
            "S01_bind_only_minimal",
            "Plain docker-run deployment: one read-only media bind, no hardening settings.",
            config=minimal_cfg,
            host_config=minimal_host,
            mounts=[{"Type": "bind", "Source": "/host/movies", "Destination": "/media/movies", "Mode": "ro", "RW": False}],
        ),
        _scenario(
            "S02_named_data_volume",
            "The compose example: data lives on a named volume with SELinux mode z.",
            config={"Labels": {"com.docker.compose.project": "mediatree", "com.docker.compose.service": "mediatree"}},
        ),
        _scenario(
            "S03_mixed_named_and_bind",
            "Several named volumes plus several binds, one rw, one ro, one z.",
            mounts=[
                {"Type": "volume", "Name": "mediatree_data", "Destination": "/app/data", "Mode": "rw", "RW": True},
                {"Type": "volume", "Name": "mediatree_cache", "Destination": "/app/cache", "Mode": "z", "RW": True},
                {"Type": "bind", "Source": "/host/movies", "Destination": "/media/movies", "Mode": "ro", "RW": False},
                {"Type": "bind", "Source": "/host/anime", "Destination": "/media/anime", "Mode": "ro,z", "RW": False},
            ],
        ),
        _scenario(
            "S04_anonymous_volume_skipped",
            "Anonymous volume first, then a real bind: the anonymous one must be dropped.",
            mounts=[
                {"Type": "volume", "Name": "", "Destination": "/app/junk", "Mode": "", "RW": True},
                {"Type": "bind", "Source": "/host/movies", "Destination": "/media/movies", "Mode": "ro", "RW": False},
            ],
        ),
        _scenario(
            "S05_puid_pgid_user",
            "PUID/PGID resolved to a numeric uid:gid by compose interpolation.",
            config={"Labels": {}, "User": "1026:100"},
            host_config={"PortBindings": {"80/tcp": [{"HostIp": "", "HostPort": "27580"}]}},
            mounts=[{"Type": "bind", "Source": "/host/data", "Destination": "/app/data", "Mode": "rw", "RW": True}],
        ),
        _scenario(
            "S06_hardening",
            "no-new-privileges, group_add, init and a stop timeout together.",
            config={"Labels": {"com.docker.compose.project": "mediatree", "com.docker.compose.service": "mediatree"}},
            host_config={"SecurityOpt": ["no-new-privileges:true", "apparmor=docker-default"], "GroupAdd": ["video", "render"]},
        ),
        _scenario(
            "S07_devices",
            "Hardware transcoding device with non-default cgroup permissions.",
            host_config={
                "Devices": [
                    {"PathOnHost": "/dev/dri", "PathInContainer": "/dev/dri", "CgroupPermissions": "rwm"},
                    {"PathOnHost": "/dev/nvidia0", "PathInContainer": "/dev/nvidia0", "CgroupPermissions": "rw"},
                ]
            },
        ),
        _scenario(
            "S08_extra_hosts",
            "extra_hosts entry used for a host-side proxy.",
            host_config={"ExtraHosts": ["host.docker.internal:host-gateway", "proxy.local:10.0.0.7"]},
        ),
        _scenario(
            "S09_log_config_journald",
            "A non json-file driver: both --log-driver and --log-opt are emitted.",
            host_config={"LogConfig": {"Type": "journald", "Config": {"tag": "mediatree", "max-size": "5m"}}},
        ),
        _scenario(
            "S10_log_config_jsonfile_options",
            "json-file WITH options: the driver is skipped for docker run but not for compose.",
            host_config={"LogConfig": {"Type": "json-file", "Config": {"max-size": "10m", "max-file": "3"}}},
        ),
        _scenario(
            "S11_compose_managed_compose_file",
            "Compose-managed container: legacy COMPOSE_FILE env and a /compose.yml mount must both be skipped.",
            config={
                "Env": [
                    "AUTH_PASS=s3cr3t",
                    "COMPOSE_FILE=/tmp/compose.yml",
                    "COMPOSE_PROJECT_NAME=mediatree",
                ],
                "Labels": {"com.docker.compose.project": "mediatree", "com.docker.compose.service": "mediatree"},
            },
            mounts=[
                {"Type": "bind", "Source": "/tmp/compose.yml", "Destination": "/compose.yml", "Mode": "ro", "RW": False},
                {"Type": "bind", "Source": "/host/data", "Destination": "/app/data", "Mode": "rw", "RW": True},
            ],
        ),
        _scenario(
            "S12_plain_run_flags",
            "Privileged with extra capabilities and host networking.",
            config={"Labels": {}},
            host_config={
                "Privileged": True,
                "CapAdd": ["SYS_ADMIN", "NET_ADMIN"],
                "NetworkMode": "host",
                "PortBindings": {},
            },
        ),
        _scenario(
            "S13_restart_policy_only",
            "No ports at all, restart always: the compose file must not emit an empty ports block.",
            host_config={"RestartPolicy": {"Name": "always"}, "PortBindings": {}},
        ),
        _scenario(
            "S14_ports_multi_binding",
            "Two host bindings for the same container port plus a UDP port and a bound host IP.",
            host_config={
                "PortBindings": {
                    "80/tcp": [
                        {"HostIp": "", "HostPort": "27580"},
                        {"HostIp": "127.0.0.1", "HostPort": "27581"},
                    ],
                    "9000/udp": [{"HostIp": "", "HostPort": "9000"}],
                }
            },
        ),
        _scenario(
            "S15_ipv6_host_ip",
            "IPv6 host address in a port binding.",
            host_config={"PortBindings": {"80/tcp": [{"HostIp": "::1", "HostPort": "27580"}]}},
        ),
        _scenario(
            "S16_group_add_numeric",
            "Numeric group ids instead of names (docker inspect returns them as numbers).",
            host_config={"GroupAdd": [44, 109]},
        ),
        _scenario(
            "S17_secrets_with_specials",
            "Secrets that break naive quoting: space, semicolon, quotes, dollar and backslash.",
            config={
                "Env": [
                    "AUTH_USER=admin",
                    'AUTH_PASS=Cor rect;horse',
                    'TMDB_ACCESS_TOKEN=a$b`c\\d"e',
                    "PUID=1000",
                    "PGID=1000",
                ],
                "Labels": {},
            },
        ),
        _scenario(
            "S18_quotes_in_mount_and_hosts",
            "Quotes and spaces inside mount paths and extra_hosts values.",
            mounts=[
                {"Type": "bind", "Source": '/host/My "Movies"', "Destination": "/media/movies", "Mode": "ro", "RW": False},
            ],
            host_config={"ExtraHosts": ['weird"host:1.2.3.4']},
        ),
        _scenario(
            "S19_unnamed_container",
            "No container name at all: compose falls back to the service name, run omits --name.",
            name="",
            config={"Labels": {}, "User": ""},
        ),
        _scenario(
            "S20_stop_timeout_zero_and_empty_logconfig",
            "Zero stop timeout and an empty log driver: nothing must be emitted for either.",
            config={"Labels": {}, "StopTimeout": 0},
            host_config={"LogConfig": {}},
        ),
        _scenario(
            "S21_mount_without_destination",
            "A mount whose Destination is empty is dropped; a /compose.yml mount is dropped too.",
            mounts=[
                {"Type": "bind", "Source": "/host/orphan", "Destination": "", "Mode": "", "RW": True},
                {"Type": "volume", "Name": "mediatree_data", "Destination": "/app/data", "Mode": "rw", "RW": True},
                {"Type": "bind", "Source": "/tmp/c.yml", "Destination": "/compose.yml", "Mode": "ro", "RW": False},
                {"Type": "tmpfs", "Destination": "/tmp/scratch", "Mode": "", "RW": True},
            ],
        ),
    ]


def _inspect(updater, payload, container_id: str = "mediatree"):
    with patch.object(
        updater.subprocess,
        "run",
        return_value=SimpleNamespace(returncode=0, stdout=json.dumps([payload])),
    ):
        return updater._inspect_container_config(container_id)


# ── sections, part 1: version baseline ──────────────────────────────────────


def build_constants_section(updater) -> dict:
    return {
        "schema": SCHEMA_VERSION,
        "constants": {
            "GITHUB_REPO": updater.GITHUB_REPO,
            "GITHUB_API": updater.GITHUB_API,
            "DOCKERHUB_TAGS_API": updater.DOCKERHUB_TAGS_API,
            "DOCKERHUB_LATEST_TAG_API": updater.DOCKERHUB_LATEST_TAG_API,
            "DOCKER_REGISTRY_TOKEN_API": updater.DOCKER_REGISTRY_TOKEN_API,
            "DOCKER_REGISTRY_API": updater.DOCKER_REGISTRY_API,
            "DOCKER_REPOSITORY": updater.DOCKER_REPOSITORY,
            "BASE_API_VERSION": updater.BASE_API_VERSION,
            "HELPER_LOG_MOUNT_TARGET": updater.HELPER_LOG_MOUNT_TARGET,
            "_PREV_CONTAINER_SUFFIX": updater._PREV_CONTAINER_SUFFIX,
            "_CONTAINER_SETTLE_SECONDS": updater._CONTAINER_SETTLE_SECONDS,
            "_FORBIDDEN_CHARS": sorted(updater._FORBIDDEN_CHARS),
            "_SENSITIVE_ENV_MARKERS": list(updater._SENSITIVE_ENV_MARKERS),
            "_DOCKER_VERSION_LABELS": list(updater._DOCKER_VERSION_LABELS),
            "_DOCKER_MANIFEST_ACCEPT": updater._DOCKER_MANIFEST_ACCEPT,
            "_APP_PACKAGE_DIR_RE": updater._APP_PACKAGE_DIR_RE.pattern,
            "MEDIATREE_BASE_DIR_default": "/opt/mediatree/base",
            "DATA_DIR_pinned_for_golden": PINNED_DATA_DIR,
        },
        "forbidden_version_chars": _forbidden_char_matrix(updater),
        "sensitive_key_matrix": _sensitive_key_matrix(updater),
    }


def _forbidden_char_matrix(updater) -> list[dict]:
    results = []
    for char in [";", "&", "|", "$", "`", "\\", "\n", "\r"]:
        value = f"1.2.0{char}x"
        results.append({"version": value, "forbidden": True})
    for value in ["1.2.03", "v1.2.03", "1.2.03-beta.1", "1.2.03_test"]:
        results.append({"version": value, "forbidden": False})
    return results


def _sensitive_key_matrix(updater) -> list[dict]:
    keys = [
        "AUTH_PASS",
        "auth_pass",
        "TMDB_ACCESS_TOKEN",
        "TMDB_API_KEY",
        "MEDIATREE_MEDIA_TOKEN_SECRET",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_ACCESS_KEY_ID",
        "PRIVATE_KEY_PATH",
        "AUTH_USER",
        "PUID",
        "PGID",
        "PORT",
        "MEDIA_ROOT",
        "COMPOSE_FILE",
        "update_check_enabled",
        "",
    ]
    return [{"key": key, "sensitive": updater._is_sensitive_key(key)} for key in keys]


def build_version_cmp_section(updater) -> dict:
    values = [
        "1.1.01",
        "v1.1.01",
        "V1.1.01",
        "1.1.1",
        "1.1",
        "1",
        "1.2.00",
        "1.10.0",
        "2.0.0",
        "1.0.08",
        "1.0.09",
        "1.2.3-beta.1",
        "1.2.3.4",
        " 1.0.4 ",
        "01.02.03",
        "unknown",
        "",
        "latest",
        "1.2.x",
        "v",
        "10.0.0",
        "9.99.99",
    ]
    matrix = [{"input": value, "normalized": list(updater._normalize_version(value))} for value in values]
    # ordering pairs used by the three call sites:
    # get_version_state (base vs runtime), get_available_versions (has_update),
    # mark_update_success_after_restart (landed vs target).
    pairs = [
        ("1.0.04", "1.0.03"),
        ("1.0.03", "1.0.03"),
        ("1.0.03", "1.0.04"),
        ("1.0.09", "1.0.08"),
        ("1.0.08", "1.0.09"),
        ("unknown", "1.2.00"),
        ("1.2.00", "unknown"),
        ("1.2.3-beta", "1.2.3"),
        # tuple-length boundary: (1, 1) and (1, 1, 0) are NOT equal
        ("1.1", "1.1.0"),
        ("1.1.0", "1.1"),
        ("1.2.3.4", "1.2.3"),
        ("1.2.x", "1.2.0"),
    ]
    return {
        "schema": SCHEMA_VERSION,
        "normalize": matrix,
        "comparisons": [
            {
                "left": left,
                "right": right,
                "left_norm": list(updater._normalize_version(left)),
                "right_norm": list(updater._normalize_version(right)),
                "lt": updater._normalize_version(left) < updater._normalize_version(right),
                "gt": updater._normalize_version(left) > updater._normalize_version(right),
                "eq": updater._normalize_version(left) == updater._normalize_version(right),
            }
            for left, right in pairs
        ],
        "unparseable_sentinel": list(updater._normalize_version("unknown")),
    }


def build_version_state_section(updater) -> dict:
    cases = [
        ("base_equal", "1.1.01", "1.1.01", "base"),
        ("overlay_newer", "1.1.02", "1.1.01", "app-package"),
        ("overlay_outdated", "1.1.01", "1.1.02", "app-package"),
        ("image_newer_than_overlay", "1.0.03", "1.0.04", "app-package"),
        ("docker_image_source", "1.1.01", "1.1.01", "docker-image"),
        ("unknown_base", "1.1.01", "unknown", "base"),
        ("unknown_runtime", "unknown", "1.1.01", "base"),
        ("both_unknown", "unknown", "unknown", "base"),
    ]
    results = []
    for case_id, runtime, base, source in cases:
        with patch.object(updater, "get_current_version", return_value=runtime), \
                patch.object(updater, "get_base_version", return_value=base), \
                patch.object(updater, "get_current_source", return_value=source):
            state = updater.get_version_state()
        results.append({"case": case_id, "runtime": runtime, "base": base, "source": source, "state": state})
    return {"schema": SCHEMA_VERSION, "cases": results}


def _release_entry(version: str, *, update_type: str = "app-package", requires: bool = False,
                   reason: str = "", display: str | None = None, size: int = 1024,
                   required_image_version: str = "") -> dict:
    return {
        "version": version,
        "display_version": display if display is not None else f"v{version}",
        "published_at": "2026-06-08T00:00:00Z",
        "html_url": f"https://example.invalid/release/{version}",
        "source": "github-release",
        "update_type": update_type,
        "size": size,
        "requires_image_update": requires,
        "required_image_version": required_image_version,
        "reason": reason,
    }


def build_available_versions_section(updater) -> dict:
    base_state = {
        "current_version": "1.1.01",
        "runtime_version": "1.1.01",
        "current_source": "base",
        "base_version": "1.1.01",
        "effective_version": "1.1.01",
        "overlay_active": False,
        "overlay_is_outdated": False,
        "status_note": "当前已更新到 1.1.01。",
    }

    def state(**overrides):
        merged = dict(base_state)
        merged.update(overrides)
        return merged

    cases = []

    async def run(case_id: str, entries, version_state, *, include_registry_sync=False,
                  dockerhub_latest=None, note=""):
        release_list = [{"version": entry["version"], "display_version": entry["display_version"],
                         "name": entry["display_version"], "published_at": entry["published_at"],
                         "html_url": entry["html_url"], "body": "", "source": "github", "assets": []}
                        for entry in entries]
        with patch.object(updater, "get_version_state", return_value=version_state), \
                patch.object(updater, "fetch_github_releases", AsyncMock(return_value=release_list)), \
                patch.object(updater, "_build_release_entry", AsyncMock(side_effect=list(entries))), \
                patch.object(updater, "fetch_dockerhub_latest_baseline", AsyncMock(return_value=dockerhub_latest)):
            result = await updater.get_available_versions(include_registry_sync=include_registry_sync)
        cases.append({"case": case_id, "note": note, "entries": entries,
                      "version_state": version_state, "include_registry_sync": include_registry_sync,
                      "dockerhub_latest": dockerhub_latest, "result": result})

    # 1. no releases at all
    asyncio.run(run("no_releases", [], state()))

    # 2. app-package release newer than the installed version
    asyncio.run(run("app_package_newer", [_release_entry("1.1.02")], state(),
                    note="has_update=True, versions has one entry"))

    # 3. only older releases
    asyncio.run(run("older_only", [_release_entry("1.1.00")], state()))

    # 4. latest release already installed (equal version) -> has_update False
    asyncio.run(run("equal_version", [_release_entry("1.1.01")], state()))

    # 5. image-gated release blocks an app-package jump across it
    asyncio.run(run(
        "image_gate_blocks",
        [
            _release_entry("1.1.03"),
            _release_entry("1.1.02", update_type="docker-image-required", requires=True,
                           reason="本版本需要完整 Docker 镜像更新。"),
        ],
        state(),
        note="1.1.03 is gated because 1.1.02 must be delivered as an image",
    ))

    # 6. base version high enough: the gate does not apply
    asyncio.run(run(
        "image_gate_already_crossed",
        [
            _release_entry("1.1.03"),
            _release_entry("1.1.02", update_type="docker-image-required", requires=True,
                           reason="本版本需要完整 Docker 镜像更新。"),
        ],
        state(base_version="1.1.02", current_version="1.1.02", effective_version="1.1.02",
              status_note="当前已更新到 1.1.02。"),
    ))

    # 7. registry sync requested but the release is image-required -> no DockerHub probe
    asyncio.run(run(
        "registry_sync_skipped_when_image_required",
        [_release_entry("1.1.03", update_type="docker-image-required", requires=True)],
        state(),
        include_registry_sync=True,
        dockerhub_latest={"version": "1.1.05"},
    ))

    # 8. DockerHub latest lags the app-package release -> warning (version evidence)
    asyncio.run(run(
        "registry_sync_lags_by_version",
        [_release_entry("1.1.05")],
        state(),
        include_registry_sync=True,
        dockerhub_latest={
            "version": "1.1.03",
            "display_version": "latest",
            "published_at": "2026-06-01T00:00:00Z",
            "html_url": "https://hub.docker.com/r/zasenjc/mediatree/tags?name=latest",
            "source": "dockerhub-latest",
            "status": "ok",
            "reason": "",
        },
        note="warning.evidence == 'version'",
    ))

    # 9. same version, DockerHub timestamp older -> no warning
    asyncio.run(run(
        "registry_sync_in_sync",
        [_release_entry("1.1.05")],
        state(),
        include_registry_sync=True,
        dockerhub_latest={
            "version": "1.1.05",
            "display_version": "latest",
            "published_at": "2026-06-08T00:00:00Z",
            "html_url": "https://hub.docker.com/r/zasenjc/mediatree/tags?name=latest",
            "source": "dockerhub-latest",
            "status": "ok",
            "reason": "",
        },
    ))

    # 10. DockerHub reports no version -> timestamp fallback, image timestamp newer
    asyncio.run(run(
        "registry_sync_no_version_timestamp_evidence",
        [_release_entry("1.1.05")],
        state(),
        include_registry_sync=True,
        dockerhub_latest={
            "version": "",
            "display_version": "latest",
            "published_at": "2026-06-09T00:00:00Z",
            "html_url": "https://hub.docker.com/r/zasenjc/mediatree/tags?name=latest",
            "source": "dockerhub-latest",
            "status": "unknown",
            "reason": "DockerHub latest 镜像未提供版本基线 label。",
        },
        note="warns on timestamps and renders 未知基线",
    ))

    return {"schema": SCHEMA_VERSION, "cases": cases}


def build_release_entry_section(updater) -> dict:
    release = {
        "version": "1.1.02",
        "display_version": "v1.1.02",
        "name": "v1.1.02",
        "published_at": "2026-06-08T00:00:00Z",
        "html_url": "https://example.invalid/release/1.1.02",
        "body": "notes",
        "source": "github",
        "assets": [
            {"name": "mediatree-app-1.1.02.tar.gz", "browser_download_url": "https://example.invalid/a.tar.gz", "size": 4096},
            {"name": "mediatree-app-1.1.02.manifest.json", "browser_download_url": "https://example.invalid/a.manifest.json"},
            {"name": "mediatree-app-1.1.02.sha256", "browser_download_url": "https://example.invalid/a.sha256"},
        ],
    }

    cases = []

    async def run(case_id: str, assets, manifest, *, fetch_error: str = "", note: str = ""):
        rel = dict(release)
        rel["assets"] = assets

        async def fake_fetch(url: str) -> dict:
            if fetch_error:
                raise RuntimeError(fetch_error)
            return manifest

        with patch.object(updater, "_fetch_json_url", AsyncMock(side_effect=fake_fetch)):
            entry = await updater._build_release_entry(rel)
        cases.append({"case": case_id, "note": note, "assets": assets, "manifest": manifest,
                      "fetch_error": fetch_error, "entry": entry})

    good_assets = release["assets"]
    asyncio.run(run("app_package", good_assets,
                    {"version": "1.1.02", "base_api": 1, "requires_image_update": False,
                     "reason": "应用包级更新；不需要完整 Docker 镜像更新。", "sha256": "a" * 64, "size": 4096}))
    asyncio.run(run("requires_image", good_assets,
                    {"version": "1.1.02", "base_api": 1, "requires_image_update": True,
                     "reason": "本版本需要完整 Docker 镜像更新。", "sha256": "b" * 64, "size": 4096}))
    asyncio.run(run("base_api_too_high", good_assets,
                    {"version": "1.1.02", "base_api": 2, "requires_image_update": False},
                    note="reason is overwritten by the base_api gate"))
    asyncio.run(run("no_archive_asset", [good_assets[1], good_assets[2]],
                    {"version": "1.1.02", "base_api": 1, "requires_image_update": False}))
    asyncio.run(run("no_manifest_asset", [good_assets[0]], {},
                    note="manifest missing -> requires_image_update True with 此版本没有应用包产物"))
    asyncio.run(run("manifest_fetch_error", good_assets, {},
                    fetch_error="404 Client Error"))
    asyncio.run(run("manifest_without_reason", good_assets,
                    {"version": "1.1.02", "base_api": 1, "requires_image_update": False},
                    note="empty reason string"))

    public = [
        _release_entry("1.1.02"),
        _release_entry("1.1.02", update_type="docker-image-required", requires=True,
                       reason="本版本需要完整 Docker 镜像更新。"),
        {"version": "1.1.02"},
    ]
    return {
        "schema": SCHEMA_VERSION,
        "cases": cases,
        "public_release_entry": [
            {"input": entry, "output": updater._public_release_entry(entry)} for entry in public
        ],
    }


# ── sections, part 2: redaction and logging ─────────────────────────────────


def build_redaction_section(updater) -> dict:
    args = [
        "AUTH_USER=admin",
        "AUTH_PASS=s3cr3t",
        "AUTH_PASS=Cor rect;horse",
        "AUTH_PASS=",
        "AUTH_PASS",
        "TMDB_ACCESS_TOKEN=tok123",
        "MEDIATREE_MEDIA_TOKEN_SECRET=abcdef",
        "PUID=1000",
        "PGID=1000",
        "PORT=80",
        "noequals",
        "=leading",
        "AUTH=a=b",
    ]
    texts = [
        "AUTH_PASS=s3cr3t",
        "AUTH_PASS=s3cr3t TMDB_ACCESS_TOKEN=tok123",
        "docker run -e AUTH_PASS=s3cr3t -e PORT=80",
        'AUTH_PASS="quoted value"',
        "AUTH_PASS='single quoted'",
        "AUTH_PASS=Cor rect;horse",
        "AUTH_PASS=;leadsemi",
        "AUTH_PASS=trailing,",
        "AUTH_PASS=",
        "PUID=1000 AUTH_PASS=x",
        "no sensitive values here",
        "AUTH_PASS=***",
        "AUTH_PASS=secret-with-dash",
        "AUTH_USER=admin AUTH_PASS=admin",
    ]
    logs = [
        "AUTH_PASS=s3cr3t",
        "$ " + updater._format_command_for_logs(["docker", "run", "-d", "-e", "AUTH_PASS=s3cr3t"]),
        "普通日志行",
    ]
    long_logs = [f"AUTH_PASS=secret{i}" for i in range(130)]
    return {
        "schema": SCHEMA_VERSION,
        "redact_arg": [{"input": arg, "output": updater._redact_arg(arg)} for arg in args],
        "redact_text": [{"input": text, "output": updater._redact_text(text)} for text in texts],
        "format_command_for_logs": [
            {"input": ["docker", "run", "-d", "-e", "AUTH_PASS=s3cr3t", "-e", "PORT=80"],
             "output": updater._format_command_for_logs(
                 ["docker", "run", "-d", "-e", "AUTH_PASS=s3cr3t", "-e", "PORT=80"])},
            {"input": ["docker", "pull", "zasenjc/mediatree:1.1.02"],
             "output": updater._format_command_for_logs(["docker", "pull", "zasenjc/mediatree:1.1.02"])},
        ],
        "redact_logs": [{"input": logs, "output": updater._redact_logs(logs)}],
        "trim_update_logs": {
            "limit_default": 120,
            "input_count": len(long_logs),
            "output": updater._trim_update_logs(long_logs),
            "output_count": len(updater._trim_update_logs(long_logs)),
        },
        "format_helper_command_for_logs": {
            "run_helper": updater._format_helper_command_for_logs(
                ["docker", "run", "--rm", "-v", "/var/run/docker.sock:/var/run/docker.sock",
                 "docker:cli", "sh", "-c", "AUTH_PASS=s3cr3t had_prev=0"]),
            "compose_helper": updater._format_helper_command_for_logs(
                ["docker", "run", "--rm", "-v", "/var/run/docker.sock:/var/run/docker.sock",
                 "-i", "docker:cli", "sh", "-c", "cat > /tmp/c.yml"]),
            "no_dash_c": updater._format_helper_command_for_logs(["docker", "ps"]),
            "empty": updater._format_helper_command_for_logs([]),
        },
    }


def build_status_contract_section(updater, api_version_router) -> dict:
    """``data/updates/status.json`` payload, ``/api/version`` and restart marking."""
    return {
        "schema": SCHEMA_VERSION,
        "status_payload": _status_payload_matrix(updater),
        "get_update_status": _get_update_status_matrix(updater),
        "mark_update_success_after_restart": _mark_success_matrix(updater),
        "api_version_response": _api_version_matrix(api_version_router),
        "cleanup": _cleanup_matrix(updater),
    }


def _sandbox(updater):
    tmp = tempfile.TemporaryDirectory()
    root = Path(tmp.name)
    releases = root / "releases"
    updates = root / "updates"
    base = root / "base"
    releases.mkdir(parents=True)
    updates.mkdir(parents=True)
    base.mkdir(parents=True)
    patches = [
        patch.object(updater, "RELEASES_DIR", releases),
        patch.object(updater, "UPDATES_DIR", updates),
        patch.object(updater, "UPDATE_STATUS_FILE", updates / "status.json"),
        patch.object(updater, "BASE_APP_DIR", base),
    ]
    for item in patches:
        item.start()
    return tmp, root, patches


def _make_app(root: Path, version: str, *, valid: bool = True) -> None:
    app_dir = root / "releases" / version
    (app_dir / "app").mkdir(parents=True, exist_ok=True)
    (app_dir / "frontend" / "dist").mkdir(parents=True, exist_ok=True)
    if valid:
        (app_dir / "app" / "main.py").write_text("app = None\n", encoding="utf-8")
        (app_dir / "frontend" / "dist" / "index.html").write_text("<html></html>\n", encoding="utf-8")
    (app_dir / "VERSION").write_text(f"{version}\n", encoding="utf-8")


def _status_payload_matrix(updater) -> list[dict]:
    tmp, root, patches = _sandbox(updater)
    results = []
    try:
        _make_app(root, "1.1.00")
        _make_app(root, "1.1.01")
        with patch.object(updater.time, "time", return_value=PINNED_NOW):
            idle = updater._write_update_status("idle", message="")
            results.append({"case": "idle", "payload": idle,
                            "file_text": (root / "updates" / "status.json").read_text(encoding="utf-8"),
                            "file_keys": list(idle.keys())})
            (root / "releases" / "previous").write_text("1.1.00\n", encoding="utf-8")
            (root / "releases" / "current").write_text("1.1.01\n", encoding="utf-8")
            downloading = updater._write_update_status(
                "downloading", "1.1.02", 1024, 4096, "正在下载应用包...", update_type="app-package"
            )
            results.append({"case": "downloading_app_package", "payload": downloading,
                            "file_text": (root / "updates" / "status.json").read_text(encoding="utf-8"),
                            "file_keys": list(downloading.keys())})
            restarting = updater._write_update_status(
                "restarting", "1.1.02", message="更新成功，正在重启服务...",
                update_type="app-package", logs=["$ docker run -e AUTH_PASS=***"],
            )
            results.append({"case": "restarting_keeps_logs", "payload": restarting,
                            "file_text": (root / "updates" / "status.json").read_text(encoding="utf-8"),
                            "file_keys": list(restarting.keys())})
            # an idle write must wipe the accumulated logs
            reset = updater._write_update_status("idle", message="")
            results.append({"case": "idle_wipes_logs", "payload": reset,
                            "file_text": (root / "updates" / "status.json").read_text(encoding="utf-8"),
                            "file_keys": list(reset.keys())})
    finally:
        for item in patches:
            item.stop()
        tmp.cleanup()
    return results


def _get_update_status_matrix(updater) -> list[dict]:
    cases = [
        ("no_file", None, "idle", ""),
        ("error_for_old_version_stale", {
            "status": "error", "version": "1.0.04", "downloaded": 0, "total": 0,
            "message": "Docker CLI not found in container.", "update_type": "docker-image",
            "logs": ["Docker CLI not found in container."],
        }, "success", "1.0.04"),
        ("error_for_newer_version_kept", {
            "status": "error", "version": "1.1.09", "downloaded": 0, "total": 0,
            "message": "镜像拉取失败: timeout", "update_type": "docker-image",
            "logs": ["镜像拉取失败: timeout"],
        }, "error", "1.1.09"),
        ("downloading_is_returned_verbatim", {
            "status": "downloading", "version": "1.1.02", "downloaded": 10, "total": 20,
            "message": "正在下载应用包...", "update_type": "app-package", "logs": [],
        }, "downloading", "1.1.02"),
        ("corrupt_file_falls_back_to_idle", "__CORRUPT__", "idle", ""),
    ]
    results = []
    for case_id, payload, expected_status, expected_version in cases:
        tmp, root, patches = _sandbox(updater)
        try:
            status_file = root / "updates" / "status.json"
            if payload == "__CORRUPT__":
                status_file.write_text("{not json", encoding="utf-8")
            elif payload is not None:
                status_file.write_text(json.dumps(payload), encoding="utf-8")
            with patch.object(updater, "get_version_state", return_value={"current_version": "1.0.04"}), \
                    patch.object(updater.time, "time", return_value=PINNED_NOW):
                status = updater.get_update_status()
            results.append({"case": case_id, "input": payload, "status": status,
                            "status_name": status.get("status"),
                            "version": status.get("version", ""),
                            "expected_status": expected_status,
                            "expected_version": expected_version,
                            "file_text": status_file.read_text(encoding="utf-8")})
        finally:
            for item in patches:
                item.stop()
            tmp.cleanup()
    return results


def _mark_success_matrix(updater) -> list[dict]:
    cases = [
        ("app_package_success", "app-package", "1.1.02", "1.1.02", "1.1.02"),
        ("docker_image_success", "docker-image", "1.2.00", "1.2.00", "1.1.01"),
        ("docker_image_rolled_back", "docker-image", "1.2.00", "1.1.01", "1.1.01"),
        ("docker_image_unknown_version", "docker-image", "1.2.00", "unknown", "unknown"),
        ("docker_image_stale_overlay", "docker-image", "1.2.00", "1.2.00", "1.1.01"),
        ("not_restarting_status_untouched", None, None, None, None),
    ]
    results = []
    for case_id, update_type, target, effective, runtime in cases:
        tmp, root, patches = _sandbox(updater)
        try:
            status_file = root / "updates" / "status.json"
            if update_type is None:
                payload = {"status": "success", "version": "1.1.01", "message": "更新已完成。",
                           "update_type": "app-package", "logs": []}
            else:
                payload = {"status": "restarting", "version": target, "downloaded": 0, "total": 0,
                           "message": "正在执行 Docker 镜像更新，服务将短暂重启...",
                           "update_type": update_type,
                           "logs": ["$ docker run --rm docker:cli sh -c '<helper script>'"]}
            status_file.write_text(json.dumps(payload), encoding="utf-8")
            with patch.object(updater, "get_current_version", return_value=runtime), \
                    patch.object(updater, "get_version_state",
                                 return_value={"current_version": effective}), \
                    patch.object(updater.time, "time", return_value=PINNED_NOW):
                updater.mark_update_success_after_restart()
            results.append({"case": case_id, "update_type": update_type, "target": target,
                            "effective": effective, "runtime": runtime,
                            "status": json.loads(status_file.read_text(encoding="utf-8")),
                            "file_text": status_file.read_text(encoding="utf-8")})
        finally:
            for item in patches:
                item.stop()
            tmp.cleanup()
    return results


def _api_version_matrix(update_router) -> dict:
    states = [
        {
            "current_version": "1.0.04",
            "runtime_version": "1.0.03",
            "current_source": "app-package",
            "base_version": "1.0.04",
            "effective_version": "1.0.04",
            "overlay_active": True,
            "overlay_is_outdated": True,
            "status_note": "当前已更新到 1.0.04。运行中的应用包仍是 1.0.03，镜像内置版本是 1.0.04。",
        },
        {
            "current_version": "1.1.01",
            "runtime_version": "1.1.01",
            "current_source": "base",
            "base_version": "1.1.01",
            "effective_version": "1.1.01",
            "overlay_active": False,
            "overlay_is_outdated": False,
            "status_note": "当前已更新到 1.1.01。",
        },
    ]
    results = []
    for state in states:
        with patch.object(update_router, "get_version_state", return_value=state):
            response = asyncio.run(update_router.api_version())
        results.append({"state": state, "response": response, "keys": list(response.keys()),
                        "keys_sorted": sorted(response.keys())})
    # router-side error mapping for /api/update/*
    router_errors = []

    async def perform_raises(exc):
        with patch.object(update_router, "perform_update", AsyncMock(side_effect=exc)):
            try:
                await update_router.api_update_perform({"version": "1.1.02"})
                return {"raised": None}
            except Exception as error:  # noqa: BLE001 - recording the type is the point
                return {"raised": type(error).__name__,
                        "status_code": getattr(error, "status_code", None),
                        "detail": getattr(error, "detail", None)}

    async def perform_returns(result):
        with patch.object(update_router, "perform_update", AsyncMock(return_value=result)):
            try:
                return {"returned": await update_router.api_update_perform({"version": "1.1.02"})}
            except Exception as error:  # noqa: BLE001
                return {"raised": type(error).__name__,
                        "status_code": getattr(error, "status_code", None),
                        "detail": getattr(error, "detail", None)}

    router_errors.append({"case": "missing_version", "result": asyncio.run(_perform_missing_version(update_router))})
    router_errors.append({"case": "ok", "result": asyncio.run(perform_returns(
        {"ok": True, "message": "已安装应用包 1.1.02，服务正在重启...", "version": "1.1.02",
         "update_type": "app-package"}))})
    router_errors.append({"case": "not_ok_becomes_500", "result": asyncio.run(perform_returns(
        {"ok": False, "error": "应用包 sha256 校验失败。"}))})
    router_errors.append({"case": "not_ok_with_image_flag", "result": asyncio.run(perform_returns(
        {"ok": False, "error": "该版本需要完整镜像更新。", "requires_image_update": True}))})
    router_errors.append({"case": "upstream_unreachable_httpx_error", "result": asyncio.run(
        perform_raises(RuntimeError("network down")))})

    rollback_errors = []

    async def rollback_returns(result):
        with patch.object(update_router, "rollback_app_package", AsyncMock(return_value=result)):
            try:
                return {"returned": await update_router.api_update_rollback()}
            except Exception as error:  # noqa: BLE001
                return {"raised": type(error).__name__,
                        "status_code": getattr(error, "status_code", None),
                        "detail": getattr(error, "detail", None)}

    rollback_errors.append({"case": "ok", "result": asyncio.run(rollback_returns(
        {"ok": True, "message": "已回滚到 1.1.01，服务正在重启...", "version": "1.1.01"}))})
    rollback_errors.append({"case": "no_previous_becomes_400", "result": asyncio.run(rollback_returns(
        {"ok": False, "error": "没有可回滚的上一版本。"}))})

    return {"cases": results, "perform_router": router_errors, "rollback_router": rollback_errors}


async def _perform_missing_version(update_router):
    async def fake(version, mode="auto"):
        return {"ok": True}

    with patch.object(update_router, "perform_update", AsyncMock(side_effect=fake)):
        try:
            await update_router.api_update_perform({})
            return {"raised": None}
        except Exception as error:  # noqa: BLE001
            return {"raised": type(error).__name__,
                    "status_code": getattr(error, "status_code", None),
                    "detail": getattr(error, "detail", None)}


def _cleanup_matrix(updater) -> list[dict]:
    cases = [
        ("keeps_current_and_previous", ["1.1.00", "1.1.01", "1.1.02", "1.1.03"], "1.1.03", "1.1.02", "1.1.03"),
        ("no_previous_pointer", ["1.1.01", "1.1.02"], "1.1.02", None, "1.1.02"),
        ("previous_is_base", ["1.1.01", "1.1.02"], "1.1.02", "__base__", "1.1.02"),
        ("previous_invalid_dir", ["1.1.01", "1.1.02"], "1.1.02", "1.1.00", "1.1.02"),
        ("staging_dirs_always_removed", ["1.1.02"], "1.1.02", None, "1.1.03"),
        ("current_pointer_missing", ["1.1.01", "1.1.02"], None, None, "1.1.02"),
    ]
    results = []
    for case_id, versions, current, previous, reported in cases:
        tmp, root, patches = _sandbox(updater)
        try:
            for version in versions:
                _make_app(root, version)
                (root / "updates" / f"mediatree-app-{version}.tar.gz").write_bytes(b"archive")
            (root / "releases" / "1.1.09.staging").mkdir()
            (root / "releases" / "manual-notes").mkdir()
            if current:
                (root / "releases" / "current").write_text(f"{current}\n", encoding="utf-8")
            if previous:
                (root / "releases" / "previous").write_text(f"{previous}\n", encoding="utf-8")
            removed = updater._cleanup_old_app_packages(reported)
            results.append({
                "case": case_id,
                "releases_before": versions,
                "current": current,
                "previous": previous,
                "reported_version": reported,
                "removed": removed,
                "remaining_release_dirs": sorted(p.name for p in (root / "releases").iterdir()),
                "remaining_archives": sorted(p.name for p in (root / "updates").glob("mediatree-app-*.tar.gz")),
                "can_rollback": updater.can_rollback(),
                "rollback_version": updater._get_rollback_version(),
            })
        finally:
            for item in patches:
                item.stop()
            tmp.cleanup()
    return results


# ── sections, part 3: docker replay ─────────────────────────────────────────


def build_inspect_section(updater, scenarios: list[dict]) -> dict:
    results = []
    for scenario in scenarios:
        config = _inspect(updater, scenario["payload"])
        results.append({
            "scenario": scenario["id"],
            "note": scenario["note"],
            "payload": scenario["payload"],
            "config": config,
        })
    failures = []
    failure_payloads = [
        ("returncode_nonzero", SimpleNamespace(returncode=1, stdout="", stderr="No such object")),
        ("empty_stdout", SimpleNamespace(returncode=0, stdout="", stderr="")),
        ("whitespace_stdout", SimpleNamespace(returncode=0, stdout="  \n", stderr="")),
        ("invalid_json", SimpleNamespace(returncode=0, stdout="{not json", stderr="")),
        ("empty_list", SimpleNamespace(returncode=0, stdout="[]", stderr="")),
        ("empty_object", SimpleNamespace(returncode=0, stdout="{}", stderr="")),
    ]
    for case_id, completed in failure_payloads:
        with patch.object(updater.subprocess, "run", return_value=completed):
            failures.append({"case": case_id, "config": updater._inspect_container_config("mediatree")})
    with patch.object(updater.subprocess, "run", side_effect=subprocess.TimeoutExpired("docker", 10)):
        failures.append({"case": "timeout", "config": updater._inspect_container_config("mediatree")})
    with patch.object(updater.subprocess, "run", side_effect=OSError("docker not found")):
        failures.append({"case": "docker_missing", "config": updater._inspect_container_config("mediatree")})

    # field presence / defaulting rules, derived from the real function
    keys = [
        "name", "env", "port_bindings", "restart_policy", "binds", "mounts", "network_mode",
        "privileged", "cap_add", "user", "security_opt", "group_add", "init", "stop_timeout",
        "log_config", "devices", "extra_hosts", "labels", "is_compose_managed", "compose_project",
        "compose_service",
    ]
    return {
        "schema": SCHEMA_VERSION,
        "captured_keys": keys,
        "captured_key_count": len(keys),
        "scenarios": results,
        "failure_modes": failures,
        "empty_container": _inspect(updater, {"Name": "/x"}),
    }


def build_compose_section(updater, configs: list[dict]) -> dict:
    results = []
    for item in configs:
        text = updater._build_compose_yaml(item["config"], "1.2.03")
        section = _text_section(text)
        section.update({
            "scenario": item["scenario"],
            "note": item["note"],
            "config": item["config"],
            "version_tag": "1.2.03",
            "starts_with_services": text.startswith("services:\n"),
            "ends_with_newline": text.endswith("\n"),
            "lines_have_no_trailing_space": all(line == line.rstrip() for line in text.splitlines()),
        })
        results.append(section)
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_run_cmd_section(updater, configs: list[dict]) -> dict:
    results = []
    for item in configs:
        argv = updater._build_docker_run_cmd(item["config"], "1.2.03")
        results.append({
            "scenario": item["scenario"],
            "note": item["note"],
            "config": item["config"],
            "version_tag": "1.2.03",
            "argv": argv,
            "argv_count": len(argv),
            "image": argv[-1],
            "log_line": updater._format_command_for_logs(argv),
        })
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def build_run_script_section(updater, configs: list[dict]) -> dict:
    results = []
    for item in configs:
        argv = updater._build_docker_run_cmd(item["config"], "1.2.03")
        script = updater._build_docker_run_script(item["config"], argv)
        section = _text_section(script)
        section.update({
            "scenario": item["scenario"],
            "note": item["note"],
            "config": item["config"],
            "run_argv": argv,
            "version_tag": "1.2.03",
            "prev_container": f"{item['config'].get('name', '')}{updater._PREV_CONTAINER_SUFFIX}",
            "has_real_secrets": any(
                entry.split("=", 1)[1] in script
                for entry in (item["config"].get("env") or [])
                if "=" in entry and updater._is_sensitive_key(entry.split("=", 1)[0])
                and entry.split("=", 1)[1]
            ),
            "redacted_placeholders_present": "AUTH_PASS=***" in script or "TMDB_ACCESS_TOKEN=***" in script,
            "statement_order": _statement_order(script, [
                "set -u;",
                "mkdir -p",
                "starting container swap",
                "rollback() {",
                "docker rm -f {prev} >/dev/null 2>&1; ",
                "had_prev=0;",
                "if docker rename {name} {prev}; then had_prev=1;",
                "docker stop {prev} >/dev/null 2>&1;",
                "rename failed; no rollback container available",
                "docker run -d",
                "new container created; watching it for 15s",
                "while [ \"$waited\" -lt 15 ]",
                "docker inspect -f '{{.State.Running}}'",
                "docker inspect -f '{{.RestartCount}}'",
                "new container stayed up; discarding rollback container",
                "new container did not stay up; rolling back",
                "new container failed to start; rolling back",
            ], item["config"].get("name", "")),
        })
        results.append(section)
    return {"schema": SCHEMA_VERSION, "count": len(results), "results": results}


def _statement_order(script: str, probes: list[str], name: str) -> list[dict]:
    # The script quotes both names with shlex.quote, so an empty container name
    # appears as '' — the probe has to use the same rendering.
    prev = f"{name}{'_mediatree_prev'}"
    ordered = []
    cursor = 0
    for probe in probes:
        needle = probe.replace("{prev}", shlex.quote(prev)).replace("{name}", shlex.quote(name))
        index = script.find(needle, cursor)
        ordered.append({"probe": probe, "index": index, "found": index >= 0})
        if index >= 0:
            cursor = index
    return ordered


def build_helper_section(updater, configs: list[dict]) -> dict:
    by_id = {item["scenario"]: item["config"] for item in configs}
    log_mount = []
    for scenario_id in ["S01_bind_only_minimal", "S02_named_data_volume", "S03_mixed_named_and_bind",
                        "S05_puid_pgid_user", "S11_compose_managed_compose_file",
                        "S21_mount_without_destination"]:
        config = by_id[scenario_id]
        for data_dir in ["/app/data", "/data", "/app/data/"]:
            with patch.object(updater, "DATA_DIR", Path(data_dir)):
                log_mount.append({
                    "scenario": scenario_id,
                    "data_dir": data_dir,
                    "args": updater._helper_log_mount(config),
                })
    snippet = updater._log_redirect_snippet()
    return {
        "schema": SCHEMA_VERSION,
        "helper_log_mount": log_mount,
        "log_redirect_snippet": _text_section(snippet),
        "helper_invocations": _helper_invocations(updater, by_id),
    }


def _helper_invocations(updater, by_id: dict) -> list[dict]:
    results = []
    for scenario_id in ["S02_named_data_volume", "S11_compose_managed_compose_file"]:
        config = by_id[scenario_id]
        with patch.object(updater, "DATA_DIR", Path(PINNED_DATA_DIR)):
            mount = updater._helper_log_mount(config)
        run_argv = updater._build_docker_run_cmd(config, "1.2.03")
        script = updater._build_docker_run_script(config, run_argv)
        run_helper = ["docker", "run", "--rm",
                      "-v", "/var/run/docker.sock:/var/run/docker.sock",
                      *mount, "docker:cli", "sh", "-c", script]
        compose_helper = ["docker", "run", "--rm",
                          "-v", "/var/run/docker.sock:/var/run/docker.sock",
                          *mount, "-i", "docker:cli", "sh", "-c",
                          "cat > /tmp/c.yml && docker compose -f /tmp/c.yml --project-name "
                          + "'mediatree' up -d"]
        results.append({
            "scenario": scenario_id,
            "data_dir": PINNED_DATA_DIR,
            "log_mount": mount,
            "run_helper_argv_without_script": run_helper[:-1],
            "run_helper_log_line": updater._format_helper_command_for_logs(run_helper),
            "compose_helper_log_line": updater._format_helper_command_for_logs(compose_helper),
            "compose_script": (
                (updater._log_redirect_snippet() + "cat > /tmp/c.yml && docker compose -f /tmp/c.yml "
                 "--project-name mediatree up -d")
                if mount else
                ("cat > /tmp/c.yml && docker compose -f /tmp/c.yml --project-name mediatree up -d")
            ),
        })
    return results


# ── sections, part 4: leak scan (security) ──────────────────────────────────


def build_leak_scan_section(updater, configs: list[dict]) -> dict:
    results = []
    for item in configs:
        config = item["config"]
        secrets = []
        for entry in config.get("env") or []:
            if "=" not in entry:
                continue
            key, value = entry.split("=", 1)
            if updater._is_sensitive_key(key) and value:
                secrets.append({"key": key, "value": value})
        argv = updater._build_docker_run_cmd(config, "1.2.03")
        script = updater._build_docker_run_script(config, argv)
        compose = updater._build_compose_yaml(config, "1.2.03")
        log_line = updater._format_command_for_logs(argv)
        helper_line = updater._format_helper_command_for_logs(
            ["docker", "run", "--rm", "docker:cli", "sh", "-c", script]
        )
        trimmed = updater._trim_update_logs(["$ " + helper_line, "$ " + log_line])
        entry = {
            "scenario": item["scenario"],
            "secret_count": len(secrets),
            "secret_keys": [secret["key"] for secret in secrets],
            "script_contains_raw_secret": [secret["value"] in script for secret in secrets],
            # The compose writer escapes only backslash and double quote
            # (`_yaml_dq`), so a secret containing either appears escaped there.
            "compose_contains_raw_secret": [
                secret["value"] in compose or updater._yaml_dq(secret["value"]) in compose
                for secret in secrets
            ],
            "log_line_contains_raw_secret": [secret["value"] in log_line for secret in secrets],
            "helper_log_line_contains_raw_secret": [secret["value"] in helper_line for secret in secrets],
            "trimmed_logs_contain_raw_secret": [
                any(secret["value"] in line for line in trimmed) for secret in secrets
            ],
            "script_contains_redaction_placeholder": [
                f"{secret['key']}=***" in script for secret in secrets
            ],
            "log_line_placeholder_present": [
                f"{secret['key']}=***" in log_line for secret in secrets
            ],
            "helper_log_line": helper_line,
            "log_line": log_line,
        }
        results.append(entry)

    # Global invariants that the Rust port must also satisfy.
    violations = []
    for entry in results:
        if entry["secret_count"] == 0:
            continue
        if not all(entry["script_contains_raw_secret"]):
            violations.append(f"{entry['scenario']}: script lacks a raw secret")
        if not all(entry["compose_contains_raw_secret"]):
            violations.append(f"{entry['scenario']}: compose lacks a raw secret")
        if any(entry["log_line_contains_raw_secret"]):
            violations.append(f"{entry['scenario']}: log line leaked a secret")
        if any(entry["helper_log_line_contains_raw_secret"]):
            violations.append(f"{entry['scenario']}: helper log line leaked a secret")
        if any(entry["trimmed_logs_contain_raw_secret"]):
            violations.append(f"{entry['scenario']}: trimmed logs leaked a secret")
    return {
        "schema": SCHEMA_VERSION,
        "invariants": {
            "executed_script_carries_real_values": True,
            "compose_file_carries_real_values": True,
            "log_surfaces_never_carry_real_values": True,
            "helper_command_is_replaced_by_a_placeholder": True,
        },
        "violations": violations,
        "results": results,
    }


# ── sections, part 5: entrypoint replay ─────────────────────────────────────


ENTRYPOINT_SOURCE = "docker/entrypoint.sh"

#: Python transcription of ``docker/entrypoint.sh``'s ``choose_app_dir``.
#: Kept line-for-line close to the shell so a reviewer can diff them.
def _version_weight(version: str) -> int | None:
    version = version.split("-")[0]
    version = version[1:] if version[:1] in {"v", "V"} else version
    parts = version.split(".")
    fields = [(parts[i] if i < len(parts) and parts[i] else "0") for i in range(3)]
    numbers = []
    for field in fields:
        try:
            # printf '%d' parses a leading 0 as octal
            numbers.append(int(field, 8) if field.startswith("0") and field != "0" else int(field, 10))
        except ValueError:
            return None  # printf errors and keeps the previous value: 0
    return numbers[0] * 1_000_000 + numbers[1] * 1000 + numbers[2]


def _choose_app_dir(base_dir: Path, releases: Path) -> dict:
    def read_pointer(name: str) -> str:
        pointer = releases / name
        if pointer.is_file():
            first = pointer.read_text(encoding="utf-8").splitlines()
            return first[0].strip() if first else ""
        return ""

    def read_version(directory: Path) -> str:
        version_file = directory / "VERSION"
        if version_file.is_file():
            lines = version_file.read_text(encoding="utf-8").splitlines()
            return lines[0].strip() if lines else ""
        return ""

    def valid_app_dir(directory: Path) -> bool:
        return (
            (directory / "app" / "main.py").is_file()
            and (directory / "frontend" / "dist" / "index.html").is_file()
            and (directory / "VERSION").is_file()
        )

    def version_gt(left: str, right: str) -> bool:
        left_weight = _version_weight(left)
        right_weight = _version_weight(right)
        return (left_weight or 0) > (right_weight or 0)

    base_version = read_version(base_dir)
    current = read_pointer("current")
    current_dir = releases / current if current else None
    if current and current_dir is not None and valid_app_dir(current_dir):
        current_version = read_version(current_dir)
        if base_version and current_version and version_gt(base_version, current_version):
            return {"app_dir": str(base_dir), "source": "base",
                    "base_version": base_version, "current": current,
                    "current_version": current_version, "rewrote_current_pointer": None}
        return {"app_dir": str(current_dir), "source": "app-package",
                "base_version": base_version, "current": current,
                "current_version": current_version, "rewrote_current_pointer": None}

    previous = read_pointer("previous")
    previous_dir = releases / previous if previous else None
    if previous and previous_dir is not None and valid_app_dir(previous_dir):
        previous_version = read_version(previous_dir)
        if base_version and previous_version and version_gt(base_version, previous_version):
            return {"app_dir": str(base_dir), "source": "base",
                    "base_version": base_version, "current": current,
                    "previous": previous, "previous_version": previous_version,
                    "rewrote_current_pointer": None}
        return {"app_dir": str(previous_dir), "source": "app-package",
                "base_version": base_version, "current": current,
                "previous": previous, "previous_version": previous_version,
                "rewrote_current_pointer": previous}
    return {"app_dir": str(base_dir), "source": "base", "base_version": base_version,
            "current": current, "rewrote_current_pointer": None}


#: Every test in ``backend/tests/test_docker_update_safety.py`` mapped onto the
#: rule it pins down. The section builder cross-checks this table against the
#: module's AST, so an added test without a mapping is a hard failure.
TEST_MAPPING = {
    "InspectContainerConfigTest.test_captures_runtime_hardening_and_named_volume": (
        "updater-delivery.md §4.2", "RULE-INSPECT-1..9"),
    "DockerRunCommandTest.test_named_volume_is_preserved": (
        "updater-delivery.md §4.4", "RULE-MOUNT-2"),
    "DockerRunCommandTest.test_runtime_hardening_flags_are_replayed": (
        "updater-delivery.md §4.4", "RULE-RUN-2"),
    "DockerRunCommandTest.test_real_env_values_are_kept_in_the_command": (
        "updater-delivery.md §5.3", "SEC-1"),
    "DockerRunScriptTest.test_script_executes_real_secret_values_not_redacted_placeholders": (
        "updater-delivery.md §5.3", "SEC-1"),
    "DockerRunScriptTest.test_script_keeps_previous_container_for_rollback": (
        "updater-delivery.md §4.5", "RULE-SWAP-1..3"),
    "DockerRunScriptTest.test_log_redaction_is_still_applied_to_log_output_only": (
        "updater-delivery.md §5.4", "SEC-2"),
    "HelperLogMountTest.test_named_data_volume_is_mounted_into_helper": (
        "updater-delivery.md §4.6", "RULE-HELPER-1"),
    "HelperLogMountTest.test_bind_mounted_data_dir_is_mounted_into_helper": (
        "updater-delivery.md §4.6", "RULE-HELPER-1"),
    "HelperLogMountTest.test_missing_data_mount_yields_no_helper_mount": (
        "updater-delivery.md §4.6", "RULE-HELPER-2"),
    "ComposeYamlTest.test_named_volume_is_declared_as_external": (
        "updater-delivery.md §4.3", "RULE-COMPOSE-6"),
    "ComposeYamlTest.test_runtime_hardening_is_preserved": (
        "updater-delivery.md §4.3", "RULE-COMPOSE-4"),
    "LogRedirectSnippetTest.test_unwritable_log_still_runs_the_container_swap": (
        "updater-delivery.md §4.7", "RULE-LOG-2"),
    "LogRedirectSnippetTest.test_writable_log_captures_output_instead_of_stdout": (
        "updater-delivery.md §4.7", "RULE-LOG-1"),
    "LogRedirectSnippetTest.test_snippet_does_not_use_a_special_builtin_to_probe": (
        "updater-delivery.md §4.7", "RULE-LOG-2"),
    "ContainerSettleTest.test_healthy_container_discards_the_rollback_container": (
        "updater-delivery.md §4.5", "RULE-SWAP-4"),
    "ContainerSettleTest.test_container_that_dies_after_start_is_rolled_back": (
        "updater-delivery.md §4.5", "RULE-SWAP-5"),
    "ContainerSettleTest.test_restart_looping_container_is_rolled_back": (
        "updater-delivery.md §4.5", "RULE-SWAP-6"),
    "ContainerSettleTest.test_rollback_container_is_not_destroyed_before_the_settle_window": (
        "updater-delivery.md §4.5", "RULE-SWAP-4"),
    "HelperCommandLoggingTest.test_password_containing_a_space_is_not_persisted": (
        "updater-delivery.md §5.4", "SEC-3"),
    "HelperCommandLoggingTest.test_password_starting_with_a_delimiter_is_not_persisted": (
        "updater-delivery.md §5.4", "SEC-3"),
    "HelperCommandLoggingTest.test_simple_password_is_not_persisted": (
        "updater-delivery.md §5.4", "SEC-3"),
    "HelperCommandLoggingTest.test_helper_invocation_stays_identifiable": (
        "updater-delivery.md §5.4", "SEC-4"),
}


def _regression_test_ids() -> list[str]:
    import ast

    source = (PYTHON_SOURCE / "backend/tests/test_docker_update_safety.py").read_text(encoding="utf-8")
    tree = ast.parse(source)
    ids = []
    for node in tree.body:
        if not isinstance(node, ast.ClassDef):
            continue
        for item in node.body:
            if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)) and item.name.startswith("test_"):
                ids.append(f"{node.name}.{item.name}")
    return ids


def build_regression_mapping_section() -> dict:
    ids = _regression_test_ids()
    unmapped = [test_id for test_id in ids if test_id not in TEST_MAPPING]
    stale = [test_id for test_id in sorted(TEST_MAPPING) if test_id not in ids]
    if unmapped:
        raise SystemExit(f"unmapped regression tests: {unmapped}")
    if stale:
        raise SystemExit(f"mapping references tests that no longer exist: {stale}")
    return {
        "schema": SCHEMA_VERSION,
        "source": "backend/tests/test_docker_update_safety.py",
        "source_sha256": _sha256_file(PYTHON_SOURCE / "backend/tests/test_docker_update_safety.py"),
        "test_count": len(ids),
        "all_mapped": not unmapped and not stale,
        "mapping": [
            {"test": test_id, "spec_section": TEST_MAPPING[test_id][0], "rule_ids": TEST_MAPPING[test_id][1]}
            for test_id in ids
        ],
    }


def build_entrypoint_section() -> dict:
    layouts = [
        ("base_only", ["1.1.01"], "1.1.01", None, None),
        ("current_valid_and_newer", ["1.1.01"], "1.1.01", "1.1.02", None),
        ("current_valid_but_older", ["1.1.02"], "1.1.02", "1.1.01", None),
        ("current_equal_to_base", ["1.1.01"], "1.1.01", "1.1.01", None),
        ("current_invalid_falls_to_previous", ["1.1.01", "1.1.02"], "1.1.01", "1.1.03", "1.1.02"),
        ("current_invalid_previous_invalid_falls_to_base", ["1.1.01"], "1.1.01", "1.1.03", "1.1.04"),
        ("previous_newer_than_base", ["1.1.03"], "1.1.01", None, "1.1.03"),
        ("no_base_version_file", [], None, "1.1.02", None),
        ("current_pointer_points_to_running_python_package",
         ["1.1.02", "1.1.03"], "1.1.03", "1.1.02", None),
        ("version_with_leading_zero_patch", ["1.1.08"], "1.1.01", "1.1.08", None),
        ("version_with_leading_zero_patch_reverse", ["1.1.01"], "1.0.09", "1.1.08", None),
    ]
    results = []
    for case_id, base_versions, base_version, current, previous in layouts:
        tmp = tempfile.TemporaryDirectory()
        root = Path(tmp.name)
        base_dir = root / "base"
        releases = root / "releases"
        base_dir.mkdir()
        releases.mkdir()
        if base_version:
            (base_dir / "VERSION").write_text(f"{base_version}\n", encoding="utf-8")
        (base_dir / "app").mkdir()
        (base_dir / "app" / "main.py").write_text("app = None\n", encoding="utf-8")
        (base_dir / "frontend" / "dist").mkdir(parents=True)
        (base_dir / "frontend" / "dist" / "index.html").write_text("<html></html>\n", encoding="utf-8")
        for version in base_versions:
            package = releases / version
            (package / "app").mkdir(parents=True)
            (package / "app" / "main.py").write_text("app = None\n", encoding="utf-8")
            (package / "frontend" / "dist").mkdir(parents=True)
            (package / "frontend" / "dist" / "index.html").write_text("<html></html>\n", encoding="utf-8")
            (package / "VERSION").write_text(f"{version}\n", encoding="utf-8")
        if current:
            (releases / "current").write_text(f"{current}\n", encoding="utf-8")
        if previous:
            (releases / "previous").write_text(f"{previous}\n", encoding="utf-8")
        try:
            choice = _choose_app_dir(base_dir, releases)
        finally:
            tmp.cleanup()
        choice["app_dir"] = choice["app_dir"].replace(str(root), "<ROOT>")
        results.append({
            "case": case_id,
            "base_version": base_version,
            "base_packages": base_versions,
            "current": current,
            "previous": previous,
            "choice": choice,
        })

    # version_weight is a shell function: record its transcription's results so
    # the Rust port can be checked without a shell.
    weights = []
    for version in ["1.1.01", "1.0.08", "1.0.09", "1.1.0", "1.1", "1", "1.2.00", "2.0.0",
                    "1.10.0", "1.1.01-beta", "v1.1.01", "V1.1.01", "1.1.09", "10.20.30"]:
        weights.append({"version": version, "weight": _version_weight(version)})
    pairs = [("1.1.02", "1.1.01"), ("1.0.09", "1.0.08"), ("1.1.01", "1.1.01"),
             ("2.0.0", "1.99.99"), ("1.10.0", "1.2.0"), ("1.1.08", "1.1.01")]
    comparisons = []
    for left, right in pairs:
        left_weight = _version_weight(left)
        right_weight = _version_weight(right)
        comparisons.append({
            "left": left, "right": right, "left_weight": left_weight, "right_weight": right_weight,
            "gt": (left_weight or 0) > (right_weight or 0),
        })

    source = PYTHON_SOURCE / ENTRYPOINT_SOURCE
    text = source.read_text(encoding="utf-8")
    return {
        "schema": SCHEMA_VERSION,
        "source_path": ENTRYPOINT_SOURCE,
        "source_sha256": _sha256_bytes(text.encode("utf-8")),
        "choose_app_dir_sha256": _sha256_bytes(_extract_shell_function(text, "choose_app_dir").encode("utf-8")),
        "valid_app_dir_requires": ["app/main.py", "frontend/dist/index.html", "VERSION"],
        "cases": results,
        "version_weight": weights,
        "version_gt": comparisons,
        "known_defect": {
            "id": "D-02",
            "detail": "printf '%d' parses a leading zero as octal, so patch 08/09 fails and "
                      "version_weight returns 1000000 (major, 0, 0)",
        },
    }


def _extract_shell_function(text: str, name: str) -> str:
    match = re.search(rf"^{name}\(\) \{{\n(?:.*\n)*?\}}\n", text, re.MULTILINE)
    if not match:
        raise SystemExit(f"cannot locate shell function {name!r}")
    return match.group(0)


# ── sections, part 6: app package filesystem flow ───────────────────────────


def build_app_package_section(updater) -> dict:
    results = []

    # 1. _is_valid_app_dir matrix
    validity = []
    for case_id, files in [
        ("all_present", ["app/main.py", "frontend/dist/index.html", "VERSION"]),
        ("missing_main_py", ["frontend/dist/index.html", "VERSION"]),
        ("missing_index_html", ["app/main.py", "VERSION"]),
        ("missing_version", ["app/main.py", "frontend/dist/index.html"]),
        ("rust_package_shape", ["bin/mt-host", "manifest.json", "VERSION"]),
    ]:
        tmp = tempfile.TemporaryDirectory()
        root = Path(tmp.name)
        for relative in files:
            target = root / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text("x\n", encoding="utf-8")
        validity.append({"case": case_id, "files": files, "valid": updater._is_valid_app_dir(root)})
        tmp.cleanup()

    # 2. _is_app_package_release_dir / _APP_PACKAGE_DIR_RE matrix
    package_dirs = []
    for name in ["1.1.02", "v1.1.02", "1.1.02.staging", "1.2.3.4", "1.1", "manual-notes",
                 "1.1.02-beta.1", "1.1.02_test", "1.1.02-", "latest", "current", ".hidden"]:
        tmp = tempfile.TemporaryDirectory()
        root = Path(tmp.name)
        candidate = root / name
        candidate.mkdir()
        package_dirs.append({"name": name, "matched_by_regex": bool(updater._APP_PACKAGE_DIR_RE.match(
            name.removesuffix(".staging"))), "is_release_dir": updater._is_app_package_release_dir(candidate)})
        tmp.cleanup()

    # 3. pointer read/write semantics
    tmp, root, patches = _sandbox(updater)
    try:
        updater._write_pointer("current", "1.1.02")
        written = (root / "releases" / "current").read_bytes()
        pointers = [{
            "case": "write_strips_and_appends_newline",
            "value": "1.1.02",
            "bytes": list(written),
            "text": written.decode("utf-8"),
            "read_back": updater._read_pointer("current"),
        }]
        (root / "releases" / "previous").write_text("  1.0.09  \n\n", encoding="utf-8")
        pointers.append({"case": "read_strips_whitespace", "raw": "  1.0.09  \n\n",
                         "read_back": updater._read_pointer("previous")})
        pointers.append({"case": "read_missing_pointer", "read_back": updater._read_pointer("nope")})
        (root / "releases" / "__base__").write_text("", encoding="utf-8")
        pointers.append({"case": "read_empty_pointer", "read_back": updater._read_pointer("__base__")})
    finally:
        for item in patches:
            item.stop()
        tmp.cleanup()

    # 4. rollback_app_package matrix
    rollback_cases = [
        ("previous_package", ["1.1.00", "1.1.01"], "1.1.01", "1.1.00"),
        ("previous_is_base", ["1.1.01"], "1.1.01", "__base__"),
        ("previous_missing", ["1.1.01"], "1.1.01", None),
        ("previous_invalid_dir", ["1.1.01"], "1.1.01", "1.1.09"),
        ("previous_equals_current", ["1.1.01"], "1.1.01", "1.1.01"),
    ]
    for case_id, versions, current, previous in rollback_cases:
        tmp, root, patches = _sandbox(updater)
        try:
            for version in versions:
                _make_app(root, version)
            (root / "base" / "VERSION").write_text("1.0.00\n", encoding="utf-8")
            (root / "base" / "app").mkdir(exist_ok=True)
            (root / "base" / "app" / "main.py").write_text("app = None\n", encoding="utf-8")
            (root / "base" / "frontend" / "dist").mkdir(parents=True, exist_ok=True)
            (root / "base" / "frontend" / "dist" / "index.html").write_text("<html></html>\n", encoding="utf-8")
            if current:
                (root / "releases" / "current").write_text(f"{current}\n", encoding="utf-8")
            if previous:
                (root / "releases" / "previous").write_text(f"{previous}\n", encoding="utf-8")
            restarts = []
            with patch.object(updater, "_request_process_restart",
                              side_effect=lambda *args, **kwargs: restarts.append(
                                  {"version": args[0] if args else None,
                                   "message": args[1] if len(args) > 1 else kwargs.get("message"),
                                   "update_type": kwargs.get("update_type")})), \
                    patch.object(updater, "UPDATE_STATUS_FILE", root / "updates" / "status.json"):
                result = asyncio.run(updater.rollback_app_package())
            results.append({
                "case": case_id,
                "result": result,
                "restart_requested": restarts,
                "current_pointer": updater._read_pointer("current"),
                "previous_pointer": updater._read_pointer("previous"),
                "can_rollback": updater.can_rollback(),
                "rollback_version": updater._get_rollback_version(),
            })
        finally:
            for item in patches:
                item.stop()
            tmp.cleanup()

    # 5. perform_app_package_update prechecks (no network)
    prechecks = []

    async def precheck(case_id, entry, version="1.1.02"):
        with patch.object(updater, "_get_release_entry", AsyncMock(return_value=entry)):
            result = await updater.perform_app_package_update(version)
        prechecks.append({"case": case_id, "entry": entry, "version": version, "result": result})

    asyncio.run(precheck("no_entry", None))
    asyncio.run(precheck("requires_image", _release_entry("1.1.02", update_type="docker-image-required",
                                                          requires=True, reason="该版本需要完整镜像更新。")))
    asyncio.run(precheck("base_api_too_high", {
        "version": "1.1.02", "display_version": "v1.1.02", "update_type": "app-package",
        "requires_image_update": False, "reason": "", "base_api": 2, "archive_url": "https://example.invalid/a.tar.gz",
    }))
    asyncio.run(precheck("missing_archive", {
        "version": "1.1.02", "display_version": "v1.1.02", "update_type": "app-package",
        "requires_image_update": False, "reason": "", "base_api": 1, "archive_url": "",
    }))
    forbidden = []
    for version in ["1.1.02;rm -rf /", "1.1.02$(id)", "1.1.02`id`", ""]:
        try:
            asyncio.run(updater.perform_app_package_update(version))
        except ValueError as error:
            forbidden.append({"version": version, "raised": "ValueError", "message": str(error)})
        except Exception as error:  # noqa: BLE001
            forbidden.append({"version": version, "raised": type(error).__name__, "message": str(error)})
        else:
            forbidden.append({"version": version, "raised": None, "message": ""})

    # 6. the install sequence (download -> verify -> extract -> pointer swap)
    install_flow = []

    async def install(case_id: str, *, current: str | None, previous: str | None = None,
                      source: str = "base", archive_version: str = "1.1.02",
                      expected_sha: str = "deadbeef", actual_sha: str = "deadbeef",
                      extract_raises: Exception | None = None,
                      valid_structure: bool = True) -> None:
        tmp, root, patches = _sandbox(updater)
        try:
            for version in filter(None, [current, previous]):
                _make_app(root, version)
            if current:
                (root / "releases" / "current").write_text(f"{current}\n", encoding="utf-8")
            if previous:
                (root / "releases" / "previous").write_text(f"{previous}\n", encoding="utf-8")
            restarts = []
            entry = {
                "version": "1.1.02", "display_version": "v1.1.02", "update_type": "app-package",
                "requires_image_update": False, "reason": "", "base_api": 1,
                "archive_url": "https://example.invalid/a.tar.gz", "sha256": expected_sha,
                "sha256_url": "", "size": 4096,
            }

            async def fake_download(url, path, version):
                path.write_bytes(b"archive")
                return actual_sha

            def fake_extract(archive, target):
                if extract_raises is not None:
                    raise extract_raises
                if valid_structure:
                    (target / "app").mkdir(parents=True, exist_ok=True)
                    (target / "app" / "main.py").write_text("app = None\n", encoding="utf-8")
                    (target / "frontend" / "dist").mkdir(parents=True, exist_ok=True)
                    (target / "frontend" / "dist" / "index.html").write_text("<html></html>\n", encoding="utf-8")
                (target / "VERSION").write_text(f"{archive_version}\n", encoding="utf-8")

            with patch.object(updater, "_get_release_entry", AsyncMock(return_value=entry)), \
                    patch.object(updater, "_download_file_with_status", side_effect=fake_download), \
                    patch.object(updater, "_safe_extract_tar", side_effect=fake_extract), \
                    patch.object(updater, "_request_process_restart",
                                 side_effect=lambda *args, **kwargs: restarts.append(
                                     {"version": args[0] if args else None})), \
                    patch.object(updater, "get_current_source", return_value=source), \
                    patch.object(updater, "get_current_version", return_value=current or "1.0.00"), \
                    patch.object(updater.time, "time", return_value=PINNED_NOW):
                result = await updater.perform_app_package_update("1.1.02")
            status_file = root / "updates" / "status.json"
            install_flow.append({
                "case": case_id,
                "current": current, "previous": previous, "current_source": source,
                "expected_sha": expected_sha, "actual_sha": actual_sha,
                "result": result,
                "restart_requested": restarts,
                "current_pointer": updater._read_pointer("current"),
                "previous_pointer": updater._read_pointer("previous"),
                "release_dirs": sorted(p.name for p in (root / "releases").iterdir()),
                "archives": sorted(p.name for p in (root / "updates").iterdir()),
                "status": json.loads(status_file.read_text(encoding="utf-8")) if status_file.is_file() else None,
            })
        finally:
            for item in patches:
                item.stop()
            tmp.cleanup()

    asyncio.run(install("first_install_from_base", current=None, previous=None, source="base"))
    asyncio.run(install("upgrade_keeps_previous", current="1.1.01", previous=None, source="app-package"))
    asyncio.run(install("upgrade_keeps_existing_previous", current="1.1.01", previous="1.1.00",
                        source="app-package"))
    asyncio.run(install("sha256_mismatch", current="1.1.01", expected_sha="deadbeef",
                        actual_sha="0badc0de"))
    asyncio.run(install("invalid_structure", current="1.1.01", valid_structure=False))
    asyncio.run(install("version_mismatch", current="1.1.01", archive_version="1.1.99"))
    asyncio.run(install("extract_escapes", current="1.1.01",
                        extract_raises=ValueError("Archive member escapes target directory: ../evil")))
    asyncio.run(install("same_version_reinstall", current="1.1.02", source="app-package"))

    # 7. _safe_extract_tar security matrix (the real function, real archives)
    extraction = []
    for case_id, members in [
        ("plain_files", [("VERSION", "file", "1.1.02\n", "")]),
        ("parent_escape", [("../evil.txt", "file", "x", "")]),
        ("absolute_path", [("/abs.txt", "file", "x", "")]),
        ("nested_dirs", [("app/main.py", "file", "app = None\n", "")]),
        ("symlink_parent_escape", [("link", "sym", "", "<ESCAPE_DIR>"), ("link/escaped.txt", "file", "pwn", "")]),
    ]:
        tmp = tempfile.TemporaryDirectory()
        root = Path(tmp.name)
        escape_dir = root / "escape"
        escape_dir.mkdir()
        archive = root / "a.tar.gz"
        with tarfile.open(archive, "w:gz") as tar:
            for name, kind, data, link in members:
                info = tarfile.TarInfo(name)
                if kind == "dir":
                    info.type = tarfile.DIRTYPE
                    info.mode = 0o755
                    tar.addfile(info)
                elif kind == "sym":
                    info.type = tarfile.SYMTYPE
                    info.linkname = str(escape_dir) if link == "<ESCAPE_DIR>" else link
                    tar.addfile(info)
                else:
                    payload = data.encode()
                    info.size = len(payload)
                    info.mode = 0o644
                    tar.addfile(info, io.BytesIO(payload))
        target = root / "out"
        target.mkdir()
        try:
            updater._safe_extract_tar(archive, target)
            raised = None
        except Exception as error:  # noqa: BLE001
            raised = {"type": type(error).__name__, "message": str(error)}
        tree = sorted(str(path.relative_to(root)) for path in root.rglob("*"))
        extraction.append({
            "case": case_id,
            "members": [member[0] for member in members],
            "raised": raised,
            "extracted_tree": tree,
            "wrote_outside_target": (escape_dir / "escaped.txt").exists(),
        })
        tmp.cleanup()

    return {
        "schema": SCHEMA_VERSION,
        "is_valid_app_dir": validity,
        "app_package_dir_regex": package_dirs,
        "pointers": pointers,
        "rollback_cases": results,
        "perform_prechecks": prechecks,
        "perform_forbidden_versions": forbidden,
        "install_flow": install_flow,
        "safe_extract_tar": extraction,
    }


# ── sections, part 7: executable shell behaviour ────────────────────────────


def _docker_stub(tmp: Path, *, running: str, restarts: str, run_exit: str = "0",
                 rename_exit: str = "0") -> Path:
    stub_dir = tmp / "bin"
    stub_dir.mkdir()
    stub = stub_dir / "docker"
    stub.write_text(
        "#!/bin/sh\n"
        f'echo "$@" >> {tmp / "calls.txt"}\n'
        'case "$1" in\n'
        f'  rename) exit {rename_exit} ;;\n'
        f'  run) exit {run_exit} ;;\n'
        '  inspect)\n'
        f'    polls=$(cat {tmp / "polls.txt"} 2>/dev/null || echo 0); polls=$((polls+1));\n'
        f'    echo "$polls" > {tmp / "polls.txt"}\n'
        '    case "$3" in\n'
        f'      *State.Running*) {running} ;;\n'
        f'      *RestartCount*) {restarts} ;;\n'
        '    esac\n'
        '    exit 0 ;;\n'
        'esac\n'
        'exit 0\n',
        encoding="utf-8",
    )
    stub.chmod(0o755)
    return stub_dir


def _run_script(script: str, stub_dir: Path, tmp: Path | None = None) -> dict:
    env = dict(os.environ, PATH=f"{stub_dir}{os.pathsep}{os.environ.get('PATH', '')}")
    completed = subprocess.run(
        [STRICT_SH, "-c", script], capture_output=True, text=True, env=env, timeout=60,
    )
    stdout = _normalise_stamp(completed.stdout)
    stderr = _normalise_stamp(completed.stderr)
    if tmp is not None:
        stdout = _normalise_tmp(stdout, tmp)
        stderr = _normalise_tmp(stderr, tmp)
    return {
        "returncode": completed.returncode,
        "stdout": stdout,
        "stderr": stderr,
    }


def build_shell_behaviour_section(updater, configs: list[dict]) -> dict:
    if not Path(STRICT_SH).exists():
        raise SystemExit(f"{STRICT_SH} is required to generate this section")
    config = next(item["config"] for item in configs if item["scenario"] == "S02_named_data_volume")
    prev = f"{config['name']}{updater._PREV_CONTAINER_SUFFIX}"
    # (id, State.Running answer, RestartCount answer, docker run exit, rename exit,
    #  settle seconds, should the parked rollback container be discarded?)
    scenarios = [
        ("healthy_container_discards_rollback", "echo true", "echo 0", "0", "0", 3, True),
        ("container_dies_after_start", 'if [ "$polls" -le 2 ]; then echo true; else echo false; fi', "echo 0",
         "0", "0", 3, False),
        ("restart_loop_after_start", "echo true",
         'if [ "$polls" -le 2 ]; then echo 0; else echo 3; fi', "0", "0", 3, False),
        ("run_fails_rolls_back", "echo true", "echo 0", "1", "0", 3, False),
        ("rename_fails_no_rollback_container", "echo true", "echo 0", "0", "1", 3, False),
        ("run_fails_without_rollback_container", "echo true", "echo 0", "1", "1", 3, False),
    ]
    results = []
    for case_id, running, restarts, run_exit, rename_exit, settle, expect_discard in scenarios:
        with tempfile.TemporaryDirectory() as tmp_name:
            tmp = Path(tmp_name)
            stub_dir = _docker_stub(tmp, running=running, restarts=restarts,
                                    run_exit=run_exit, rename_exit=rename_exit)
            with patch.object(updater, "_CONTAINER_SETTLE_SECONDS", settle):
                run_argv = updater._build_docker_run_cmd(config, "1.2.03")
                script = updater._build_docker_run_script(config, run_argv)
                outcome = _run_script(script, stub_dir, tmp)
            calls = (tmp / "calls.txt").read_text(encoding="utf-8").splitlines()
        results.append({
            "case": case_id,
            "settle_seconds": settle,
            "script": _text_section(_normalise_tmp(script, tmp)),
            "outcome": outcome,
            "calls": calls,
            "rollback_container": _rm_prev_after_inspect(
                calls, prev,
                reaches_settle=run_exit == "0",
                expect_discard=expect_discard,
                had_prev=rename_exit == "0"),
        })

    # log redirection: an unwritable target must not abort the swap; a writable
    # one captures the output instead of the container's stdout.
    log_cases = []
    for case_id, target_kind in [("unwritable_log_target", "blocked"), ("writable_log_target", "writable")]:
        with tempfile.TemporaryDirectory() as tmp_name:
            tmp = Path(tmp_name)
            stub_dir = _docker_stub(tmp, running="echo true", restarts="echo 0")
            blocked = tmp / "blocked"
            if target_kind == "blocked":
                # A regular file where the mount point should be: `mkdir -p`
                # below it fails exactly like a read-only or root-squashed data
                # mount, without touching anything outside the temp directory.
                blocked.write_text("not a directory\n", encoding="utf-8")
                log_root = blocked / "out"
            else:
                log_root = tmp / "out"
                (log_root / "updates").mkdir(parents=True)
            with patch.object(updater, "_CONTAINER_SETTLE_SECONDS", 1), \
                    patch.object(updater, "HELPER_LOG_MOUNT_TARGET", str(log_root)):
                run_argv = updater._build_docker_run_cmd(config, "1.2.03")
                script = updater._build_docker_run_script(config, run_argv)
                snippet = updater._log_redirect_snippet()
                outcome = _run_script(script, stub_dir, tmp)
            log_path = log_root / "updates" / "docker-update.log"
            raw_log = log_path.read_text(encoding="utf-8") if log_path.is_file() else ""
            log_text = _normalise_tmp(_normalise_stamp(raw_log), tmp)
            calls = (tmp / "calls.txt").read_text(encoding="utf-8").splitlines()
            log_cases.append({
                "case": case_id,
                "snippet": _text_section(_normalise_tmp(snippet, tmp)),
                "script": _text_section(_normalise_tmp(script, tmp)),
                "outcome": outcome,
                "calls": calls,
                "swap_executed": any(line.startswith("rename") for line in calls)
                                 and any(line.startswith("run -d") for line in calls),
                "log_written": log_path.is_file(),
                "log_text": log_text,
                "log_contains_banner": "starting container swap" in log_text,
            })

    return {
        "schema": SCHEMA_VERSION,
        "strict_shell": STRICT_SH,
        "scenarios": results,
        "log_redirection": log_cases,
        "settle_invariant": {
            "constant": updater._CONTAINER_SETTLE_SECONDS,
            "rm_prev_only_inside_had_prev_test": "if [ \"$had_prev\" = 1 ]; then docker rm -f" in
                                                 updater._build_docker_run_script(
                                                     config, updater._build_docker_run_cmd(config, "1.2.03")),
            "uses_if_fi_not_and_and": "&& docker rm" not in
                                      updater._build_docker_run_script(
                                          config, updater._build_docker_run_cmd(config, "1.2.03")),
        },
    }


def _rm_prev_after_inspect(calls: list[str], prev: str, *, reaches_settle: bool,
                           expect_discard: bool, had_prev: bool) -> dict:
    """Did the *discarding* `rm -f PREV` happen, and only after the settle window?

    The script also clears a stale PREV before doing anything, so a bare
    "was PREV removed" check is meaningless. What matters:

    * the trailing `rm -f PREV` can only happen inside the `alive=1` branch and
      only when `had_prev=1` — i.e. the container was renamed successfully,
      `docker run` returned 0 and the polls saw a running container that had
      never restarted;
    * so its index must be greater than the first `docker inspect`.
    """
    inspect_indexes = [index for index, line in enumerate(calls) if line.startswith("inspect")]
    rm_prev_indexes = [index for index, line in enumerate(calls) if line == f"rm -f {prev}"]
    trailing_indexes = [index for index in rm_prev_indexes
                        if inspect_indexes and index > min(inspect_indexes)]
    discarded = bool(trailing_indexes)
    return {
        "reaches_settle": reaches_settle,
        "had_prev": had_prev,
        "first_inspect": inspect_indexes[0] if inspect_indexes else None,
        "rm_prev_indexes": rm_prev_indexes,
        "discarded_after_settle": discarded,
        "expect_discard": expect_discard,
        "matches_expected": discarded == expect_discard,
    }


# ── main ────────────────────────────────────────────────────────────────────


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, help="output directory")
    args = parser.parse_args(argv)

    if os.environ.get("TZ") != "UTC":
        raise SystemExit("TZ must be UTC; run with `TZ=UTC python3.11 -I`")

    updater, update_router = _load_modules()
    # The frozen modules log to stderr (including `logger.exception` on the
    # intentionally failing install cases). That output is not part of the
    # goldens; keep the run quiet so a real traceback stands out.
    import logging

    logging.getLogger("mediatree").setLevel(logging.CRITICAL)
    with patch.object(updater, "DATA_DIR", Path(PINNED_DATA_DIR)):
        scenarios = _scenarios()
        configs = []
        for scenario in scenarios:
            config = _inspect(updater, scenario["payload"])
            if config is None:  # pragma: no cover - defensive
                raise SystemExit(f"inspect failed for {scenario['id']}")
            configs.append({"scenario": scenario["id"], "note": scenario["note"], "config": config})

        sections = {
            "updater.constants.json": build_constants_section(updater),
            "updater.version_cmp.json": build_version_cmp_section(updater),
            "updater.version_state.json": build_version_state_section(updater),
            "updater.available_versions.json": build_available_versions_section(updater),
            "updater.release_entry.json": build_release_entry_section(updater),
            "updater.redaction.json": build_redaction_section(updater),
            "updater.status_contract.json": build_status_contract_section(updater, update_router),
            "docker.inspect.json": build_inspect_section(updater, scenarios),
            "docker.compose_yaml.json": build_compose_section(updater, configs),
            "docker.run_cmd.json": build_run_cmd_section(updater, configs),
            "docker.run_script.json": build_run_script_section(updater, configs),
            "docker.helper.json": build_helper_section(updater, configs),
            "docker.leak_scan.json": build_leak_scan_section(updater, configs),
            "docker.shell_behaviour.json": build_shell_behaviour_section(updater, configs),
            "entrypoint.selection.json": build_entrypoint_section(),
            "app_package.fs_flow.json": build_app_package_section(updater),
            "validation.test_mapping.json": build_regression_mapping_section(),
        }

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    outputs = {}
    for file_name in sorted(sections):
        outputs[file_name] = _write_json(out_dir / file_name, sections[file_name])

    source_hashes = {rel: _sha256_file(python_source.file(rel)) for rel in SOURCE_FILES}

    try:
        python_version = subprocess.run(
            [sys.executable, "--version"], capture_output=True, text=True, check=False
        ).stdout.strip()
    except OSError:  # pragma: no cover - defensive
        python_version = f"{sys.version_info.major}.{sys.version_info.minor}"

    manifest = {
        "schema": SCHEMA_VERSION,
        "topic": "updater_delivery",
        "task_card": "B9",
        "baseline_commit": BASELINE_COMMIT,
        "generator": "tools/golden/updater_delivery.py",
        "python_version": python_version,
        "python_isolated": bool(sys.flags.isolated),
        "tz": os.environ.get("TZ"),
        "strict_shell": STRICT_SH,
        "pinned": {"data_dir": PINNED_DATA_DIR, "now": PINNED_NOW},
        "counts": {
            "docker_scenarios": len(configs),
            "compose_documents": len(configs),
            "run_commands": len(configs),
            "run_scripts": len(configs),
            "shell_scenarios": len(sections["docker.shell_behaviour.json"]["scenarios"]),
            "entrypoint_cases": len(sections["entrypoint.selection.json"]["cases"]),
            "leak_scan_scenarios": len(sections["docker.leak_scan.json"]["results"]),
        },
        "source_sha256": source_hashes,
        "outputs": outputs,
    }
    _write_json(out_dir / "MANIFEST.json", manifest)

    combined = "".join(f"{name} {digest}\n" for name, digest in sorted(outputs.items()))
    combined += f"MANIFEST.json {_sha256_file(out_dir / 'MANIFEST.json')}\n"
    print(f"outputs: {len(outputs)} files in {out_dir}")
    print(f"aggregate-sha256 {_sha256_bytes(combined.encode('utf-8'))}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
