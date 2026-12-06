# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""矩阵测试共用的替身：假的子进程执行器与工具定位器（不打真实工具链）."""

import json
import os
import subprocess
from pathlib import Path

import pytest

# Windows 未开开发者模式 / 非管理员时创建符号链接会失败，pytest 的 tmp_path 每次建目录都要
# 试 `pytest-current` 链接（失败后重试 10 次，每次约 3 秒 —— 单个用例 30 秒实测）。该链接只是
# 「指向最近一次会话目录」的便利，与测试无关：这里整体跳过（Linux / macOS 上原样保留）。
if os.name == "nt":
    import _pytest.pathlib as _pytest_pathlib

    def _skip_symlink(*_args: object, **_kwargs: object) -> None:
        """不做任何事（替代 pytest 的 `pytest-current` 符号链接创建）."""

    _pytest_pathlib._force_symlink = _skip_symlink


class Fake:
    """按程序名编排结果的假执行器，并记录每次调用.

    Attributes:
        script: 程序名 → ``(退出码, stdout)``；未登记的程序一律 ``(0, "")``。
        installed: 假装装了的工具名（``which`` 只对它们返回命中）。
        calls: 每次调用 ``(argv, cwd, env)``。
        artifacts: emit 假写出的产物 ``(相对路径, 语言)``。
        emit_mode: ``ok`` / ``code``（emit 返回非 0）/ ``nomanifest``（成功但不写 manifest）。
        exc: 非 ``None`` 时每次调用抛出该异常。
        cwd: emit 的 ``--out`` / ``-o`` 取值记录。
    """

    def __init__(self) -> None:
        self.script: dict[str, tuple[int, str]] = {}
        self.installed: set[str] = set()
        self.calls: list[tuple[list[str], str, dict[str, str]]] = []
        self.artifacts: list[tuple[str, str]] = [("gen/python/a.py", "python")]
        self.emit_mode = "ok"
        self.exc: Exception | None = None

    def __call__(  # 与 Runner.run 的调用签名一致（全部关键字传参）
        self,
        argv: list[str],
        *,
        cwd: Path | str,
        env: dict[str, str],
        capture_output: bool,
        text: bool,
        encoding: str,
        errors: str,
        timeout: int | None,
    ) -> subprocess.CompletedProcess[str]:
        del capture_output, text, encoding, errors, timeout  # 假执行器不关心这些
        argv = [str(a) for a in argv]
        self.calls.append((argv, str(cwd), dict(env)))
        if self.exc is not None:
            raise self.exc
        if "emit" in argv:
            return self._emit(argv)
        code, out = self.script.get(Path(argv[0]).name, (0, ""))
        return subprocess.CompletedProcess(argv, code, out, "")

    def _emit(self, argv: list[str]) -> subprocess.CompletedProcess[str]:
        if self.emit_mode == "code":
            return subprocess.CompletedProcess(argv, 1, "", "boom")
        if self.emit_mode == "nomanifest":
            return subprocess.CompletedProcess(argv, 0, "", "")
        flag = "--out" if "--out" in argv else "-o"
        out = Path(argv[argv.index(flag) + 1])
        out.mkdir(parents=True, exist_ok=True)
        files = []
        for rel, lang in self.artifacts:
            target = out / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text("x\n", encoding="utf-8")
            files.append({"path": rel, "lang": lang})
        (out / "manifest.json").write_text(json.dumps({"files": files}), encoding="utf-8")
        return subprocess.CompletedProcess(argv, 0, "", "")

    def which(self, name: str) -> str | None:
        return name if name in self.installed else None

    def progs(self) -> list[str]:
        return [Path(a[0]).name for a, _, _ in self.calls]


@pytest.fixture(autouse=True)
def _hermetic_hq_env(monkeypatch: pytest.MonkeyPatch) -> None:
    """清掉会改变参数解析器默认值的环境变量，保证用例与调用 shell 无关.

    ``--tools-root`` 的默认值取自 ``$HSL_HQ_TOOLS_ROOT``：``quality-gate.sh full`` 要求
    调用者设置它（给生成物矩阵用），同一 shell 里再跑 pytest 时所有 ``parse_args([])``
    都会带上 tools_root —— 「没有 tools_root」的分支不再被覆盖，100% 分支覆盖随机失败。
    """
    monkeypatch.delenv("HSL_HQ_TOOLS_ROOT", raising=False)
    monkeypatch.delenv("HSL_HQ_TOOLS", raising=False)


@pytest.fixture
def fake() -> Fake:
    """假执行器夹具."""
    return Fake()
