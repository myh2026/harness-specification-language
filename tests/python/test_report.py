# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""report：聚合取最差、棘轮判定、过期基线、文本与 JSON 输出."""

import json

from hq import report
from hq.engine import FAIL, MISSING, PASS, Result


def res(lang: str, check: str, status: str, corpus: str = "a") -> Result:
    return Result(
        corpus, "ts", lang, "gen", check, "lint", status, "" if status == PASS else "detail"
    )


def test_aggregate_takes_worst_and_sorts() -> None:
    results = [
        res("python", "mypy", PASS),
        res("python", "mypy", FAIL),
        res("python", "ruff", MISSING, "b"),
        res("go", "vet", MISSING),
        res("go", "vet", FAIL, "b"),
        res("go", "vet", PASS, "c"),
        res("ada", "x", PASS),
    ]
    summary = report.aggregate(results)
    assert list(summary) == ["ada", "go", "python"]
    assert summary["python"] == {"mypy": FAIL, "ruff": MISSING}
    assert summary["go"] == {"vet": FAIL}
    assert report.aggregate([]) == {}


def test_failures_groups_non_pass() -> None:
    out = report.failures(
        [res("python", "mypy", PASS), res("python", "x", FAIL), res("python", "x", MISSING)]
    )
    assert list(out) == ["python/x"]
    assert [r.status for r in out["python/x"]] == [FAIL, MISSING]


def test_ratchet_rules() -> None:
    summary = {"python": {"mypy": FAIL, "black": MISSING, "ruff": PASS}, "go": {"vet": FAIL}}
    baseline = {"python/mypy": FAIL, "python/black": MISSING, "python/old": FAIL}
    assert report.ratchet(summary, baseline, strict=False) == ["go/vet：fail（基线外）"]
    assert report.ratchet(summary, {}, strict=False) == [
        "python/mypy：fail（基线外）",
        "python/black：missing（基线外）",
        "go/vet：fail（基线外）",
    ]
    assert report.ratchet(summary, baseline, strict=True) == [
        "python/mypy：fail",
        "python/black：missing",
        "go/vet：fail",
    ]
    assert report.ratchet({"python": {"mypy": PASS}}, {}, strict=True) == []
    assert report.ratchet({"python": {"mypy": FAIL}}, {"python/mypy": "missing"}, strict=False) == [
        "python/mypy：fail（基线外）"
    ]


def test_stale_entries() -> None:
    summary = {"python": {"mypy": PASS, "black": FAIL}}
    # go 本次没跑（--lang 过滤）：不算过期；python/black 仍失败：与基线一致，不过期
    baseline = {"python/mypy": FAIL, "python/black": FAIL, "go/vet": MISSING}
    assert report.stale(summary, baseline) == ["python/mypy"]
    assert report.stale(summary, {}) == []


def test_render_groups_by_kind() -> None:
    kinds = {"python": {"mypy": "lint", "ruff": "format", "cc": "compile"}, "ini": {"cp": "parse"}}
    summary = {"ini": {"cp": MISSING}, "python": {"mypy": FAIL, "ruff": PASS, "cc": PASS}}
    lines = report.render(summary, kinds).splitlines()
    assert lines[0] == report.HEADER and len(lines) == 3
    assert lines[1].startswith("python") and "[format] ruff ✓" in lines[1]
    assert "[compile·parse] cc ✓" in lines[1] and "[lint] mypy ✗" in lines[1]
    assert lines[2].startswith("ini") and "cp –" in lines[2]


def test_to_json_roundtrip() -> None:
    results = [res("python", "mypy", FAIL)]
    text = report.to_json({"python": {"mypy": FAIL}}, results, ["python/mypy：fail"], strict=True)
    data = json.loads(text)
    assert data["verdict"] == "fail" and data["strict"] is True
    assert data["results"][0]["lang"] == "python" and data["results"][0]["detail"] == "detail"
    ok = json.loads(report.to_json({}, [], [], strict=False))
    assert ok["verdict"] == "pass" and ok["problems"] == []
