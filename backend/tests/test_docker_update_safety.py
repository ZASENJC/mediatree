"""Regression tests for the full Docker image update path.

Covers three defects that made `perform_docker_update` unsafe:

1. The executed `docker run` command was built from `_format_command_for_logs`,
   which redacts sensitive values. The rebuilt container therefore received
   `AUTH_PASS=***` / `TMDB_ACCESS_TOKEN=***` — corrupted credentials plus a
   publicly guessable password.
2. `_inspect_container_config` ignored named volumes, `Config.User`,
   `SecurityOpt`, `Init`, `StopTimeout`, `LogConfig`, `Devices` and
   `ExtraHosts`, so an update silently dropped the data volume and the
   hardened runtime settings from docker-compose.example.yml.
3. The update script destroyed the old container before starting the new one
   and discarded all output, so a failed start left the service permanently
   down with nothing to diagnose.
"""

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from app import updater


def _inspect_payload(**overrides) -> list[dict]:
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
            "Devices": [{"PathOnHost": "/dev/dri", "PathInContainer": "/dev/dri", "CgroupPermissions": "rwm"}],
            "ExtraHosts": ["host.docker.internal:host-gateway"],
        },
        "Mounts": [
            {"Type": "volume", "Name": "mediatree_data", "Destination": "/app/data", "Mode": "z", "RW": True},
            {"Type": "bind", "Source": "/host/movies", "Destination": "/media/movies", "Mode": "ro", "RW": False},
        ],
    }
    payload.update(overrides)
    return [payload]


def _config(**overrides) -> dict:
    with patch.object(
        updater.subprocess, "run",
        return_value=SimpleNamespace(returncode=0, stdout=json.dumps(_inspect_payload())),
    ):
        config = updater._inspect_container_config("mediatree")
    assert config is not None
    config.update(overrides)
    return config


class InspectContainerConfigTest(unittest.TestCase):
    def test_captures_runtime_hardening_and_named_volume(self):
        config = _config()

        self.assertEqual(config["user"], "1000:1000")
        self.assertEqual(config["security_opt"], ["no-new-privileges:true"])
        self.assertEqual(config["group_add"], ["video"])
        self.assertTrue(config["init"])
        self.assertEqual(config["stop_timeout"], 30)
        self.assertEqual(config["log_config"], {"Type": "json-file", "Config": {"max-size": "10m"}})
        self.assertEqual(config["extra_hosts"], ["host.docker.internal:host-gateway"])
        self.assertEqual(len(config["devices"]), 1)
        volume_types = {m.get("Type") for m in config["mounts"]}
        self.assertIn("volume", volume_types)


class DockerRunCommandTest(unittest.TestCase):
    def test_named_volume_is_preserved(self):
        cmd = updater._build_docker_run_cmd(_config(), "1.2.03")

        self.assertIn("mediatree_data:/app/data:z", cmd)
        self.assertIn("/host/movies:/media/movies:ro", cmd)

    def test_runtime_hardening_flags_are_replayed(self):
        cmd = updater._build_docker_run_cmd(_config(), "1.2.03")
        joined = " ".join(cmd)

        self.assertIn("--user 1000:1000", joined)
        self.assertIn("--security-opt no-new-privileges:true", joined)
        self.assertIn("--group-add video", joined)
        self.assertIn("--init", cmd)
        self.assertIn("--stop-timeout 30", joined)
        self.assertIn("--log-opt max-size=10m", joined)
        self.assertIn("--device /dev/dri:/dev/dri", joined)
        self.assertIn("--add-host host.docker.internal:host-gateway", joined)

    def test_real_env_values_are_kept_in_the_command(self):
        cmd = updater._build_docker_run_cmd(_config(), "1.2.03")

        self.assertIn("AUTH_PASS=s3cr3t", cmd)
        self.assertIn("TMDB_ACCESS_TOKEN=tok123", cmd)


class DockerRunScriptTest(unittest.TestCase):
    def _script(self, **overrides) -> str:
        config = _config(**overrides)
        run_cmd = updater._build_docker_run_cmd(config, "1.2.03")
        return updater._build_docker_run_script(config, run_cmd)

    def test_script_executes_real_secret_values_not_redacted_placeholders(self):
        script = self._script()

        self.assertIn("AUTH_PASS=s3cr3t", script)
        self.assertIn("TMDB_ACCESS_TOKEN=tok123", script)
        self.assertNotIn("AUTH_PASS=***", script)
        self.assertNotIn("TMDB_ACCESS_TOKEN=***", script)

    def test_script_keeps_previous_container_for_rollback(self):
        script = self._script()
        prev = f"mediatree{updater._PREV_CONTAINER_SUFFIX}"

        self.assertIn(f"docker rename mediatree {prev}", script)
        self.assertIn(f"docker rename {prev} mediatree", script)
        self.assertIn(f"docker start mediatree", script)
        # The old container must not be destroyed before the new one is running.
        rename_at = script.index(f"docker rename mediatree {prev}")
        run_at = script.index("docker run -d")
        self.assertLess(rename_at, run_at)
        self.assertNotIn("docker rm -f mediatree;", script)

    def test_log_redaction_is_still_applied_to_log_output_only(self):
        config = _config()
        run_cmd = updater._build_docker_run_cmd(config, "1.2.03")

        self.assertIn("AUTH_PASS=***", updater._format_command_for_logs(run_cmd))


class HelperLogMountTest(unittest.TestCase):
    def test_named_data_volume_is_mounted_into_helper(self):
        # In the container the data dir is /app/data, which is what the fixture
        # mounts. Locally DATA_DIR points at the repo, so pin it here.
        with patch.object(updater, "DATA_DIR", Path("/app/data")):
            mount_args = updater._helper_log_mount(_config())

        self.assertEqual(mount_args, ["-v", f"mediatree_data:{updater.HELPER_LOG_MOUNT_TARGET}"])

    def test_bind_mounted_data_dir_is_mounted_into_helper(self):
        config = _config(mounts=[
            {"Type": "bind", "Source": "/host/mediatree/data", "Destination": str(updater.DATA_DIR), "Mode": "rw"},
        ])

        mount_args = updater._helper_log_mount(config)

        self.assertEqual(mount_args, ["-v", f"/host/mediatree/data:{updater.HELPER_LOG_MOUNT_TARGET}"])

    def test_missing_data_mount_yields_no_helper_mount(self):
        self.assertEqual(updater._helper_log_mount(_config(mounts=[])), [])


class ComposeYamlTest(unittest.TestCase):
    def test_named_volume_is_declared_as_external(self):
        yaml = updater._build_compose_yaml(_config(compose_service="mediatree"), "1.2.03")

        self.assertIn('- "mediatree_data:/app/data:z"', yaml)
        self.assertIn("\nvolumes:\n", yaml)
        self.assertIn('  "mediatree_data":\n    external: true', yaml)

    def test_runtime_hardening_is_preserved(self):
        yaml = updater._build_compose_yaml(_config(compose_service="mediatree"), "1.2.03")

        self.assertIn('user: "1000:1000"', yaml)
        self.assertIn("no-new-privileges:true", yaml)
        self.assertIn("init: true", yaml)
        self.assertIn('stop_grace_period: "30s"', yaml)
        self.assertIn("group_add:", yaml)
        self.assertIn("host.docker.internal:host-gateway", yaml)


class LogRedirectSnippetTest(unittest.TestCase):
    """A log that cannot be opened must not abort the container swap.

    The snippet used to be `exec >>LOG 2>&1 || exec >/dev/null 2>&1`. `exec` is
    a POSIX special built-in: a redirection failure terminates a non-interactive
    shell *before* `||` is evaluated. The helper image is Alpine (BusyBox ash),
    which follows that rule, so an unwritable `/out` silently skipped the whole
    swap. bash does not abort, which is why it looked fine locally.
    """

    #: `sh` on macOS is bash and does not reproduce the abort. dash does.
    STRICT_SH = "/bin/dash"

    def _run_under_strict_sh(self, script: str, stub_dir: Path) -> subprocess.CompletedProcess:
        env = dict(os.environ, PATH=f"{stub_dir}{os.pathsep}{os.environ.get('PATH', '')}")
        return subprocess.run(
            [self.STRICT_SH, "-c", script],
            capture_output=True, text=True, env=env, timeout=30,
        )

    def _docker_stub(self, tmp: Path) -> Path:
        """A `docker` on PATH that records each invocation instead of running it.

        `docker inspect` answers "running, no restarts" so the swap reaches its
        success branch — this class is about the redirection, not the settle.
        """
        stub_dir = tmp / "bin"
        stub_dir.mkdir()
        stub = stub_dir / "docker"
        stub.write_text(
            "#!/bin/sh\n"
            f'echo "$@" >> {tmp / "docker-calls.txt"}\n'
            'if [ "$1" = inspect ]; then\n'
            '  case "$3" in *State.Running*) echo true ;; *RestartCount*) echo 0 ;; esac\n'
            'fi\n'
            'exit 0\n',
            encoding="utf-8",
        )
        stub.chmod(0o755)
        return stub_dir

    def setUp(self):
        if not Path(self.STRICT_SH).exists():
            self.skipTest(f"{self.STRICT_SH} not available")
        # The settle window is exercised by ContainerSettleTest; keep it short.
        settle = patch.object(updater, "_CONTAINER_SETTLE_SECONDS", 1)
        settle.start()
        self.addCleanup(settle.stop)

    def test_unwritable_log_still_runs_the_container_swap(self):
        with tempfile.TemporaryDirectory() as tmp_name:
            tmp = Path(tmp_name)
            stub_dir = self._docker_stub(tmp)
            config = _config()
            run_cmd = updater._build_docker_run_cmd(config, "1.2.03")
            script = updater._build_docker_run_script(config, run_cmd)
            # HELPER_LOG_MOUNT_TARGET does not exist outside the helper
            # container, so mkdir -p and the redirection both fail here — the
            # same shape as a read-only or root-squashed data mount.
            result = self._run_under_strict_sh(script, stub_dir)

            calls = (tmp / "docker-calls.txt").read_text(encoding="utf-8") if (tmp / "docker-calls.txt").exists() else ""

        self.assertEqual(result.returncode, 0, f"script aborted: {result.stderr}")
        self.assertIn("rename mediatree", calls)
        self.assertIn("run -d", calls)
        self.assertIn("new container stayed up", result.stdout)

    def test_writable_log_captures_output_instead_of_stdout(self):
        with tempfile.TemporaryDirectory() as tmp_name:
            tmp = Path(tmp_name)
            stub_dir = self._docker_stub(tmp)
            config = _config()
            run_cmd = updater._build_docker_run_cmd(config, "1.2.03")
            script = updater._build_docker_run_script(config, run_cmd)
            with patch.object(updater, "HELPER_LOG_MOUNT_TARGET", str(tmp / "out")):
                script = updater._build_docker_run_script(config, run_cmd)
                log_path = tmp / "out" / "updates" / "docker-update.log"

                result = self._run_under_strict_sh(script, stub_dir)

            self.assertEqual(result.returncode, 0, f"script aborted: {result.stderr}")
            self.assertEqual(result.stdout, "", "output should go to the log, not stdout")
            self.assertIn("starting container swap", log_path.read_text(encoding="utf-8"))

    def test_snippet_does_not_use_a_special_builtin_to_probe(self):
        snippet = updater._log_redirect_snippet()

        # `exec ... || fallback` and `: >>LOG` both abort under dash/ash.
        self.assertNotIn("|| exec", snippet)
        self.assertNotRegex(snippet, r"(^|;)\s*:\s+>")


class ContainerSettleTest(unittest.TestCase):
    """`docker run -d` exiting 0 is not proof the new container works.

    It returns as soon as the container is created and started. A bad image, a
    missing volume or a config error kills it seconds later — and the script
    used to `docker rm -f` the parked rollback container immediately on that
    zero exit, destroying the only copy of a working deployment.

    These tests execute the real script under dash against a scripted `docker`
    stub, so they observe what actually happens to the rollback container.
    """

    STRICT_SH = "/bin/dash"

    def setUp(self):
        if not Path(self.STRICT_SH).exists():
            self.skipTest(f"{self.STRICT_SH} not available")
        # 15 real seconds per scenario is too slow for a unit test.
        self._settle = patch.object(updater, "_CONTAINER_SETTLE_SECONDS", 3)
        self._settle.start()
        self.addCleanup(self._settle.stop)

    def _docker_stub(self, tmp: Path, *, running: str, restarts: str) -> Path:
        """A `docker` stub that logs calls and reports a scripted container state.

        `running` / `restarts` are shell snippets evaluated per inspect call, so
        a scenario can change its answer over time (e.g. crash on the 2nd poll).
        """
        stub_dir = tmp / "bin"
        stub_dir.mkdir()
        stub = stub_dir / "docker"
        stub.write_text(
            "#!/bin/sh\n"
            f'echo "$@" >> {tmp / "calls.txt"}\n'
            'if [ "$1" = inspect ]; then\n'
            f'  polls=$(cat {tmp / "polls.txt"} 2>/dev/null || echo 0); polls=$((polls+1));\n'
            f'  echo "$polls" > {tmp / "polls.txt"}\n'
            '  case "$3" in\n'
            f'    *State.Running*) {running} ;;\n'
            f'    *RestartCount*) {restarts} ;;\n'
            '  esac\n'
            '  exit 0\n'
            'fi\n'
            'exit 0\n',
            encoding="utf-8",
        )
        stub.chmod(0o755)
        return stub_dir

    def _run(self, *, running: str, restarts: str) -> tuple[subprocess.CompletedProcess, str]:
        with tempfile.TemporaryDirectory() as tmp_name:
            tmp = Path(tmp_name)
            stub_dir = self._docker_stub(tmp, running=running, restarts=restarts)
            config = _config()
            run_cmd = updater._build_docker_run_cmd(config, "1.2.03")
            script = updater._build_docker_run_script(config, run_cmd)
            env = dict(os.environ, PATH=f"{stub_dir}{os.pathsep}{os.environ.get('PATH', '')}")
            result = subprocess.run(
                [self.STRICT_SH, "-c", script],
                capture_output=True, text=True, env=env, timeout=60,
            )
            calls = (tmp / "calls.txt").read_text(encoding="utf-8")
        return result, calls

    def test_healthy_container_discards_the_rollback_container(self):
        result, calls = self._run(running="echo true", restarts="echo 0")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("new container stayed up", result.stdout)
        self.assertIn(f"rm -f mediatree{updater._PREV_CONTAINER_SUFFIX}", calls)
        self.assertNotIn("rollback finished", result.stdout)

    def test_container_that_dies_after_start_is_rolled_back(self):
        # Reports running for the first poll pair, then stopped.
        result, calls = self._run(
            running='if [ "$polls" -le 2 ]; then echo true; else echo false; fi',
            restarts="echo 0",
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("new container stopped after", result.stdout)
        self.assertIn("rollback finished", result.stdout)
        self.assertIn(f"rename mediatree{updater._PREV_CONTAINER_SUFFIX} mediatree", calls)
        self.assertIn("start mediatree", calls)

    def test_restart_looping_container_is_rolled_back(self):
        result, calls = self._run(running="echo true", restarts='if [ "$polls" -le 2 ]; then echo 0; else echo 3; fi')

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("restart-looping", result.stdout)
        self.assertIn("rollback finished", result.stdout)
        self.assertIn(f"rename mediatree{updater._PREV_CONTAINER_SUFFIX} mediatree", calls)

    def test_rollback_container_is_not_destroyed_before_the_settle_window(self):
        """The `rm -f <prev>` must never precede the inspect polls."""
        _, calls = self._run(running="echo true", restarts="echo 0")
        lines = calls.splitlines()

        first_inspect = next(i for i, line in enumerate(lines) if line.startswith("inspect"))
        prev = f"mediatree{updater._PREV_CONTAINER_SUFFIX}"
        # The leading `rm -f <prev>` clears a stale attempt; the *discarding* one
        # is the last, and it must come after the polls.
        last_prev_rm = max(i for i, line in enumerate(lines) if line == f"rm -f {prev}")
        self.assertGreater(last_prev_rm, first_inspect)


class HelperCommandLoggingTest(unittest.TestCase):
    """The executed script carries real secrets, so it must never be logged.

    Before `_format_helper_command_for_logs` existed, the persisted log line
    read `AUTH_PASS=*** rect;horse` — `_redact_arg` split the whole script on
    its first `=` and `_redact_text` stopped the value at the first space.
    """

    def _persisted_log_line(self, auth_pass: str) -> str:
        config = _config(env=[f"AUTH_PASS={auth_pass}", "TMDB_ACCESS_TOKEN=tok123"])
        run_cmd = updater._build_docker_run_cmd(config, "1.2.03")
        script = updater._build_docker_run_script(config, run_cmd)
        up_cmd = [
            "docker", "run", "--rm",
            "-v", "/var/run/docker.sock:/var/run/docker.sock",
            "docker:cli", "sh", "-c", script,
        ]
        line = "$ " + updater._format_helper_command_for_logs(up_cmd)
        # This is exactly what _write_update_status persists to status.json.
        return updater._trim_update_logs([line])[0]

    def test_password_containing_a_space_is_not_persisted(self):
        self.assertNotIn("rect;horse", self._persisted_log_line("Cor rect;horse"))

    def test_password_starting_with_a_delimiter_is_not_persisted(self):
        # `[^'"\s,;]+` requires one character, so a leading `;` matched nothing
        # at all and the whole value survived redaction.
        self.assertNotIn("leadsemi", self._persisted_log_line(";leadsemi"))

    def test_simple_password_is_not_persisted(self):
        self.assertNotIn("s3cr3t", self._persisted_log_line("s3cr3t"))

    def test_helper_invocation_stays_identifiable(self):
        line = self._persisted_log_line("s3cr3t")

        self.assertIn("docker run --rm", line)
        self.assertIn("docker:cli", line)
        self.assertIn("<helper script>", line)


if __name__ == "__main__":
    unittest.main()
