"""The source of the last Python version, which this repository no longer contains.

The golden data and the Python side of the comparisons come from it:

    git worktree add --detach ../mediatree-python 1.1.03
    export MT_PARITY_PYTHON=../mediatree-python

Use commit 7975fff instead of 1.1.03 to reproduce the golden data byte for byte.
"""

import functools
import os
import sys
from pathlib import Path

VARIABLE = "MT_PARITY_PYTHON"


@functools.cache  # some tools clear the environment later
def root() -> Path:
    given = os.environ.get(VARIABLE, "")
    path = Path(given).resolve()
    if not given or not (path / "backend" / "app" / "main.py").is_file():
        state = f"{VARIABLE}={given}: no backend/app/main.py there" if given else f"{VARIABLE} is not set"
        sys.exit(f"{state}\n\n{__doc__}")
    return path


def file(relative: str) -> Path:
    """A file the golden data was made from: of the Python version, else of this repository."""
    path = root() / relative
    return path if path.exists() else Path(__file__).resolve().parents[2] / relative
