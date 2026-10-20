"""Regression tests for `.env` loading.

`Settings` declared `env_file = ".env"` as dead local variables inside
`save_config()`, so pydantic-settings never read a dotenv file at all. Docker
masked this (compose injects real environment variables), but a bare-metal run
silently ignored AUTH_USER / AUTH_PASS / TMDB_ACCESS_TOKEN, leaving
`auth_configured` False so anyone on the LAN could claim the admin account.
"""

import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from app import config
from app.config import Settings


REPO_ROOT = Path(config.__file__).resolve().parent.parent.parent


class EnvFileLoadingTest(unittest.TestCase):
    def setUp(self):
        self._env_patch = patch.dict(os.environ, {}, clear=False)
        self._env_patch.start()
        for key in ("AUTH_USER", "AUTH_PASS", "TMDB_ACCESS_TOKEN", "MEDIA_ROOT"):
            os.environ.pop(key, None)

    def tearDown(self):
        self._env_patch.stop()

    def test_settings_declares_a_dotenv_source(self):
        env_file = Settings.model_config.get("env_file")

        self.assertTrue(env_file, "Settings must declare an env_file source")
        candidates = [str(p) for p in (env_file if isinstance(env_file, (tuple, list)) else [env_file])]
        self.assertIn(str(REPO_ROOT / ".env"), candidates)

    def test_dotenv_extra_keys_are_ignored(self):
        # .env.example ships PUID/PGID, which are not Settings fields. With the
        # pydantic-settings default (extra="forbid") a dotenv file containing
        # them raises ValidationError at import time.
        self.assertEqual(Settings.model_config.get("extra"), "ignore")

    def test_values_are_read_from_a_dotenv_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            env_path = Path(tmp) / ".env"
            env_path.write_text(
                "AUTH_USER=dotenv-admin\n"
                "AUTH_PASS=dotenv-secret\n"
                "TMDB_ACCESS_TOKEN=dotenv-token\n"
                "PUID=1000\n"
                "PGID=1000\n",
                encoding="utf-8",
            )

            loaded = Settings(_env_file=str(env_path))

        self.assertEqual(loaded.auth_user, "dotenv-admin")
        self.assertEqual(loaded.auth_pass, "dotenv-secret")
        self.assertEqual(loaded.tmdb_access_token, "dotenv-token")
        self.assertTrue(loaded.auth_configured)

    def test_real_environment_still_wins_over_dotenv(self):
        with tempfile.TemporaryDirectory() as tmp:
            env_path = Path(tmp) / ".env"
            env_path.write_text("AUTH_USER=dotenv-admin\n", encoding="utf-8")
            os.environ["AUTH_USER"] = "env-admin"

            loaded = Settings(_env_file=str(env_path))

        self.assertEqual(loaded.auth_user, "env-admin")

    def test_save_config_has_no_dead_env_file_locals(self):
        import inspect

        source = inspect.getsource(Settings.save_config)

        self.assertNotIn("env_file", source)


if __name__ == "__main__":
    unittest.main()
