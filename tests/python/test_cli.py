# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""cli：参数解析、基线读写、执行器构造、主流程各退出码（假执行器驱动）."""

import json
import os
import sys
from pathlib import Path

import pytest

from conftest import Fake
from hq import cli
from hq.cli import (
    DEFAULT_BASELINE,
    DEFAULT_CORPORA,
    build_parser,
    build_runner,
    dump_baseline,
    load_baseline,
)
from hq.engine import MISSING, Runner, tool_env
from hq.table import CHECKS, LANGS

PY_TOOLS = {c.argv[0] for c in CHECKS["python"]} | {sys.executable}


def argv_for(tmp_path: Path, *extra: str) -> list[str]:
    return [
        "--work",
        str(tmp_path / "work"),
        "--baseline",
        str(tmp_path / "base.json"),
        "--json",
        str(tmp_path / "report.json"),
        *extra,
    ]


def go(tmp_path: Path, fake: Fake, *extra: str) -> tuple[int, list[str]]:
    args = build_parser().parse_args(argv_for(tmp_path, *extra))
    lines: list[str] = []
    code = cli.run(args, Runner(spawn=fake, which=fake.which), lines)
    return code, lines


def all_passing() -> Fake:
    fake = Fake()
    fake.installed = set(PY_TOOLS)
    return fake


def test_parser_defaults() -> None:
    args = build_parser().parse_args([])
    assert args.corpus is None and args.lane is None and args.lang is None and args.work is None
    assert args.baseline == DEFAULT_BASELINE and args.dhv == cli.dhv_path()
    assert not (args.strict or args.verbose or args.update_baseline)
    assert args.dhv.suffix == (".exe" if os.name == "nt" else "")
    with pytest.raises(SystemExit):
        build_parser().parse_args(["--lane", "cobol"])
    with pytest.raises(SystemExit):
        build_parser().parse_args(["--lang", "klingon"])


@pytest.mark.parametrize(
    "spec",
    [[], ["demo=examples/dsh/dsh.hsl"], ["a=x.hsl", "b=y.hsl"]],
)
def test_parse_corpora(spec: list[str]) -> None:
    out = cli.parse_corpora(spec)
    assert out == (
        list(DEFAULT_CORPORA) if not spec else [(s.split("=")[0], s.split("=")[1]) for s in spec]
    )


@pytest.mark.parametrize("spec", [["bad"], ["=x.hsl"], ["y.hsl="]])
def test_parse_corpora_rejects_malformed(spec: list[str]) -> None:
    with pytest.raises(ValueError, match="NAME=ENTRY"):
        cli.parse_corpora(spec)


def test_baseline_io(tmp_path: Path) -> None:
    missing = tmp_path / "none.json"
    assert load_baseline(missing) == {}
    missing.write_text('{"python/mypy": "fail"}', encoding="utf-8")
    assert load_baseline(missing) == {"python/mypy": "fail"}
    text = dump_baseline({"go": {"vet": "fail"}, "python": {"mypy": "fail", "ruff": "pass"}})
    assert json.loads(text) == {"go/vet": "fail", "python/mypy": "fail"}
    assert text.index("go/vet") < text.index("python/mypy")


def test_build_runner(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("HSL_HQ_TOOLS", raising=False)
    cache = tmp_path / "cache"
    args = build_parser().parse_args(
        ["--path", "/x", "--path", "/y", "--cache-root", str(cache), "--tools", str(tmp_path / "t")]
    )
    runner = build_runner(args)
    # 仓库自带的 uv / bun 工具目录先入 PATH，随后才是 --path 追加的顺序
    parts = runner.env["PATH"].split(os.pathsep)
    assert parts.index(str(Path("/x"))) + 1 == parts.index(str(Path("/y")))
    assert parts[parts.index(str(Path("/x"))) - 1].replace("\\", "/").endswith(("Scripts", ".bin"))
    assert runner.env["HSL_HQ_TOOLS"] == (tmp_path / "t").as_posix()
    assert runner.env["CARGO_TARGET_DIR"] == f"{cache.as_posix()}/cargo-target"
    assert all((cache / sub).is_dir() for sub in cli.CACHE_SUBDIRS)
    bare = build_runner(build_parser().parse_args([]))
    assert "HSL_HQ_TOOLS" not in bare.env and bare.env["GOPROXY"] == "off"
    # 额外变量（DOTNET_ROOT）由 build_runner 按机器上的 dotnet 位置补，允许超出 tool_env
    assert set(tool_env(None, None)) - set(os.environ) <= set(bare.env) - set(os.environ)


def test_build_runner_windows_serializes_formatters(monkeypatch: pytest.MonkeyPatch) -> None:
    """Windows 上矩阵默认串行格式化（并发拉起 JVM / 守护进程会连带终止调用进程）。"""
    args = build_parser().parse_args([])
    on_windows = build_runner(args)
    assert on_windows.env["DHV_FORMAT_JOBS"] == "1"
    # 调用方显式设置时尊重既有值
    monkeypatch.setenv("DHV_FORMAT_JOBS", "4")
    assert build_runner(args).env["DHV_FORMAT_JOBS"] == "4"
    # 非 Windows 不注入（Linux CI 保持并发；环境里已有的值原样继承）
    monkeypatch.setattr("hq.cli.IS_WINDOWS", False)
    monkeypatch.delenv("DHV_FORMAT_JOBS", raising=False)
    assert "DHV_FORMAT_JOBS" not in build_runner(args).env


def test_runner_real_subprocess_uses_new_process_group(tmp_path: Path) -> None:
    """默认 spawn 走真实 subprocess：独立进程组的参数被接受，命令正常返回。"""
    from hq.engine import Runner

    code, out = Runner(timeout=30).run(["cmd", "/c", "echo ok"], tmp_path)
    assert code == 0 and "ok" in out


def test_all_pass(tmp_path: Path) -> None:
    code, lines = go(tmp_path, all_passing(), "--lane", "ts")
    assert code == 0 and lines[-1] == "✓ 矩阵门禁通过"
    assert any(line.startswith("python") and "mypy ✓" in line for line in lines)
    report = json.loads((tmp_path / "report.json").read_text(encoding="utf-8"))
    assert report["verdict"] == "pass" and set(report["summary"]) == {"python"}


def test_new_failure_blocks(tmp_path: Path) -> None:
    fake = all_passing()
    fake.script["mypy"] = (2, "error: x")
    code, lines = go(tmp_path, fake, "--lane", "ts")
    assert code == 1
    assert "✗ 矩阵门禁未通过：" in lines and "  - python/mypy：fail（基线外）" in lines


def test_baseline_ratchet_and_stale(tmp_path: Path) -> None:
    fake = all_passing()
    fake.script["mypy"] = (2, "error: x")
    (tmp_path / "base.json").write_text(
        json.dumps({"python/mypy": "fail", "python/ruff-check": "fail"}), encoding="utf-8"
    )
    code, lines = go(tmp_path, fake, "--lane", "ts")
    assert code == 0
    assert "ℹ 基线过期（已不再成立，可收紧）：python/ruff-check" in lines
    code, _ = go(tmp_path, fake, "--lane", "ts", "--strict")
    assert code == 1
    (tmp_path / "base.json").write_text(json.dumps({"python/mypy": "missing"}), encoding="utf-8")
    code, lines = go(tmp_path, fake, "--lane", "ts")
    assert code == 1 and "  - python/mypy：fail（基线外）" in lines


def test_update_baseline_and_verbose(tmp_path: Path) -> None:
    fake = all_passing()
    fake.script["mypy"] = (2, "error: no-untyped-def")
    code, lines = go(tmp_path, fake, "--update-baseline", "--verbose")
    assert code == 1  # --update-baseline 只写基线，本次判定仍按空基线
    assert json.loads((tmp_path / "base.json").read_text(encoding="utf-8")) == {
        "python/mypy": "fail"
    }
    assert any(line.startswith("基线已更新：") for line in lines)
    assert "--- python/mypy（8 组未通过，fail）kernel-tour/ts/gen/python" in lines
    assert "error: no-untyped-def" in lines


def test_verbose_without_detail_lines(tmp_path: Path) -> None:
    fake = Fake()  # 一个工具都没装：全部 missing；missing 的输出摘要不进 verbose 明细
    code, lines = go(tmp_path, fake, "--lane", "ts", "--verbose")
    assert code == 1
    header = "--- python/ruff-check（4 组未通过，missing）kernel-tour/ts/gen/python"
    idx = lines.index(header)
    assert lines[idx + 1] == "PATH 上未找到 ruff"  # missing 的明细 = 缺哪个程序
    assert lines[idx + 2] == "" and lines[idx + 3].startswith("--- python/ruff-format")
    quiet_code, quiet = go(tmp_path, fake, "--lane", "ts")
    assert quiet_code == 1 and header not in quiet and "--- " not in "".join(quiet)
    loud = all_passing()  # 工具失败但没有任何输出：detail 为空，不打印明细行
    loud.script["mypy"] = (2, "")
    _, lines = go(tmp_path, loud, "--lane", "ts", "--verbose")
    idx = lines.index("--- python/mypy（4 组未通过，fail）kernel-tour/ts/gen/python")
    assert lines[idx + 1] == ""


def test_verbose_with_nothing_to_show(tmp_path: Path) -> None:
    code, lines = go(tmp_path, all_passing(), "--lane", "ts", "--verbose")
    assert code == 0 and "--- " not in "".join(lines)


def test_emit_errors_and_unknown_lang(tmp_path: Path) -> None:
    fake = all_passing()
    fake.emit_mode = "code"
    code, lines = go(tmp_path, fake)
    assert code == 1
    assert "  - kernel-tour / ts：emit 失败（kernel-tour / ts，exit=1）：boom" in lines
    assert any(line.startswith("  - kernel-tour / rust：emit 失败") for line in lines)
    fake.emit_mode = "ok"
    fake.artifacts = [("x.kl", "klingon")]
    code, lines = go(tmp_path, fake, "--lane", "ts")
    assert code == 1 and "  - kernel-tour / ts：语言 klingon 不在检查表里" in lines


def test_lang_filter_and_missing_status(tmp_path: Path) -> None:
    fake = Fake()
    fake.artifacts = [("a.py", "python"), ("config/a.yml", "yaml")]
    code, lines = go(tmp_path, fake, "--lane", "ts", "--lang", "yaml")
    assert code == 1
    report = json.loads((tmp_path / "report.json").read_text(encoding="utf-8"))
    assert list(report["summary"]) == ["yaml"]
    assert set(report["summary"]["yaml"].values()) == {MISSING}
    assert any(line.startswith("yaml") and "yamllint –" in line for line in lines)


def test_main_exit_codes(tmp_path: Path) -> None:
    fake = all_passing()

    def factory(_default: Runner) -> Runner:
        return Runner(spawn=fake, which=fake.which)

    assert cli.main(["--corpus", "bad"], runner_factory=factory) == 2
    base = tmp_path / "b.json"
    base.write_text("{not json", encoding="utf-8")
    code = cli.main(
        [*argv_for(tmp_path, "--lane", "ts"), "--baseline", str(base)], runner_factory=factory
    )
    assert code == 2
    assert (
        cli.main(
            [*argv_for(tmp_path, "--lane", "ts"), "--work", str(tmp_path / "w2")],
            runner_factory=factory,
        )
        == 0
    )


def test_every_backend_has_checks() -> None:
    assert set(CHECKS) == set(LANGS) and len(LANGS) == 38
    assert all(checks for checks in CHECKS.values())
