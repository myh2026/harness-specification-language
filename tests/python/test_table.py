# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""table：formatters.tsv 解析 + 检查表完整性（38 语言全覆盖、占位符合法）."""

import re

import pytest

from hq import table
from hq.table import Check, Formatter, parse_formatters

PLACEHOLDERS = {"{files}", "{file}", "{dir}", "{out}", "{repo}", "{tools}", "{py}"}


def test_parse_ok_keeps_order_and_strips_cr() -> None:
    text = (
        "# 注释\r\n\r\npython\tinplace\truff format\truff\tformat\t{file}"
        "\tpost=ruff check --fix {file}\r\nini\tnone\t—\t说明\r\n"
    )
    out = parse_formatters(text)
    assert list(out) == ["python", "ini"]
    # post= 单元格不进 argv，按空白分词单独收
    assert out["python"] == Formatter(
        "python",
        "inplace",
        "ruff format",
        ("ruff", "format", "{file}"),
        ("ruff", "check", "--fix", "{file}"),
    )
    assert out["ini"] == Formatter("ini", "none", "—", ("说明",))


@pytest.mark.parametrize(
    "line",
    [
        "python\tbogus\ttool\truff\tformat\t{file}",  # mode 非法
        "python\tinplace\ttool",  # 有 mode 没 argv
        "python\tinplace",  # 列数不足
        "python\tinplace\tt\truff\t{file}\npython\tnone\t—\tx",  # 语言重复
    ],
)
def test_parse_rejects_malformed(line: str) -> None:
    with pytest.raises(ValueError):
        parse_formatters(line + "\n")


def test_real_table_covers_38_langs_with_legal_placeholders() -> None:
    formatters = parse_formatters(table.FORMATTERS_TSV.read_text(encoding="utf-8"))
    assert set(formatters) == set(table.LANGS) == set(table.CHECKS) == set(table.KINDS)
    assert len(table.LANGS) == len(set(table.LANGS)) == 38
    for lang, checks in table.CHECKS.items():
        ids = [c.id for c in checks]
        assert len(ids) == len(set(ids)), lang
        for check in checks:
            assert check.kind in {"format", "compile", "lint", "parse"}, (lang, check.id)
            assert check.argv and check.argv[0], (lang, check.id)
            assert "" not in check.argv, (lang, check.id)
            if not check.per_file:
                # 整组执行：输入是显式的文件 / 目录，或相对分组目录（cwd）的路径（"." / "./..."）
                cells = " ".join(check.argv)
                relative = any(c.startswith(".") for c in check.argv)
                assert "{files}" in cells or "{dir}" in cells or relative, (lang, check.id)
            # per_file：文件路径经环境变量 HQ_FILE 传入，模板里的 {file} 可选
            for cell in check.argv:
                for token in re.findall(r"\{[a-z_]+\}", cell):
                    assert token in PLACEHOLDERS, (lang, check.id, token)


def test_check_constructor_applies_flags() -> None:
    check = table._c(
        "x",
        "lint",
        'prog --style="{BasedOnStyle: Google}" --flag {files}',
        scaffold="go-mod",
        fail_on_output=True,
        per_file=True,
    )
    assert check == Check(
        "x",
        "lint",
        ("prog", "--style={BasedOnStyle: Google}", "--flag", "{files}"),
        "go-mod",
        True,
        True,
    )


def test_dataclass_fields() -> None:
    default = Check("a", "lint", ("prog",))
    assert (default.scaffold, default.fail_on_output, default.per_file) == (None, False, False)
    assert Formatter("py", "none", "t", ()).mode == "none"
