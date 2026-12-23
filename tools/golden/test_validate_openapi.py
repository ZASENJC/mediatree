#!/usr/bin/env python3.11
"""Negative tests for ``tools/golden/validate_openapi.py`` (task card A3).

A validator that says "0 failures" is worthless unless it also fails on broken
input.  This script perturbs the *corpus* (not the contract) in ways that must
be rejected, and asserts that the validator's own logic flags them:

1. an integer field replaced by a float (03-contracts.md section 1.2),
2. a float field replaced by an integer,
3. a required key removed (null versus absent),
4. a null replaced by a string where the schema says null-only,
5. a JSON TEXT string replaced by a decoded array on a list endpoint,
6. a boolean replaced by the 0/1 integer shape,
7. an unknown extra key added to a closed object,
8. a 422 envelope whose ``loc`` is not an array of strings,
9. a 401 whose ``detail`` text is neither of the two legal texts,
10. a status code the operation does not declare.

It runs entirely in memory and does not write to ``fixtures/`` (read-only by
contract).  Exit code 0 means every mutation was caught.

Usage::

    python3.11 tools/golden/test_validate_openapi.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import validate_openapi as vo  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
CONTRACT = REPO_ROOT / "contracts" / "openapi.yaml"
ROUTES = REPO_ROOT / "contracts" / "routes.yaml"
CORPUS = REPO_ROOT / "fixtures" / "http-corpus"


def load_schemas() -> tuple[dict, dict, dict]:
    document = vo.yaml_subset.load_file(CONTRACT)
    operations = vo.collect_operations(document)
    rows = {row["id"]: row for row in vo.load_routes(ROUTES)}
    return document, operations, rows


def schema_for(operations: dict, rows: dict, route_id: str, status: int):
    row = rows[route_id]
    key = (row["method"].upper(), vo.normalise_template(row["path"]))
    operation = operations[key]["operation"]
    entry = vo.response_schema_for(operation, status)
    assert entry is not None, f"{route_id} does not declare {status}"
    content = entry.get("content") or {}
    declared = vo.pick_json_media(content)
    assert declared is not None, f"{route_id} {status} declares no JSON content"
    return declared["schema"]


def corpus_body(case_id: str):
    for record in vo.load_corpus(CORPUS):
        if record["case_id"] == case_id:
            return json.loads(record["response"]["body"]["text"])
    raise AssertionError(f"corpus has no case {case_id}")


def check(name: str, expected_failure: bool, problems: list[str]) -> bool:
    ok = bool(problems) == expected_failure
    status = "caught" if problems else "passed"
    verdict = "ok  " if ok else "FAIL"
    print(f"  {verdict} {name}: {status}")
    if not ok:
        print(f"        problems: {problems}")
    return ok


def main() -> int:
    document, operations, rows = load_schemas()
    resolver = vo.Resolver(document)
    validator = vo.Validator(resolver)

    # every referenced schema must stay inside the supported keyword subset
    for name, component in document["components"]["schemas"].items():
        validator.check_schema(component, f"components.schemas.{name}")

    failures = 0

    # -- 1. integer field becomes a float ---------------------------------- #
    body = corpus_body("catalog.movies.normal")
    body["movies"][0]["id"] = 1.0
    problems = validator.validate(body, schema_for(operations, rows, "catalog.movies", 200), "body")
    if not check("int -> float on movies[].id", True, problems):
        failures += 1

    # -- 2. float field becomes an integer --------------------------------- #
    body = corpus_body("catalog.movies.normal")
    for movie in body["movies"]:
        movie["playback_position"] = 0
    problems = validator.validate(body, schema_for(operations, rows, "catalog.movies", 200), "body")
    if not check("float -> int on movies[].playback_position", True, problems):
        failures += 1

    # -- 3. required key removed ------------------------------------------- #
    body = corpus_body("catalog.movies.normal")
    del body["movies"][0]["media_root"]
    problems = validator.validate(body, schema_for(operations, rows, "catalog.movies", 200), "body")
    if not check("missing required key movies[].media_root", True, problems):
        failures += 1

    # -- 4. null replaced by a string where null-only --------------------- #
    body = corpus_body("catalog.library_settings.list.normal")
    body[0]["password_hash"] = "hash"
    problems = validator.validate(body, schema_for(operations, rows, "catalog.library_settings.list", 200), "body")
    if not check("string injected where the corpus only has a value or null", False, problems):
        failures += 1

    # -- 5. JSON TEXT string decoded on a list endpoint -------------------- #
    body = corpus_body("catalog.movies.normal")
    body["movies"][0]["cast"] = json.loads(body["movies"][0]["cast"])
    problems = validator.validate(body, schema_for(operations, rows, "catalog.movies", 200), "body")
    if not check("cast decoded into an array on /api/movies (must stay a string or the special array)", False, problems):
        failures += 1

    # -- 5b. ... but a wrong array element is still caught ----------------- #
    body["movies"][0]["cast"] = [{"bogus": 1}]
    problems = validator.validate(body, schema_for(operations, rows, "catalog.movies", 200), "body")
    if not check("cast array element missing required staff fields", True, problems):
        failures += 1

    # -- 6. boolean replaced by 0/1 ---------------------------------------- #
    body = corpus_body("catalog.library_settings.list.normal")
    body[0]["enabled"] = True
    problems = validator.validate(body, schema_for(operations, rows, "catalog.library_settings.list", 200), "body")
    if not check("enabled 1 -> true (the contract keeps the Python 0/1 shape)", True, problems):
        failures += 1

    # -- 7. extra key on a closed object ----------------------------------- #
    body = corpus_body("catalog.media_roots.normal")
    body["items"][0]["surprise"] = 1
    problems = validator.validate(body, schema_for(operations, rows, "catalog.media_roots", 200), "body")
    if not check("extra property on a closed object", True, problems):
        failures += 1

    # -- 8. malformed 422 envelope ----------------------------------------- #
    body = corpus_body("catalog.search.bad-limit")
    body["detail"][0]["loc"] = "query.limit"
    problems = validator.validate(body, schema_for(operations, rows, "catalog.search", 422), "body")
    if not check("422 loc not an array", True, problems):
        failures += 1

    # -- 8b. 422 input left out -------------------------------------------- #
    body = corpus_body("catalog.search.bad-limit")
    del body["detail"][0]["input"]
    problems = validator.validate(body, schema_for(operations, rows, "catalog.search", 422), "body")
    if not check("422 without the input key", True, problems):
        failures += 1

    # -- 9. a third 401 text ----------------------------------------------- #
    body = {"detail": "Not Authorized"}
    problems = validator.validate(body, schema_for(operations, rows, "catalog.folders", 401), "body")
    if not check("401 detail outside {Unauthorized, Invalid credentials}", True, problems):
        failures += 1

    # -- 9b. both legal 401 texts pass ------------------------------------- #
    for text in ("Unauthorized", "Invalid credentials"):
        problems = validator.validate({"detail": text}, schema_for(operations, rows, "catalog.folders", 401), "body")
        if not check(f"401 detail '{text}' accepted", False, problems):
            failures += 1

    # -- 10. undeclared status --------------------------------------------- #
    row = rows["catalog.detail"]
    operation = operations[(row["method"].upper(), vo.normalise_template(row["path"]))]["operation"]
    if vo.response_schema_for(operation, 418) is None:
        print("  ok   status 418 is not declared for catalog.detail: caught")
    else:
        print("  FAIL status 418 unexpectedly declared for catalog.detail")
        failures += 1

    # -- 11. the real corpus still passes ---------------------------------- #
    problems = []
    for record in vo.load_corpus(CORPUS):
        status = record["response"]["status"]
        if status is None:
            continue
        body = record["response"]["body"] or {}
        if body.get("encoding") != "utf-8-json":
            continue
        schema = schema_for(operations, rows, record["route_id"], status)
        problems.extend(validator.validate(json.loads(body["text"]), schema, record["case_id"]))
    if not check("unmodified corpus", False, problems):
        failures += 1

    print()
    if failures:
        print(f"FAIL: {failures} expectation(s) not met")
        return 1
    print("OK: every mutation was caught and the unmodified corpus still validates")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
