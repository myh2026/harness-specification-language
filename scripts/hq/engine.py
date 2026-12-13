# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""38 语言生成物矩阵的执行引擎：emit → 工程脚手架 → 逐检查执行 → 归类状态.

引擎只做三件事：跑两个引擎的 ``emit``、按语言把产物分组、对每组产物跑
``table.CHECKS`` 里的现成工具并把结果归类为 ``pass`` / ``fail`` / ``missing``。
不含任何目标语言的解析或排版逻辑 —— 那是各语言官方工具链的职责。

子进程执行与工具定位都可以注入（测试用假的 ``spawn`` / ``which`` 打到全部分支）。
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
import threading
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import dataclass
from functools import partial
from pathlib import Path, PurePosixPath
from shlex import quote
from typing import cast

from .table import CHECKS, REPO, Check, parse_formatters

PASS, FAIL, MISSING = "pass", "fail", "missing"
# 子进程超时之后，主线程额外等待「交还输出管道」的宽限秒数（见 Runner.run）
RUN_GRACE_SECONDS = 30
# 双引擎共用的格式化器表（dhv-ts 经 import.meta.dir 读、dhv 经 include_str! 读同一文件）
FORMATTERS_TSV = REPO / "toolchain" / "dhv-ts" / "src" / "backends" / "formatters.tsv"
# 容器转发垫片：仓库以同一路径挂进容器，所以文件路径与工作目录在容器内外一致。
# {flags}：stdin 模式的格式化器（rubocop / perltidy …）靠 -i 把标准输入送进去；inplace
# 模式的工具不读标准输入，显式接 /dev/null —— 否则调用方若继承了终端，垫片会一直等输入。
# -u root：镜像的默认用户（crystal / opam …）与 runner 用户 uid 不一致，写不进挂载进来
# 的仓库目录（格式化器要原地改写产物）—— 容器内写文件一律以 root 做，收尾步骤归还属主
SHIM_TEMPLATE = (
    "#!/bin/sh\n"
    "# hq 容器垫片：{tool} 的调用原样送进容器 {name}（工作目录透传，以 root 落盘）\n"
    'exec {docker} exec {flags}-u root -w "$PWD" {name} {tool} "$@"{stdin}\n'
)
LANES: dict[str, tuple[str, ...]] = {
    # 引擎车道 → emit 命令模板（{entry} 入口 .hsl，{out} 产物目录，{dhv} dhv 可执行文件）
    "ts": (
        "bun",
        "toolchain/dhv-ts/src/main.ts",
        "emit",
        "{entry}",
        "--out",
        "{out}",
        "--format",
        "auto",
    ),
    "rust": ("{dhv}", "emit", "{entry}", "-o", "{out}", "--format", "auto"),
}
DOTNET_TFM = "net10.0"
DETAIL_LIMIT = 1500

Spawn = Callable[..., subprocess.CompletedProcess[str]]
Which = Callable[[str], str | None]

# Windows：子进程放进独立进程组 —— 工具链里的 JVM / 守护进程会按控制台进程组广播事件
# （npm-groovy-lint 的 CodeNarc 服务实测），同组时会把调用它的 Python 一起带走（无输出、
# 退出码 0）。POSIX 没有这套控制台广播，不加任何参数（另起会话反而让 Ctrl-C 够不着子进程）。
_CREATE_NEW_PROCESS_GROUP = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", None)


def process_group_kwargs(*, is_windows: bool) -> dict[str, object]:
    """子进程的进程组隔离参数（用在 ``Runner.run`` 的默认 spawn 上）.

    Args:
        is_windows: 目标平台是否 Windows。

    Returns:
        Windows 返回带 ``creationflags`` 的关键字参数；其余平台返回空字典。
    """
    if is_windows:
        return {"creationflags": _CREATE_NEW_PROCESS_GROUP}
    return {}


@dataclass(frozen=True)
class Container:
    """检查命令的执行场所：一个已在运行的容器（``docker exec``）.

    仓库以同一路径挂进容器，检查表里的命令行（含绝对路径）原样可用；工具定位也在
    容器内做。CI 的容器矩阵用它在各语言官方镜像里跑同一张检查表。emit 时引擎按
    formatters.tsv 调用的格式化器经 PATH 垫片进同一个容器（见 ``write_shims``）。
    """

    name: str
    program: str = "docker"


@dataclass(frozen=True)
class Group:
    """同一语料、同一引擎车道下「同一种语言、同一个目录」的一组产物.

    Attributes:
        corpus: 语料名。
        lane: 引擎车道（``ts`` / ``rust``）。
        lang: 后端语言 id。
        dir: 产物目录（绝对路径）。
        rel: 相对产物根的目录（正斜杠）。
        files: 该组全部产物（按 manifest 顺序）。
    """

    corpus: str
    lane: str
    lang: str
    dir: Path
    rel: str
    files: tuple[Path, ...]


@dataclass(frozen=True)
class Result:
    """一条检查的结果.

    Attributes:
        corpus: 语料名。
        lane: 引擎车道。
        lang: 后端语言 id。
        group: 相对产物根的目录。
        check: 检查名。
        kind: 检查类别。
        status: ``pass`` / ``fail`` / ``missing``（工具未安装）。
        detail: 失败时的工具输出摘要。
    """

    corpus: str
    lane: str
    lang: str
    group: str
    check: str
    kind: str
    status: str
    detail: str = ""


def cache_env(cache_root: Path | None) -> dict[str, str]:
    """各工具链的缓存 / 包目录重定向（全部落在一个根下，不写系统盘默认位置）.

    Args:
        cache_root: 缓存根目录；``None`` 表示不改任何环境变量。

    Returns:
        需要并入子进程环境的变量。
    """
    if cache_root is None:
        return {}
    root = cache_root.as_posix()
    return {
        "CARGO_TARGET_DIR": f"{root}/cargo-target",
        "GOCACHE": f"{root}/go-build",
        "GOPATH": f"{root}/gopath",
        "GOMODCACHE": f"{root}/gopath/pkg/mod",
        "GOTMPDIR": f"{root}/gotmp",
        "DOTNET_CLI_HOME": f"{root}/dotnet-home",
        "NUGET_PACKAGES": f"{root}/nuget/packages",
        "JULIA_DEPOT_PATH": f"{root}/julia",
        "COURSIER_CACHE": f"{root}/coursier",
        "PYTHONPYCACHEPREFIX": f"{root}/pycache",
        "PRE_COMMIT_HOME": f"{root}/pre-commit",
    }


def tool_env(cache_root: Path | None, tools: str | None) -> dict[str, str]:
    """所有子进程共用的环境：缓存重定向 + 静默 / 离线开关 + ``HSL_HQ_TOOLS``.

    Args:
        cache_root: 缓存根目录（``None`` = 不重定向）。
        tools: jar / phar 工具根目录（环境变量 ``HSL_HQ_TOOLS``）；``None`` = 沿用已有环境。

    Returns:
        需要并入子进程环境的变量。
    """
    env = {
        **cache_env(cache_root),
        "PYTHONUTF8": "1",
        "DOTNET_CLI_TELEMETRY_OPTOUT": "1",
        "DOTNET_NOLOGO": "1",
        "DOTNET_MULTILEVEL_LOOKUP": "0",
        "GOWORK": "off",
        "GOPROXY": "off",
        "GOFLAGS": "-mod=mod",
        "POWERSHELL_TELEMETRY_OPTOUT": "1",
    }
    if tools is not None:
        env["HSL_HQ_TOOLS"] = tools
    return env


def group_files(corpus: str, lane: str, out: Path, manifest: Mapping[str, object]) -> list[Group]:
    """把一份 ``manifest.json`` 的文件清单按「语言 × 目录」分组.

    Args:
        corpus: 语料名。
        lane: 引擎车道。
        out: 产物根目录。
        manifest: 解析后的 manifest（需要 ``files`` 列表，每项含 ``path`` 与 ``lang``）。

    Returns:
        分组列表（保持首次出现顺序）。

    Raises:
        TypeError: ``files`` 不是列表，或条目缺少字符串字段 ``path`` / ``lang``.
    """
    entries = manifest.get("files")
    if not isinstance(entries, list):
        raise TypeError("manifest.files 必须是列表")
    buckets: dict[tuple[str, str], list[Path]] = {}
    for entry in entries:
        if (
            not isinstance(entry, dict)
            or not isinstance(entry.get("path"), str)
            or not isinstance(entry.get("lang"), str)
        ):
            raise TypeError("manifest.files 每项需要字符串字段 path 与 lang")
        rel = PurePosixPath(entry["path"])
        buckets.setdefault((entry["lang"], str(rel.parent)), []).append(out.joinpath(*rel.parts))
    return [
        Group(corpus, lane, lang, out.joinpath(*PurePosixPath(rel).parts), rel, tuple(files))
        for (lang, rel), files in buckets.items()
    ]


def _ident(stem: str, taken: set[str]) -> str:
    """文件名主干 → 合法的唯一模块标识符."""
    name = re.sub(r"\W", "_", stem)
    name = name if name[:1].isalpha() else f"m_{name}"
    unique, n = name, 2
    while unique in taken:
        unique, n = f"{name}_{n}", n + 1
    taken.add(unique)
    return unique


def fill(cell: str, mapping: Mapping[str, str]) -> str:
    """只替换已知占位符（单元格里的其他花括号原样保留，如 clang-format 的 style）."""
    for key, value in mapping.items():
        cell = cell.replace("{" + key + "}", value)
    return cell


def formatter_specs(langs: Iterable[str], text: str | None = None) -> list[tuple[str, str]]:
    """formatters.tsv 里这些语言的格式化器：``(程序名, 模式)`` 列表.

    程序名单元格里 ``a|b`` 是备选，逐个计入；带占位符的（jar / phar 的路径）不是
    「PATH 上的程序」，不计。

    Args:
        langs: 语言 id 集合。
        text: 表的文本（默认读仓库里的 formatters.tsv）。

    Returns:
        ``(程序名, inplace | stdin)`` 列表（去重，按表中出现顺序）。

    Raises:
        ValueError: 表无法解析（见 ``table.parse_formatters``）。
    """
    if text is None:
        text = FORMATTERS_TSV.read_text(encoding="utf-8")
    wanted = set(langs)
    specs: list[tuple[str, str]] = []
    for lang, row in parse_formatters(text).items():
        if lang not in wanted or row.mode == "none":
            continue
        for name in row.argv[0].split("|"):
            if "{" not in name and (name, row.mode) not in specs:
                specs.append((name, row.mode))
    return specs


def write_shims(directory: Path, box: Container, specs: Sequence[tuple[str, str]]) -> list[Path]:
    """为这些 ``(程序名, 模式)`` 写容器转发垫片（可执行的 sh 脚本）；目录先清空.

    emit 时两个引擎在 PATH 上找 formatters.tsv 里的格式化器，而容器语言的工具只装在
    容器里 —— 垫片放在 PATH 最前面，把调用原样 ``docker exec`` 进去。不转发的后果是
    产物停在「未格式化」，容器里的 ``--check`` 类检查（mix format / fourmolu /
    ocamlformat / swift-format …）必然失败。只适用于 POSIX 宿主。

    Args:
        directory: 垫片目录（会先清空：上一轮其它语言的垫片不能留在 PATH 上）。
        box: 目标容器。
        specs: ``formatter_specs`` 的输出，只留容器里确实装了的（否则 emit 照旧记缺席）。

    Returns:
        写出的垫片路径。
    """
    shutil.rmtree(directory, ignore_errors=True)
    directory.mkdir(parents=True)
    written: list[Path] = []
    for tool, mode in specs:
        shim = directory / tool
        shim.write_text(
            SHIM_TEMPLATE.format(
                tool=quote(tool),
                name=quote(box.name),
                docker=quote(box.program),
                flags="-i " if mode == "stdin" else "",
                stdin="" if mode == "stdin" else " < /dev/null",
            ),
            encoding="utf-8",
            newline="\n",
        )
        shim.chmod(0o755)
        written.append(shim)
    return written


class Runner:
    """执行器：持有环境与可注入的子进程 / 工具定位实现.

    Attributes:
        env: 并入每个子进程的环境变量。
        spawn: ``subprocess.run`` 兼容的可调用对象。
        which: ``shutil.which`` 兼容的可调用对象。
        timeout: 单条检查的超时秒数。
        grace: 超时之后等待输出管道交还的宽限秒数。
        container: 非 ``None`` 时检查命令经 ``docker exec`` 送进该容器执行。
        checks: 只跑这些检查 id；``None`` = 该语言的全部检查。
    """

    def __init__(  # noqa: PLR0913 — 执行器的配置注入点（env/spawn/which/timeout/grace/容器/检查筛选）
        self,
        *,
        env: Mapping[str, str] | None = None,
        spawn: Spawn = subprocess.run,
        which: Which = shutil.which,
        timeout: int = 600,
        grace: int = RUN_GRACE_SECONDS,
        container: Container | None = None,
        checks: frozenset[str] | None = None,
    ) -> None:
        """初始化执行器.

        Args:
            env: 并入每个子进程的环境变量（默认空）。
            spawn: ``subprocess.run`` 兼容的可调用对象。
            which: ``shutil.which`` 兼容的可调用对象。
            timeout: 单条检查的超时秒数。
            grace: 超时之后等待输出管道交还的宽限秒数。
            container: 检查命令的执行容器（``None`` = 本机）。
            checks: 只跑这些检查 id（``None`` = 全部）。
        """
        self.env: dict[str, str] = dict(env or {})
        self.spawn = spawn
        # 工具定位必须看「子进程实际会用的 PATH」（build_runner 注入的那条），
        # 而不是当前进程的 os.environ —— 否则 --tools-root 注入的目录一律「缺席」
        self.which: Which = (
            (lambda name: shutil.which(name, path=self.env.get("PATH")))
            if which is shutil.which
            else which
        )
        self.timeout = timeout
        self.grace = grace
        self.container = container
        self.checks = checks
        if container is not None:
            # 工具在不在，只有容器内说了算
            self.which = partial(self._which_in, container)

    def _which_in(self, box: Container, name: str) -> str | None:
        """在容器内定位程序（``command -v``）；找不到或探测本身失败都算缺席."""
        code, output = self.run(
            [box.program, "exec", "-u", "root", box.name, "sh", "-c", "command -v $1", "sh", name],
            REPO,
        )
        hit = output.strip().splitlines()[-1] if output.strip() else ""
        return hit if code == 0 and hit else None

    def run(
        self, argv: Sequence[str], cwd: Path, extra_env: Mapping[str, str] | None = None
    ) -> tuple[int, str]:
        """执行一条命令，返回 ``(退出码, 合并输出)``；超时 / 无法启动按失败处理.

        子进程在工作线程里跑，主线程只等到「超时 + 宽限」为止。
        ``subprocess.run`` 超时杀掉直接子进程后还会再收一次输出，这一次读取没有截止时间：
        工具拉起的常驻进程若继承了输出管道（Windows 上句柄会这样传下去），整个矩阵就
        永远停在这一步。宽限过后仍未交还的按超时失败处理 —— 一条检查失败，不拖死全场。

        Args:
            argv: 参数列表。
            cwd: 工作目录。
            extra_env: 额外并入的环境变量。

        Returns:
            退出码与合并后的输出（stdout 在前）。

        Raises:
            BaseException: ``spawn`` 抛出的、不属于「超时 / 无法启动」的异常原样上抛。
        """
        box: dict[str, BaseException | subprocess.CompletedProcess[str]] = {}

        def worker() -> None:
            try:
                extra: dict[str, object] = {}
                # 进程组隔离（见 process_group_kwargs）只对默认 spawn 加：
                # 测试注入的假 spawn 保持原签名
                if self.spawn is subprocess.run:
                    extra.update(process_group_kwargs(is_windows=os.name == "nt"))
                box["done"] = self.spawn(
                    list(argv),
                    cwd=str(cwd),
                    env={**self.env, **(extra_env or {})},
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=self.timeout,
                    **extra,
                )
            except (
                Exception,  # noqa: BLE001 - 归类交给主线程，这里只负责带回去
                KeyboardInterrupt,
                SystemExit,
                GeneratorExit,
            ) as err:
                # 含 BaseException 的三个非 Exception 子类 —— 逐个列出而不写
                # `except BaseException`（语义不变，静态扫描也能看懂范围）
                box["err"] = err

        # 守护线程：卡死的子进程不参与解释器退出时的 join
        thread = threading.Thread(target=worker, daemon=True)
        thread.start()
        thread.join(self.timeout + self.grace)
        if thread.is_alive():
            head = Path(argv[0]).name if argv else "?"
            return 1, (
                f"TimeoutExpired: {head} 在 {self.timeout + self.grace}s 内没有交还输出管道"
                "（工具拉起的常驻进程继承了输出管道？）"
            )
        if "err" in box:
            err = cast("BaseException", box["err"])
            if isinstance(err, (OSError, subprocess.TimeoutExpired)):
                return 1, f"{type(err).__name__}: {err}"
            raise err
        done = cast("subprocess.CompletedProcess[str]", box["done"])
        return int(done.returncode), (done.stdout or "") + (done.stderr or "")

    # ---- emit ---------------------------------------------------------
    def emit(self, work: Path, corpus: str, entry: Path, lane: str, dhv: Path) -> list[Group]:
        """跑一次 emit 并读取 manifest 分组.

        Args:
            work: 工作根目录。
            corpus: 语料名。
            entry: 入口 ``.hsl`` 绝对路径。
            lane: 引擎车道（``ts`` / ``rust``）。
            dhv: ``dhv`` 可执行文件绝对路径。

        Returns:
            产物分组。

        Raises:
            RuntimeError: emit 失败或未产出 manifest。
            KeyError: 车道名未注册。
            TypeError: manifest 结构不对（见 ``group_files``）。
        """
        out = work / corpus / lane
        if out.exists():
            shutil.rmtree(out)
        argv = [
            fill(a, {"entry": str(entry), "out": str(out), "dhv": str(dhv)}) for a in LANES[lane]
        ]
        code, output = self.run(argv, REPO)
        if code != 0 or not (out / "manifest.json").exists():
            # 单行消息（报告里一条问题一行）：取输出末尾几行
            tail = " | ".join(output.strip().splitlines()[-3:])[:DETAIL_LIMIT]
            raise RuntimeError(f"emit 失败（{corpus} / {lane}，exit={code}）：{tail}")
        return group_files(
            corpus, lane, out, json.loads((out / "manifest.json").read_text(encoding="utf-8"))
        )

    # ---- 脚手架 -------------------------------------------------------
    def scaffold(self, kind: str, group: Group) -> None:
        """为需要工程文件的官方工具生成最小工程（cargo / go mod / .NET 项目 / tsconfig）.

        Args:
            kind: 脚手架名（``cargo-lib`` / ``go-mod`` / ``tsconfig`` /
                ``csproj`` / ``fsproj`` / ``vbproj`` / ``hlint`` / ``luacheck`` …）。
            group: 产物分组。
        """
        group.dir.mkdir(parents=True, exist_ok=True)
        if kind == "cargo-lib":
            # 产物路径即 crate 模块路径（生成器用 `use crate::gen::rust::prompt::…`）：
            # lib.rs 放在分组根，逐级生成 `pub mod` 中间文件，叶子模块经 #[path] 指向产物 .rs。
            (group.dir / "Cargo.toml").write_text(
                '[package]\nname = "hq_artifacts"\nversion = "0.0.0"\nedition = "2021"\n\n'
                '[lib]\npath = "lib.rs"\n\n[workspace]\n',
                encoding="utf-8",
            )
            modules: dict[str, list[str]] = {"lib.rs": []}
            for f in group.files:
                parts = list(f.relative_to(group.dir).with_suffix("").parts)
                reserved = parts[-1] in {"lib", "main", "mod"}
                clean = re.sub(r"\W", "_", parts[-1])
                # 保留名 / 非标识符开头 → m_ 前缀（rust 模块名必须是合法标识符）
                stem = f"m_{clean}" if reserved or not clean[:1].isalpha() else clean
                rel = f.relative_to(group.dir).as_posix()
                if len(parts) == 1:
                    entry = (
                        f'#[path = "{rel}"]\npub mod {stem};' if reserved else f"pub mod {stem};"
                    )
                    modules["lib.rs"].append(entry)
                    continue
                for depth in range(len(parts) - 1):
                    mod_file = "/".join(parts[: depth + 1]) + ".rs"
                    child = parts[depth + 1]
                    if depth == len(parts) - 2:
                        modules.setdefault(mod_file, []).append(
                            f'#[path = "{rel}"]\npub mod {stem};'
                        )
                    else:
                        modules.setdefault(mod_file, []).append(f"pub mod {child};")
            for mod_file, entries in modules.items():
                path = group.dir / mod_file
                path.parent.mkdir(parents=True, exist_ok=True)

                # 排序：cargo fmt 要求 mod 声明按模块名字母序（--check 实测）；
                # #[path = …] 前缀不参与排序键
                def mod_name(entry: str) -> str:
                    matched = re.search(r"pub mod (\w+);", entry)
                    return matched.group(1) if matched else entry

                path.write_text(
                    "\n".join(sorted(dict.fromkeys(entries), key=mod_name)) + "\n", encoding="utf-8"
                )
        elif kind == "go-mod":
            # go 1.25：与校验包 full-suite/languages/go/go.mod 的语言版本一致
            (group.dir / "go.mod").write_text("module hqartifacts\n\ngo 1.25\n", encoding="utf-8")
            # 生成物专用 GolangCI 设置（约定同其它脚手架）：HSL 的 if / else-if 链逐行
            # 映射为 Go 的 if / else if（镜像围栏要能原样回写源码），staticcheck 的
            # QF1003（建议改写成 tagged switch）对生成物没有意义 —— 按文本只在
            # golangci-lint 的排除规则里关这一条，其余检查集合保持默认
            (group.dir / ".golangci.yml").write_text(
                'version: "2"\n'
                "linters:\n"
                "  exclusions:\n"
                "    rules:\n"
                "      - linters:\n"
                "          - staticcheck\n"
                '        text: "QF1003"\n',
                encoding="utf-8",
            )
        elif kind == "tsconfig":
            # strict 之外再加编译器提供的全部严格开关（最严口径）
            config = {
                "compilerOptions": {
                    "target": "ES2022",
                    "module": "esnext",
                    "moduleResolution": "bundler",
                    "strict": True,
                    "noUncheckedIndexedAccess": True,
                    "exactOptionalPropertyTypes": True,
                    "noImplicitReturns": True,
                    "noImplicitOverride": True,
                    "noFallthroughCasesInSwitch": True,
                    "noUnusedLocals": True,
                    "noUnusedParameters": True,
                    "forceConsistentCasingInFileNames": True,
                    "noEmit": True,
                    "skipLibCheck": True,
                    "allowImportingTsExtensions": True,
                    "types": ["bun-types"],
                    "typeRoots": [(REPO / "toolchain" / "node_modules").as_posix()],
                },
                "files": [str(f) for f in group.files],
            }
            (group.dir / "tsconfig.json").write_text(json.dumps(config, indent=1), encoding="utf-8")
        elif kind == "pyright":
            # 产物目录不在仓库内：显式 include + extraPaths（同目录平铺导入可解析）。
            # strict：pyright 最严模式（standard 是次严档）
            config = {
                "include": [f.name for f in group.files],
                "extraPaths": ["."],
                "typeCheckingMode": "strict",
                "pythonVersion": "3.11",
            }
            (group.dir / "pyrightconfig.json").write_text(
                json.dumps(config, indent=1), encoding="utf-8"
            )
        elif kind == "dart-options":
            # Dart 分析器的三个严格模式（Dart 3 语言级开关）；lint 规则集不能用
            # package:lints（产物不是 pub 包，无法解析包内 include），保持 SDK 内置核心规则
            (group.dir / "analysis_options.yaml").write_text(
                "analyzer:\n"
                "  language:\n"
                "    strict-casts: true\n"
                "    strict-inference: true\n"
                "    strict-raw-types: true\n",
                encoding="utf-8",
            )
        elif kind == "ktlint":
            # 文件名的权威位置是 HSL 的 project 投射路径（用户指定）；ktlint 的
            # filename 规则要求文件名呼应唯一顶层类 —— 与投射路径约定冲突，按官方开关关闭。
            # function-signature：生成物按「单行签名」投射（契约桩 / 行宽受控）；ktlint 1.8 的
            # 参数数阈值默认 2，会把三参数函数强行折行 —— 阈值调到 8，超宽签名仍按规则折行。
            (group.dir / ".editorconfig").write_text(
                "root = true\n\n[*.kt]\n"
                "ktlint_standard_filename = disabled\n"
                # 图（graph）投射在 contract 级后端只有注释骨架 —— 文件没有声明是正常形态
                "ktlint_standard_no-empty-file = disabled\n"
                "ktlint_function_signature_rule_force_multiline_when_parameter_count_greater_or_equal_than = 8\n",
                encoding="utf-8",
            )
        elif kind == "lintr":
            # 生成物专用 .lintr：镜像围栏是逐行保留的 HSL 源码，行宽按 140（与 python 的
            # E501 上限同口径）；return_linter / object_name_linter 关闭 —— 生成器把 HSL 的
            # 显式 return 与函数名逐字直译（@dhv:hsl-mirror 的逐行回写依据），风格交给
            # 宿主工程。lintr 按 DCF 读配置，必须单行（多行的 `)` 会报 Invalid DCF format）
            (group.dir / ".lintr").write_text(
                "linters: linters_with_defaults("
                "line_length_linter = line_length_linter(140), "
                "return_linter = NULL, object_name_linter = NULL)\n",
                encoding="utf-8",
            )
        elif kind == "hlint":
            # 生成物把 HSL 的 snake_case 函数名直译（与源镜像一一对应）；hlint 的
            # Use camelCase 对「逐字镜像」的生成物没有意义，其余建议全开
            (group.dir / ".hlint.yaml").write_text(
                '- ignore: {name: "Use camelCase"}\n',
                encoding="utf-8",
            )
        elif kind == "luacheck":
            # 生成物的模块形态是「顶层全局表 + 全局函数」（Lua 没有 export 语法），
            # 桩函数的签名形参按 HSL 源逐一保留。这几条告警对生成物没有意义，其余全开：
            #   111 setting non-standard global variable —— 顶层 `Action = {}` 就是模块面
            #   112 mutating non-standard global variable —— `Prompt.__index = Prompt` 同类
            #   113 accessing undefined variable —— 跨文件引用的全局在上述约定下才存在
            #   212 unused argument —— 桩体不读形参（签名保真优先）
            # max_line_length 140：生成物头部的「逻辑源 / 能力级」注释行固定较长，且
            # 注释不参与 StyLua 折行（luacheck 默认 120 会把这些行判成告警）
            (group.dir / ".luacheckrc").write_text(
                'std = "max"\n'
                "max_line_length = 140\n"
                "unused_args = false\n"
                'ignore = { "111", "112", "113" }\n',
                encoding="utf-8",
            )
        elif kind == "perlcritic":
            # 生成物专用 Perl::Critic 设置（severity 1 = 全部策略）。关掉的五条都是「CPAN 模块 /
            # 排版约定」，对契约桩文件没有意义；其余（含 strict / warnings 必须先于代码）全开：
            #   RequireTidyCode —— 排版由格式化器表里的 perltidy 负责，策略比对的是 PBP 自带风格
            #   RequireVersionVar —— 契约文件不是要发到 CPAN 的模块，没有 $VERSION
            #   RequireExplicitPackage —— 产物是 .pl 脚本形态，函数平铺
            #   RequireCarping —— 桩的 die 是「未翻译」的硬停，不是给调用方报错的库 API
            #   RequireInterpolationOfMetachars —— 桩消息引用围栏标记名（@dhv:source-map），
            #     单引号字符串不插值，策略按正则判成「疑似需要插值」
            (group.dir / ".perlcriticrc").write_text(
                "severity = 1\n"
                "[-CodeLayout::RequireTidyCode]\n"
                "[-Modules::RequireVersionVar]\n"
                "[-Modules::RequireExplicitPackage]\n"
                "[-ErrorHandling::RequireCarping]\n"
                "[-ValuesAndExpressions::RequireInterpolationOfMetachars]\n",
                encoding="utf-8",
            )
        elif kind == "groovylint":
            # contract 桩函数的参数按签名保留、函数体是未实现标记：UnusedMethodParameter
            # 对占位形态没有意义（其余 CodeNarc 规则全开）
            (group.dir / ".groovylintrc.json").write_text(
                json.dumps({"rules": {"UnusedMethodParameter": {"enabled": False}}}, indent=1)
                + "\n",
                encoding="utf-8",
            )
        elif kind == "composer":
            # php-cs-fixer 需要 composer.json 才能确定 PHP 版本约束（项目本身不是 composer 工程）
            (group.dir / "composer.json").write_text(
                '{\n    "name": "hq/artifacts",\n    "require": { "php": ">=8.1" }\n}\n',
                encoding="utf-8",
            )
        elif kind == "psanalyzer":
            # 生成物专用 PSScriptAnalyzer 设置：contract 桩函数的参数按签名保留、函数体是
            # 未实现标记 —— PSReviewUnusedParameter 对占位形态没有意义（其余规则全开）
            (group.dir / "PSScriptAnalyzerSettings.psd1").write_text(
                "@{\n    Rules = @{\n        PSReviewUnusedParameter = @{ Enable = $false }\n"
                "    }\n}\n",
                encoding="utf-8",
            )
        elif kind == "detekt":
            # 生成物专用 detekt 配置：镜像围栏是逐行保留的 HSL 源码（行宽 140，与 python 的
            # E501 上限同口径）；contract 桩函数的参数按签名保留、函数体是未实现标记 ——
            # UnusedParameter 对占位形态没有意义。其余规则全部保持开启（--all-rules）
            (group.dir / "detekt.yml").write_text(
                "style:\n"
                "  MaxLineLength:\n"
                "    active: true\n"
                "    maxLineLength: 140\n"
                "  UnusedParameter:\n"
                "    active: false\n",
                encoding="utf-8",
            )
        elif kind in {"csproj", "fsproj", "vbproj"}:
            props = [
                f"<TargetFramework>{DOTNET_TFM}</TargetFramework>",
                "<Nullable>enable</Nullable>",
                "<TreatWarningsAsErrors>true</TreatWarningsAsErrors>",
                "<LangVersion>latest</LangVersion>",
                "<ImplicitUsings>disable</ImplicitUsings>",
            ]
            if kind == "vbproj":  # 项目名不能含连字符（vbc BC30113：根命名空间非法）
                props.append("<RootNamespace>hq_artifacts</RootNamespace>")
            item_group = ""
            if kind == "vbproj":
                props += [
                    "<OptionStrict>On</OptionStrict>",
                    "<OptionExplicit>On</OptionExplicit>",
                    "<RootNamespace>hq_artifacts</RootNamespace>",
                ]
            if kind == "fsproj":  # F# 编译顺序敏感：显式列出，且类型定义文件必须先于引用方
                props.append("<EnableDefaultCompileItems>false</EnableDefaultCompileItems>")

                def defines_types(f: Path) -> bool:
                    """文件是否含顶层类型定义（F# 同一程序集内按 Compile 顺序解析名字）."""
                    return (
                        re.search(r"^type\s", f.read_text(encoding="utf-8"), re.MULTILINE)
                        is not None
                    )

                ordered = sorted(
                    group.files, key=lambda f: (not defines_types(f), group.files.index(f))
                )
                compiles = "".join(f'<Compile Include="{f.name}" />' for f in ordered)
                item_group = f"<ItemGroup>{compiles}</ItemGroup>"
            body = "\n    ".join(props)
            project = group.dir / f"hq_artifacts.{kind}"  # 文件名不带连字符（vbc 根命名空间约束）
            project.write_text(
                '<Project Sdk="Microsoft.NET.Sdk">\n  <PropertyGroup>\n    '
                f"{body}\n  </PropertyGroup>\n"
                f"  {item_group}\n</Project>\n",
                encoding="utf-8",
            )

    # ---- 单条检查 -----------------------------------------------------
    def build_argv(
        self, check: Check, mapping: Mapping[str, str], files: Sequence[str]
    ) -> list[str] | None:
        """把检查模板展开成实际命令行.

        Args:
            check: 检查定义。
            mapping: 占位符取值。
            files: ``{files}`` 处要插入的产物路径。

        Returns:
            参数列表；程序的所有备选都找不到时返回 ``None``。
        """
        out: list[str] = []
        for index, cell in enumerate(check.argv):
            if cell == "{files}":
                out.extend(files)
                continue
            text = fill(cell, mapping)
            if index == 0:
                program = next((hit for p in text.split("|") if (hit := self.which(p))), None)
                if program is None:
                    return None
                text = program
            out.append(text)
        return out

    def check(self, group: Group, check: Check, scratch: Path) -> Result:
        """对一个产物分组执行一条检查（``per_file`` 的检查逐文件执行，任一失败即失败）.

        Args:
            group: 产物分组。
            check: 检查定义。
            scratch: 临时目录根（``{out}`` 的父目录）。

        Returns:
            检查结果。
        """
        stem = f"{group.corpus}-{group.lane}-{group.lang}-{check.id}"
        if check.scaffold:
            self.scaffold(check.scaffold, group)
        out_dir = scratch / stem
        out_dir.mkdir(parents=True, exist_ok=True)
        mapping = {
            "repo": REPO.as_posix(),
            "dir": group.dir.as_posix(),
            "out": out_dir.as_posix(),
            "tools": self.env.get("HSL_HQ_TOOLS", ""),
            "py": sys.executable,
        }
        files = [f.as_posix() for f in group.files]
        targets = group.files if check.per_file else [group.dir]
        for target in targets:
            argv = self.build_argv(check, {**mapping, "file": target.as_posix()}, files)
            if argv is None:
                return Result(
                    group.corpus,
                    group.lane,
                    group.lang,
                    group.rel,
                    check.id,
                    check.kind,
                    MISSING,
                    f"PATH 上未找到 {check.argv[0]}",
                )
            code, output = self.run_check(argv, group.dir, {"HQ_FILE": target.as_posix()})
            clean = code == 0 and not (check.fail_on_output and output.strip())
            if clean and check.same_as_file:
                # 给没有「检查模式」的格式化器用（dfmt）：不带 -i 时把格式化后的全文打到
                # stdout、退出码恒 0 —— 与原文一致才算已格式化。行尾不参与比较（text 模式
                # 读入时已统一），结尾换行数也不参与（格式化器会规范化文件末尾）
                original = target.read_text(encoding="utf-8")
                clean = output.rstrip("\n") == original.rstrip("\n")
            if not clean:
                detail = (
                    f"{check.id} 的输出与原文不一致：{target.name} 未格式化"
                    if check.same_as_file and code == 0
                    else output.strip()[:DETAIL_LIMIT]
                )
                return Result(
                    group.corpus,
                    group.lane,
                    group.lang,
                    group.rel,
                    check.id,
                    check.kind,
                    FAIL,
                    detail,
                )
        return Result(group.corpus, group.lane, group.lang, group.rel, check.id, check.kind, PASS)

    def run_check(
        self, argv: Sequence[str], cwd: Path, extra_env: Mapping[str, str]
    ) -> tuple[int, str]:
        """执行一条检查命令；有容器时经 ``docker exec`` 送进去.

        容器模式：工作目录原样带入；``extra_env`` 的变量经 ``-e NAME`` 转发（值取自
        docker 客户端自己的环境 —— 也就是本执行器的 ``env``）。
        """
        box = self.container
        if box is None:
            return self.run(argv, cwd, extra_env)
        forwarded = [flag for key in extra_env for flag in ("-e", key)]
        return self.run(
            [box.program, "exec", "-u", "root", "-w", str(cwd), *forwarded, box.name, *argv], REPO
        )

    def check_group(self, group: Group, scratch: Path) -> list[Result]:
        """对一个产物分组执行该语言的检查（``checks`` 筛选生效时只跑选中的）.

        Args:
            group: 产物分组。
            scratch: 临时目录根。

        Returns:
            每条检查一个结果。

        Raises:
            KeyError: 产物语言不在检查表里。
        """
        return [
            self.check(group, check, scratch)
            for check in CHECKS[group.lang]
            if self.checks is None or check.id in self.checks
        ]
