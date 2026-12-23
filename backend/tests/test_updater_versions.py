import unittest
import json
import tempfile
from pathlib import Path
from unittest.mock import AsyncMock, patch

from app import updater


class UpdaterVersionStateTest(unittest.IsolatedAsyncioTestCase):
    def test_get_version_state_marks_outdated_overlay(self):
        with patch.object(updater, "APP_SOURCE", "app-package"), \
                patch.object(updater, "get_current_version", return_value="1.0.03"), \
                patch.object(updater, "get_base_version", return_value="1.0.04"):
            state = updater.get_version_state()

        self.assertEqual(state["current_version"], "1.0.04")
        self.assertEqual(state["runtime_version"], "1.0.03")
        self.assertEqual(state["base_version"], "1.0.04")
        self.assertEqual(state["effective_version"], "1.0.04")
        self.assertTrue(state["overlay_active"])
        self.assertTrue(state["overlay_is_outdated"])
        self.assertIn("当前已更新到 1.0.04", state["status_note"])

    async def test_get_available_versions_exposes_base_version_and_overlay_state(self):
        release = {
            "version": "1.0.04",
            "display_version": "v1.0.04",
            "name": "v1.0.04",
            "published_at": "2026-05-29T00:00:00Z",
            "html_url": "https://example.com/release/v1.0.04",
            "body": "",
            "source": "github",
            "assets": [],
        }
        release_entry = {
            "version": "1.0.04",
            "display_version": "v1.0.04",
            "published_at": "2026-05-29T00:00:00Z",
            "html_url": "https://example.com/release/v1.0.04",
            "source": "github-release",
            "update_type": "docker-image-required",
            "size": 0,
            "requires_image_update": True,
            "reason": "该版本需要完整镜像更新。",
        }
        version_state = {
            "current_version": "1.0.04",
            "runtime_version": "1.0.03",
            "current_source": "app-package",
            "base_version": "1.0.04",
            "effective_version": "1.0.04",
            "overlay_active": True,
            "overlay_is_outdated": True,
            "status_note": "当前已更新到 1.0.04。运行中的应用包仍是 1.0.03，镜像内置版本是 1.0.04。",
        }

        with patch.object(updater, "get_version_state", return_value=version_state), \
                patch.object(updater, "fetch_github_releases", AsyncMock(return_value=[release])), \
                patch.object(updater, "_build_release_entry", AsyncMock(return_value=release_entry)):
            result = await updater.get_available_versions()

        self.assertEqual(result["current_version"], "1.0.04")
        self.assertEqual(result["base_version"], "1.0.04")
        self.assertEqual(result["effective_version"], "1.0.04")
        self.assertTrue(result["overlay_active"])
        self.assertTrue(result["overlay_is_outdated"])
        self.assertFalse(result["has_update"])
        self.assertEqual(result["versions"][0]["display_version"], "v1.0.04")

    def test_extracts_dockerhub_latest_version_from_image_labels(self):
        config = {
            "config": {
                "Labels": {
                    "org.opencontainers.image.version": "1.0.04",
                },
            },
        }

        version = updater._extract_version_from_image_config(config)

        self.assertEqual(version, "1.0.04")

    async def test_get_available_versions_skips_dockerhub_latest_sync_by_default(self):
        latest_release = {
            "version": "1.0.05",
            "display_version": "v1.0.05",
            "name": "v1.0.05",
            "published_at": "2026-06-08T00:00:00Z",
            "html_url": "https://example.com/release/v1.0.05",
            "body": "",
            "source": "github",
            "assets": [],
        }
        release_entry = {
            "version": "1.0.05",
            "display_version": "v1.0.05",
            "published_at": "2026-06-08T00:00:00Z",
            "html_url": "https://example.com/release/v1.0.05",
            "source": "github-release",
            "update_type": "app-package",
            "size": 1024,
            "requires_image_update": False,
            "reason": "应用包级更新；不需要完整 Docker 镜像更新。",
        }
        version_state = {
            "current_version": "1.0.04",
            "runtime_version": "1.0.04",
            "current_source": "base",
            "base_version": "1.0.04",
            "effective_version": "1.0.04",
            "overlay_active": False,
            "overlay_is_outdated": False,
            "status_note": "当前已更新到 1.0.04。",
        }

        with patch.object(updater, "get_version_state", return_value=version_state), \
                patch.object(updater, "fetch_github_releases", AsyncMock(return_value=[latest_release])), \
                patch.object(updater, "_build_release_entry", AsyncMock(return_value=release_entry)), \
                patch.object(updater, "fetch_dockerhub_latest_baseline", AsyncMock()) as dockerhub_latest:
            result = await updater.get_available_versions()

        dockerhub_latest.assert_not_awaited()
        self.assertIsNone(result["dockerhub_latest"])
        self.assertIsNone(result["latest_sync_warning"])
        self.assertTrue(result["has_update"])

    async def test_get_available_versions_warns_when_dockerhub_latest_lags_app_package_release(self):
        latest_release = {
            "version": "1.0.05",
            "display_version": "v1.0.05",
            "name": "v1.0.05",
            "published_at": "2026-06-08T00:00:00Z",
            "html_url": "https://example.com/release/v1.0.05",
            "body": "",
            "source": "github",
            "assets": [],
        }
        release_entry = {
            "version": "1.0.05",
            "display_version": "v1.0.05",
            "published_at": "2026-06-08T00:00:00Z",
            "html_url": "https://example.com/release/v1.0.05",
            "source": "github-release",
            "update_type": "app-package",
            "size": 1024,
            "requires_image_update": False,
            "reason": "应用包级更新；不需要完整 Docker 镜像更新。",
        }
        dockerhub_latest = {
            "version": "1.0.04",
            "display_version": "latest",
            "published_at": "2026-06-07T00:00:00Z",
            "html_url": "https://hub.docker.com/r/zasenjc/mediatree/tags?name=latest",
            "source": "dockerhub-latest",
            "status": "ok",
            "reason": "",
        }
        version_state = {
            "current_version": "1.0.05",
            "runtime_version": "1.0.05",
            "current_source": "app-package",
            "base_version": "1.0.04",
            "effective_version": "1.0.05",
            "overlay_active": True,
            "overlay_is_outdated": False,
            "status_note": "当前已更新到 1.0.05。镜像内置版本为 1.0.04。",
        }

        with patch.object(updater, "get_version_state", return_value=version_state), \
                patch.object(updater, "fetch_github_releases", AsyncMock(return_value=[latest_release])), \
                patch.object(updater, "_build_release_entry", AsyncMock(return_value=release_entry)), \
                patch.object(updater, "fetch_dockerhub_latest_baseline", AsyncMock(return_value=dockerhub_latest)):
            result = await updater.get_available_versions(include_registry_sync=True)

        warning = result["latest_sync_warning"]

        self.assertFalse(result["has_update"])
        self.assertEqual(result["dockerhub_latest"]["version"], "1.0.04")
        self.assertEqual(warning["type"], "dockerhub-latest-outdated")
        self.assertEqual(warning["release_version"], "1.0.05")
        self.assertEqual(warning["dockerhub_latest_version"], "1.0.04")
        self.assertIn("scripts/push-docker-release.sh 1.0.05", warning["action"])

    async def test_get_available_versions_requires_image_when_crossing_image_release(self):
        releases = [
            {
                "version": "1.0.14",
                "display_version": "v1.0.14",
                "name": "v1.0.14",
                "published_at": "2026-06-09T00:00:00Z",
                "html_url": "https://example.com/release/v1.0.14",
                "body": "",
                "source": "github",
                "assets": [],
            },
            {
                "version": "1.0.13",
                "display_version": "v1.0.13",
                "name": "v1.0.13",
                "published_at": "2026-06-08T00:00:00Z",
                "html_url": "https://example.com/release/v1.0.13",
                "body": "",
                "source": "github",
                "assets": [],
            },
        ]
        release_entries = {
            "1.0.14": {
                "version": "1.0.14",
                "display_version": "v1.0.14",
                "published_at": "2026-06-09T00:00:00Z",
                "html_url": "https://example.com/release/v1.0.14",
                "source": "github-release",
                "update_type": "app-package",
                "size": 1024,
                "requires_image_update": False,
                "reason": "应用包级更新；不需要完整 Docker 镜像更新。",
            },
            "1.0.13": {
                "version": "1.0.13",
                "display_version": "v1.0.13",
                "published_at": "2026-06-08T00:00:00Z",
                "html_url": "https://example.com/release/v1.0.13",
                "source": "github-release",
                "update_type": "docker-image-required",
                "size": 0,
                "requires_image_update": True,
                "reason": "本版本需要完整 Docker 镜像更新。",
            },
        }
        version_state = {
            "current_version": "1.0.12",
            "runtime_version": "1.0.12",
            "current_source": "base",
            "base_version": "1.0.12",
            "effective_version": "1.0.12",
            "overlay_active": False,
            "overlay_is_outdated": False,
            "status_note": "当前已更新到 1.0.12。",
        }

        async def build_entry(release):
            return dict(release_entries[release["version"]])

        with patch.object(updater, "get_version_state", return_value=version_state), \
                patch.object(updater, "fetch_github_releases", AsyncMock(return_value=releases)), \
                patch.object(updater, "_build_release_entry", AsyncMock(side_effect=build_entry)):
            result = await updater.get_available_versions()

        latest = result["versions"][0]
        self.assertTrue(latest["requires_image_update"])
        self.assertEqual(latest["update_type"], "docker-image-required")
        self.assertEqual(latest["required_image_version"], "1.0.13")
        self.assertIn("v1.0.13", latest["reason"])
        self.assertIn("完整镜像更新", latest["reason"])

    async def test_perform_app_package_update_rejects_when_crossing_image_release(self):
        target_entry = {
            "version": "1.0.14",
            "display_version": "v1.0.14",
            "published_at": "2026-06-09T00:00:00Z",
            "html_url": "https://example.com/release/v1.0.14",
            "source": "github-release",
            "update_type": "app-package",
            "size": 1024,
            "requires_image_update": False,
            "reason": "应用包级更新；不需要完整 Docker 镜像更新。",
            "archive_url": "https://example.com/mediatree-app-1.0.14.tar.gz",
            "base_api": updater.BASE_API_VERSION,
        }
        image_entry = {
            "version": "1.0.13",
            "display_version": "v1.0.13",
            "published_at": "2026-06-08T00:00:00Z",
            "html_url": "https://example.com/release/v1.0.13",
            "source": "github-release",
            "update_type": "docker-image-required",
            "size": 0,
            "requires_image_update": True,
            "reason": "本版本需要完整 Docker 镜像更新。",
        }

        with patch.object(updater, "get_base_version", return_value="1.0.12"), \
                patch.object(updater, "_get_release_entries", AsyncMock(return_value=[target_entry, image_entry])):
            result = await updater.perform_app_package_update("1.0.14")

        self.assertFalse(result["ok"])
        self.assertTrue(result["requires_image_update"])
        self.assertIn("v1.0.13", result["error"])

    def test_get_update_status_clears_stale_error_for_current_version(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            releases_dir = root / "releases"
            updates_dir = root / "updates"
            status_file = updates_dir / "status.json"
            updates_dir.mkdir(parents=True)
            status_file.write_text(json.dumps({
                "status": "error",
                "version": "1.0.04",
                "downloaded": 0,
                "total": 0,
                "message": "Docker CLI not found in container.",
                "update_type": "docker-image",
                "logs": ["Docker CLI not found in container."],
            }), encoding="utf-8")

            with patch.object(updater, "RELEASES_DIR", releases_dir), \
                    patch.object(updater, "UPDATES_DIR", updates_dir), \
                    patch.object(updater, "UPDATE_STATUS_FILE", status_file), \
                    patch.object(updater, "get_version_state", return_value={"current_version": "1.0.04"}):
                status = updater.get_update_status()

        self.assertEqual(status["status"], "success")
        self.assertEqual(status["version"], "1.0.04")
        self.assertEqual(status["message"], "更新已完成。")
        self.assertEqual(status["logs"], [])

    def test_cleanup_old_app_packages_keeps_current_and_previous_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            releases_dir = root / "releases"
            updates_dir = root / "updates"
            releases_dir.mkdir(parents=True)
            updates_dir.mkdir(parents=True)

            def make_app(version: str) -> None:
                app_dir = releases_dir / version
                (app_dir / "app").mkdir(parents=True)
                (app_dir / "frontend" / "dist").mkdir(parents=True)
                (app_dir / "app" / "main.py").write_text("app = None\n", encoding="utf-8")
                (app_dir / "frontend" / "dist" / "index.html").write_text("<html></html>\n", encoding="utf-8")
                (app_dir / "VERSION").write_text(f"{version}\n", encoding="utf-8")

            for version in ("1.0.01", "1.0.02", "1.0.03", "1.0.04"):
                make_app(version)
                (updates_dir / f"mediatree-app-{version}.tar.gz").write_bytes(b"archive")
            (releases_dir / "1.0.05.staging").mkdir()
            (releases_dir / "manual-notes").mkdir()
            (releases_dir / "current").write_text("1.0.04\n", encoding="utf-8")
            (releases_dir / "previous").write_text("1.0.03\n", encoding="utf-8")

            with patch.object(updater, "RELEASES_DIR", releases_dir), \
                    patch.object(updater, "UPDATES_DIR", updates_dir):
                removed = updater._cleanup_old_app_packages("1.0.04")

            self.assertEqual(removed["release_dirs"], ["1.0.01", "1.0.02", "1.0.05.staging"])
            self.assertEqual(removed["archives"], ["mediatree-app-1.0.01.tar.gz", "mediatree-app-1.0.02.tar.gz"])
            self.assertTrue((releases_dir / "1.0.03").exists())
            self.assertTrue((releases_dir / "1.0.04").exists())
            self.assertTrue((updates_dir / "mediatree-app-1.0.03.tar.gz").exists())
            self.assertTrue((updates_dir / "mediatree-app-1.0.04.tar.gz").exists())
            self.assertTrue((releases_dir / "manual-notes").exists())
            self.assertFalse((releases_dir / "1.0.01").exists())
            self.assertFalse((updates_dir / "mediatree-app-1.0.01.tar.gz").exists())

    def test_mark_update_success_after_restart_cleans_old_app_packages(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            releases_dir = root / "releases"
            updates_dir = root / "updates"
            status_file = updates_dir / "status.json"
            releases_dir.mkdir(parents=True)
            updates_dir.mkdir(parents=True)

            def make_app(version: str) -> None:
                app_dir = releases_dir / version
                (app_dir / "app").mkdir(parents=True)
                (app_dir / "frontend" / "dist").mkdir(parents=True)
                (app_dir / "app" / "main.py").write_text("app = None\n", encoding="utf-8")
                (app_dir / "frontend" / "dist" / "index.html").write_text("<html></html>\n", encoding="utf-8")
                (app_dir / "VERSION").write_text(f"{version}\n", encoding="utf-8")

            for version in ("1.0.02", "1.0.03", "1.0.04"):
                make_app(version)
                (updates_dir / f"mediatree-app-{version}.tar.gz").write_bytes(b"archive")
            (releases_dir / "current").write_text("1.0.04\n", encoding="utf-8")
            (releases_dir / "previous").write_text("1.0.03\n", encoding="utf-8")
            status_file.write_text(json.dumps({
                "status": "restarting",
                "version": "1.0.04",
                "downloaded": 0,
                "total": 0,
                "message": "正在重启服务...",
                "update_type": "app-package",
                "logs": [],
            }), encoding="utf-8")

            with patch.object(updater, "RELEASES_DIR", releases_dir), \
                    patch.object(updater, "UPDATES_DIR", updates_dir), \
                    patch.object(updater, "UPDATE_STATUS_FILE", status_file), \
                    patch.object(updater, "get_current_version", return_value="1.0.04"):
                updater.mark_update_success_after_restart()

            status = json.loads(status_file.read_text(encoding="utf-8"))

            self.assertEqual(status["status"], "success")
            self.assertEqual(status["version"], "1.0.04")
            self.assertTrue((releases_dir / "1.0.04").exists())
            self.assertTrue((releases_dir / "1.0.03").exists())
            self.assertFalse((releases_dir / "1.0.02").exists())
            self.assertTrue((updates_dir / "mediatree-app-1.0.04.tar.gz").exists())
            self.assertTrue((updates_dir / "mediatree-app-1.0.03.tar.gz").exists())
            self.assertFalse((updates_dir / "mediatree-app-1.0.02.tar.gz").exists())


class DockerUpdateOutcomeTest(unittest.TestCase):
    """A rolled-back full-image update must not report success.

    `mark_update_success_after_restart()` used to flip any `restarting` status to
    "更新已完成。" on the next boot. The container swap rolls back whenever the
    new container fails to start or does not survive the settle window, so the
    old version comes back up and writes the exact opposite of the truth — and
    clears the only pointer to data/updates/docker-update.log.
    """

    def _mark(self, *, target: str, effective: str, update_type: str = "docker-image",
              runtime: str = "") -> dict:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            releases_dir = root / "releases"
            updates_dir = root / "updates"
            status_file = updates_dir / "status.json"
            releases_dir.mkdir(parents=True)
            updates_dir.mkdir(parents=True)
            status_file.write_text(json.dumps({
                "status": "restarting",
                "version": target,
                "message": "正在执行 Docker 镜像更新，服务将短暂重启...",
                "update_type": update_type,
                "logs": ["$ docker run --rm docker:cli sh -c '<helper script>'"],
            }), encoding="utf-8")

            with patch.object(updater, "RELEASES_DIR", releases_dir), \
                    patch.object(updater, "UPDATES_DIR", updates_dir), \
                    patch.object(updater, "UPDATE_STATUS_FILE", status_file), \
                    patch.object(updater, "get_current_version", return_value=runtime or effective), \
                    patch.object(updater, "get_version_state", return_value={"current_version": effective}):
                updater.mark_update_success_after_restart()

            return json.loads(status_file.read_text(encoding="utf-8"))

    def test_rolled_back_image_update_reports_an_error(self):
        status = self._mark(target="1.2.00", effective="1.1.01")

        self.assertEqual(status["status"], "error")
        self.assertEqual(status["version"], "1.2.00")
        self.assertIn("未生效", status["message"])
        self.assertIn("1.1.01", status["message"])
        self.assertIn("docker-update.log", status["message"])
        # The helper log line must survive so the user can still diagnose it.
        self.assertTrue(status["logs"])

    def test_landed_image_update_reports_success(self):
        status = self._mark(target="1.2.00", effective="1.2.00")

        self.assertEqual(status["status"], "success")
        self.assertEqual(status["version"], "1.2.00")
        self.assertEqual(status["message"], "更新已完成。")

    def test_stale_app_package_overlay_does_not_fake_a_rollback(self):
        # A full-image update to 1.2.00 with a 1.1.01 app-package still in the
        # data volume: get_current_version() reads the overlay, so only the
        # effective version proves the image landed.
        status = self._mark(target="1.2.00", effective="1.2.00", runtime="1.1.01")

        self.assertEqual(status["status"], "success")

    def test_unknown_version_is_not_treated_as_a_rollback(self):
        status = self._mark(target="1.2.00", effective="unknown")

        self.assertEqual(status["status"], "success")

    def test_app_package_restart_is_not_version_checked(self):
        # The restarted process is by definition running the installed package,
        # and its VERSION may lag the image base without that being a failure.
        status = self._mark(target="1.2.00", effective="1.1.01", update_type="app-package")

        self.assertEqual(status["status"], "success")


if __name__ == "__main__":
    unittest.main()
