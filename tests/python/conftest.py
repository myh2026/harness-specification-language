# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""矩阵测试共用的替身：假的子进程执行器与工具定位器（不打真实工具链）."""

import json
import subprocess
from pathlib import Path

import pytest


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


@pytest.fixture
def fake() -> Fake:
    """假执行器夹具."""
    return Fake()
