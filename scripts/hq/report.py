# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""矩阵报告：按「语言 × 检查」聚合、基线棘轮比较、文本与 JSON 输出."""

from __future__ import annotations

import json
from dataclasses import asdict
from typing import TYPE_CHECKING

from .engine import FAIL, MISSING, PASS, Result
from .table import LANGS

if TYPE_CHECKING:
    from collections.abc import Mapping, Sequence

RANK = {PASS: 0, MISSING: 1, FAIL: 2}
MARK = {PASS: "✓", MISSING: "–", FAIL: "✗"}
Baseline = dict[str, str]
HEADER = "语言 / 检查数 / 通过 / 缺席 / 失败 / 明细（format · compile·parse · lint）"


def key(lang: str, check: str) -> str:
    """基线 / 聚合表的键.

    Args:
        lang: 后端语言 id。
        check: 检查名。

    Returns:
        ``lang/check`` 形式的键。
    """
    return f"{lang}/{check}"


def aggregate(results: Sequence[Result]) -> dict[str, dict[str, str]]:
    """把全部分组的结果聚合成 ``{语言: {检查: 最差状态}}``（fail > missing > pass）.

    Args:
        results: 全部检查结果。

    Returns:
        语言 → 检查 → 状态（按语言名、检查名排序）。
    """
    out: dict[str, dict[str, str]] = {}
    for r in results:
        cell = out.setdefault(r.lang, {})
        if r.check not in cell or RANK[r.status] > RANK[cell[r.check]]:
            cell[r.check] = r.status
    return {lang: dict(sorted(cells.items())) for lang, cells in sorted(out.items())}


def failures(results: Sequence[Result]) -> dict[str, list[Result]]:
    """按「语言 / 检查」收集未通过的结果（fail 与 missing）.

    Args:
        results: 全部检查结果。

    Returns:
        键 → 未通过结果列表（保持原顺序）。
    """
    out: dict[str, list[Result]] = {}
    for r in results:
        if r.status != PASS:
            out.setdefault(key(r.lang, r.check), []).append(r)
    return out


def ratchet(
    summary: Mapping[str, Mapping[str, str]], baseline: Baseline, *, strict: bool
) -> list[str]:
    """棘轮判定：列出使门禁失败的条目说明（空列表 = 通过）.

    普通模式只拦「与基线记录不同」的未通过条目 —— 新出现的失败、基线记 ``missing``
    而现在 ``fail``（工具装上了、问题现形）、基线记 ``fail`` 而现在 ``missing``
    （工具丢了、检查静默消失）都算。``strict`` 模式下任何 fail / missing 都拦。

    Args:
        summary: ``aggregate`` 的输出。
        baseline: 已知未通过集合（键 → ``fail`` / ``missing``）。
        strict: 严格模式。

    Returns:
        违反棘轮的说明列表。
    """
    problems: list[str] = []
    for lang, cells in summary.items():
        for check, status in cells.items():
            if status == PASS:
                continue
            name = key(lang, check)
            if strict:
                problems.append(f"{name}：{status}")
            elif baseline.get(name) != status:
                problems.append(f"{name}：{status}（基线外）")
    return problems


def stale(summary: Mapping[str, Mapping[str, str]], baseline: Baseline) -> list[str]:
    """基线里已经不再成立的条目（可据此收紧基线；不算失败）.

    Args:
        summary: ``aggregate`` 的输出。
        baseline: 已知未通过集合。

    Returns:
        过期基线条目的键列表（保持基线顺序）。
    """
    out: list[str] = []
    for name, status in baseline.items():
        lang, _, check = name.partition("/")
        cells = summary.get(lang, {})
        # 只评估本次实际跑过的检查：--lang / --lane 过滤时，没跑的不算「已不再成立」
        if check in cells and cells[check] != status:
            out.append(name)
    return out


def render(summary: Mapping[str, Mapping[str, str]], kinds: Mapping[str, Mapping[str, str]]) -> str:
    """逐语言的文本总表（每行一种语言，按检查类别分组，✓ / – / ✗ 标状态）.

    Args:
        summary: ``aggregate`` 的输出。
        kinds: 语言 → 检查 → 类别（``table.KINDS``）。

    Returns:
        多行文本。
    """
    lines = [HEADER]
    for lang in LANGS:
        cells = summary.get(lang)
        if not cells:
            continue
        counts = [sum(1 for s in cells.values() if s == t) for t in (PASS, MISSING, FAIL)]
        groups: dict[str, list[str]] = {}
        for check, status in cells.items():
            kind = (
                "compile·parse"
                if kinds[lang][check] in {"compile", "parse"}
                else kinds[lang][check]
            )
            groups.setdefault(kind, []).append(f"{check} {MARK[status]}")
        detail = "   ".join(f"[{k}] {' · '.join(v)}" for k, v in groups.items())
        lines.append(
            f"{lang:<12}{len(cells):<8}{counts[0]:>4}{counts[1]:>6}{counts[2]:>6}  {detail}"
        )
    return "\n".join(lines)


def to_json(
    summary: Mapping[str, Mapping[str, str]],
    results: Sequence[Result],
    problems: Sequence[str],
    *,
    strict: bool,
) -> str:
    """机读报告（JSON）：聚合表、逐结果明细、棘轮结论.

    Args:
        summary: ``aggregate`` 的输出。
        results: 全部检查结果。
        problems: ``ratchet`` 的输出。
        strict: 是否严格模式。

    Returns:
        JSON 文本。
    """
    return json.dumps(
        {
            "strict": strict,
            "verdict": "pass" if not problems else "fail",
            "problems": list(problems),
            "summary": summary,
            "results": [asdict(r) for r in results],
        },
        ensure_ascii=False,
        indent=1,
    )
