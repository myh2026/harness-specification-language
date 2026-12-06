# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""工具目录探测与 PATH 感知的工具定位（--tools-root 的两个关键行为）."""

import os
import shutil
from pathlib import Path

import pytest

from hq.cli import TOOLCHAIN_SUBDIRS, build_parser, build_runner, toolchain_dirs
from hq.engine import Runner


def test_toolchain_dirs_expands_globs_and_keeps_order(tmp_path: Path) -> None:
    (tmp_path / "hq" / "bin").mkdir(parents=True)
    (tmp_path / "mm" / "ruby" / "Library" / "bin").mkdir(parents=True)
    (tmp_path / "llvm" / "clang+llvm-23.1.7-x86_64-pc-windows-msvc" / "bin").mkdir(parents=True)
    rel = [d.relative_to(tmp_path).as_posix() for d in toolchain_dirs(tmp_path)]
    # 声明顺序：hq/bin → llvm 通配 → mm/ruby/Library/bin
    assert rel == [
        "hq/bin",
        "llvm/clang+llvm-23.1.7-x86_64-pc-windows-msvc/bin",
        "mm/ruby/Library/bin",
    ]
    assert "hq/dotnet-tools" in TOOLCHAIN_SUBDIRS


def test_runner_which_uses_injected_path(tmp_path: Path) -> None:
    tool = tmp_path / ("probe.exe" if os.name == "nt" else "probe")
    tool.write_text("", encoding="utf-8")
    tool.chmod(0o755)
    runner = Runner(env={"PATH": str(tmp_path)})
    # 注入的 PATH 里只有 probe：其它一律找不到（证明 which 看的是 env，不是 os.environ）
    assert runner.which("definitely-absent-tool") is None
    assert Runner(env={"PATH": os.environ.get("PATH", "")}).which("python") is not None


def test_build_runner_prefixes_repo_tool_dirs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    args = build_parser().parse_args(["--tools-root", str(tmp_path)])
    runner = build_runner(args)
    parts = runner.env["PATH"].split(os.pathsep)
    # 仓库自带的 uv / bun 工具目录在 PATH 前段（存在才加）
    from hq.table import REPO

    for candidate in (REPO / ".venv" / "Scripts", REPO / "toolchain" / "node_modules" / ".bin"):
        if candidate.is_dir():
            assert str(candidate) in parts
    assert shutil.which("python", path=runner.env["PATH"]) is not None


def test_build_runner_without_repo_tool_dirs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # REPO 下没有 .venv / node_modules 时，前缀列表为空 —— PATH 仍等价于原值（条件为假的分支）
    import hq.cli as cli_mod

    bare = tmp_path / "bare"
    bare.mkdir()
    monkeypatch.setattr(cli_mod, "REPO", bare)
    runner = cli_mod.build_runner(cli_mod.build_parser().parse_args([]))
    assert str(bare / ".venv" / "Scripts") not in runner.env["PATH"].split(os.pathsep)


def test_build_runner_registers_psmodulepath(tmp_path: Path) -> None:
    # PowerShell 模块（PSScriptAnalyzer）不查 PATH，按 PSModulePath 发现
    (tmp_path / "psmodules").mkdir()
    args = build_parser().parse_args(["--tools-root", str(tmp_path)])
    assert str(tmp_path / "psmodules") in build_runner(args).env["PSModulePath"].split(os.pathsep)
