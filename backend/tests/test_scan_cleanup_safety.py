"""Regression tests for scan cleanup safety.

`cleanup_deleted_files` used to delete every movie row whose file was missing,
with no check that the media root itself was still mounted. A temporarily
unavailable bind mount / NAS therefore wiped a whole library, permanently
orphaning watch progress, favorites and watched flags (new AUTOINCREMENT ids
are minted on the next scan).
"""

import tempfile
import unittest
from pathlib import Path

from app import database
from app.config import settings
from app.scanner import cleanup_deleted_files


class ScanCleanupSafetyTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.tmp_path = Path(self.tmp.name)
        self.old_data_dir = settings.data_dir
        settings.data_dir = str(self.tmp_path / "data")
        await database.close_db_pool()
        await database.init_db()
        self.media_root = self.tmp_path / "media"
        self.media_root.mkdir(parents=True)

    async def asyncTearDown(self):
        await database.close_db_pool()
        settings.data_dir = self.old_data_dir
        self.tmp.cleanup()

    async def _add_movie(self, name: str, *, create_file: bool = True) -> int:
        path = self.media_root / name
        if create_file:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"")
        return await database.upsert_movie({
            "path": str(path),
            "code": Path(name).stem,
            "title": Path(name).stem,
            "folder_levels": str(Path(name).parent) if Path(name).parent != Path(".") else "",
            "media_root": str(self.media_root),
            "created_at": "2026-01-01 00:00:00",
        })

    async def _remaining_ids(self) -> set[int]:
        db = await database.get_db()
        cur = await db.execute("SELECT id FROM movies WHERE media_root=?", (str(self.media_root),))
        return {row["id"] for row in await cur.fetchall()}

    async def test_missing_media_root_does_not_delete_any_row(self):
        ids = {await self._add_movie(f"m{i}.mkv") for i in range(3)}
        # Simulate an unmounted bind mount: the whole root disappears.
        for child in self.media_root.iterdir():
            child.unlink()
        self.media_root.rmdir()

        result = await cleanup_deleted_files(str(self.media_root), scanned_count=0)

        self.assertEqual(result.removed, 0)
        self.assertIsNotNone(result.skipped_reason)
        self.assertEqual(await self._remaining_ids(), ids)

    async def test_empty_media_root_does_not_delete_any_row(self):
        ids = {await self._add_movie(f"m{i}.mkv") for i in range(3)}
        # Simulate a mount point replaced by an empty directory (Docker Desktop
        # behaviour when the host volume goes away).
        for child in self.media_root.iterdir():
            child.unlink()

        result = await cleanup_deleted_files(str(self.media_root), scanned_count=0)

        self.assertEqual(result.removed, 0)
        self.assertIsNotNone(result.skipped_reason)
        self.assertEqual(await self._remaining_ids(), ids)

    async def test_mass_disappearance_above_ratio_is_skipped(self):
        ids = {await self._add_movie(f"m{i}.mkv") for i in range(30)}
        survivor = self.media_root / "m0.mkv"
        for child in sorted(self.media_root.iterdir()):
            if child != survivor:
                child.unlink()

        result = await cleanup_deleted_files(str(self.media_root), scanned_count=1)

        self.assertEqual(result.removed, 0)
        self.assertIsNotNone(result.skipped_reason)
        self.assertEqual(await self._remaining_ids(), ids)

    async def test_normal_single_deletion_is_still_cleaned_up(self):
        keep_ids = {await self._add_movie(f"keep{i}.mkv") for i in range(5)}
        gone_id = await self._add_movie("gone.mkv")
        (self.media_root / "gone.mkv").unlink()

        result = await cleanup_deleted_files(str(self.media_root), scanned_count=5)

        self.assertEqual(result.removed, 1)
        self.assertIsNone(result.skipped_reason)
        self.assertEqual(await self._remaining_ids(), keep_ids)
        self.assertNotIn(gone_id, await self._remaining_ids())

    async def test_watch_progress_survives_unavailable_media_root(self):
        movie_id = await self._add_movie("show/ep01.mkv")
        await database.save_progress(movie_id, position=321.0, duration=1200.0)
        for child in sorted(self.media_root.rglob("*"), reverse=True):
            child.unlink() if child.is_file() else child.rmdir()
        self.media_root.rmdir()

        await cleanup_deleted_files(str(self.media_root), scanned_count=0)

        # The movie row must survive: a new scan would otherwise mint a fresh
        # AUTOINCREMENT id and permanently orphan user_data (progress/favorites).
        self.assertIn(movie_id, await self._remaining_ids())
        progress = await database.get_progress(movie_id)
        self.assertAlmostEqual(float(progress["position"]), 321.0, places=3)

    async def test_cleanup_without_scanned_count_still_guards_missing_root(self):
        ids = {await self._add_movie(f"m{i}.mkv") for i in range(3)}
        for child in self.media_root.iterdir():
            child.unlink()
        self.media_root.rmdir()

        result = await cleanup_deleted_files(str(self.media_root))

        self.assertEqual(result.removed, 0)
        self.assertEqual(await self._remaining_ids(), ids)


if __name__ == "__main__":
    unittest.main()
