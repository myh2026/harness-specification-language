# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""命令行：``uv run python -m hq [选项]``.

默认跑四份门禁语料 × 两个引擎车道（dhv-ts / dhv）× 全部后端语言。
退出码：0 = 棘轮通过；1 = 有基线外的失败（``--strict`` 下任一失败或缺席）；
2 = 用法或环境错误。
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
from pathlib import Path
from typing import TYPE_CHECKING

from . import report
from .engine import (
    FAIL,
    MISSING,
    PASS,
    Container,
    Group,
    Runner,
    Which,
    formatter_specs,
    tool_env,
    write_shims,
)
from .table import CHECKS, KINDS, LANGS, REPO

if TYPE_CHECKING:
    from collections.abc import Callable, Mapping, Sequence
DEFAULT_CORPORA: tuple[tuple[str, str], ...] = (
    ("kernel-tour", "toolchain/dhv-ts/examples/kernel-tour.hsl"),
    ("pattern-tour", "toolchain/dhv-ts/examples/pattern-tour.hsl"),
    ("agent", "toolchain/examples/backends-demo/agent.hsl"),
    ("dsh", "toolchain/examples/dsh/dsh.hsl"),
)
DEFAULT_BASELINE = REPO / "tests" / "hq-baseline.json"
# 全部检查 id（--check 的合法取值）
CHECK_IDS: tuple[str, ...] = tuple(
    sorted({check.id for checks in CHECKS.values() for check in checks})
)
# 平台判定（测试可替换以覆盖两个分支；运行期不会变）
IS_WINDOWS = os.name == "nt"
# 工具链根下的已知可执行目录（相对路径；存在的才并入 PATH）。顺序 = 优先级。
# hq-tools/ 是「官方发行包解压即用」的工具（无安装器）：crystal / julia / nim /
# groovy / scala / cppcheck / golangci-lint / dmd / ruby / perl / erlang / elixir …
# —— 与 hq/bin 里的单文件工具同源。
TOOLCHAIN_SUBDIRS: tuple[str, ...] = (
    "hq/bin",
    "hq/dotnet-tools",
    "hq/gems/bin",
    "hq/npm/node_modules/.bin",
    "hq-tools/golangci-lint-*",
    "hq-tools/scala-*/bin",
    "hq-tools/cppcheck",
    "hq-tools/crystal/bin",
    "hq-tools/julia-*/bin",
    "hq-tools/nim-*/bin",
    "hq-tools/groovy-*/bin",
    "hq-tools/php",
    "hq-tools/dmd-*/dmd2/windows/bin",
    "hq-tools/ruby-*/bin",
    # Strawberry Perl：cpan 安装的脚本（perlcritic / perltidy）在 site/bin，解释器在 bin
    "hq-tools/strawberry-perl-*/perl/site/bin",
    "hq-tools/strawberry-perl-*/perl/bin",
    "hq-tools/erlang-*/bin",
    "hq-tools/elixir-*/bin",
    "hq-tools/erlfmt-*",
    "go/go/bin",
    "dotnet",
    "llvm/clang+llvm-*/bin",
    "dart/dart-sdk/bin",
    "kotlinc/kotlinc/bin",
    "zig/zig-*-windows-*",
    "dmd/dmd2/windows/bin",
    "scala-cli",
    "scalafmt",
    "hlint/hlint-*",
    "julia/julia-*/bin",
    "nickel",
    "mm/shell/bin",
    "mm/ruby/bin",
    "mm/ruby/Library/bin",
    "mm/php/Library/bin",
    "mm/lua/Library/bin",
    "mm/r/Scripts",
    "mm/r/bin",
    "mm/r/Library/bin",
    "mm/ocaml/Library/bin",
    "mm/erlang/bin",
)


def toolchain_dirs(root: Path) -> list[Path]:
    """工具链根下实际存在的可执行目录（通配段展开，保持声明顺序）.

    Args:
        root: 工具链根目录（如 D:/cccp/hsl-build）。

    Returns:
        目录列表（只含有存在的）。
    """
    out: list[Path] = []
    for pattern in TOOLCHAIN_SUBDIRS:
        if "*" in pattern:
            out += sorted(p for p in root.glob(pattern) if p.is_dir())
        else:
            candidate = root / pattern
            if candidate.is_dir():
                out.append(candidate)
    return out


CACHE_SUBDIRS = (
    "go-build",
    "gopath",
    "gotmp",
    "dotnet-home",
    "nuget/packages",
    "julia",
    "coursier",
)


def dhv_path() -> Path:
    """Rust 引擎 dhv 可执行文件的默认位置（随平台取扩展名）.

    Returns:
        release 构建的 dhv 路径。
    """
    exe = REPO / "toolchain" / "dhv" / "target" / "release" / "dhv"
    return exe.with_suffix(".exe") if os.name == "nt" else exe  # pragma: no branch


def work_root(args: argparse.Namespace) -> Path:
    """矩阵的工作目录（产物、脚手架、容器垫片都落在这里；默认在仓库内的 .hsl-runs 下）."""
    return args.work or REPO / ".hsl-runs" / "hq-matrix"


def seed_ocamlformat(work: Path) -> Path | None:
    """把仓库里的 ocamlformat 口径复制成工作根的 ``.ocamlformat``.

    ocamlformat 只从 ``.ocamlformat`` 文件读配置（``--config`` 是 ``k=v`` 覆盖、
    不是配置文件路径），并且按输入文件向上查找。产物都落在工作根之下，所以把这份
    配置放在工作根，emit 的自动格式化与矩阵检查就共用同一口径。仓库里不叫
    ``.ocamlformat``：避免它被当成整个 toolchain 目录树的隐式配置。

    Args:
        work: 矩阵工作根目录。

    Returns:
        写出的配置文件路径；源文件不存在时返回 ``None``。
    """
    source = REPO / "toolchain" / "ocamlformat.generated"
    if not source.is_file():
        return None
    work.mkdir(parents=True, exist_ok=True)
    target = work / ".ocamlformat"
    target.write_bytes(source.read_bytes())
    return target


def build_parser() -> argparse.ArgumentParser:
    """构造参数解析器.

    Returns:
        配置完成的 ``ArgumentParser``。
    """
    ap = argparse.ArgumentParser(prog="python -m hq", description="HSL 生成物 38 语言质量矩阵")
    ap.add_argument(
        "--corpus", action="append", metavar="NAME=ENTRY", help="语料（可重复；默认四份门禁语料）"
    )
    ap.add_argument("--lane", action="append", choices=("ts", "rust"), help="引擎车道（可重复）")
    ap.add_argument("--lang", action="append", choices=LANGS, help="只跑这些语言（可重复）")
    ap.add_argument(
        "--check", action="append", metavar="ID", choices=CHECK_IDS, help="只跑这些检查（可重复）"
    )
    ap.add_argument(
        "--container",
        metavar="NAME",
        help="检查命令经 docker exec 送进已在运行的容器 NAME 执行（仓库须以同一路径挂载进"
        "容器；工具定位也在容器内）。所选语言的格式化器调用（emit 时）经 PATH 垫片进同一个"
        "容器，所以必须同时给出 --lang。容器执行程序默认 docker，可用环境变量 HSL_HQ_DOCKER 改",
    )
    ap.add_argument("--work", type=Path, help="工作目录（默认 <repo>/.hsl-runs/hq-matrix）")
    ap.add_argument(
        "--cache-root", type=Path, help="工具链缓存根目录（cargo / go / dotnet / julia … 全落这里）"
    )
    ap.add_argument("--tools", type=Path, help="jar / phar 工具根目录（HSL_HQ_TOOLS）")
    ap.add_argument("--path", type=Path, action="append", help="追加到 PATH 前面的目录（可重复）")
    ap.add_argument(
        "--tools-root",
        type=Path,
        default=Path(os.environ.get("HSL_HQ_TOOLS_ROOT", ""))
        if os.environ.get("HSL_HQ_TOOLS_ROOT")
        else None,
        help="工具链根目录（自动把其中已知的 bin 目录并入 PATH；默认 $HSL_HQ_TOOLS_ROOT）",
    )
    ap.add_argument(
        "--baseline",
        type=Path,
        default=DEFAULT_BASELINE,
        help="基线文件（默认 tests/hq-baseline.json）",
    )
    ap.add_argument("--update-baseline", action="store_true", help="把当前未通过集合写回基线文件")
    ap.add_argument("--json", type=Path, help="机读报告输出位置（默认 <work>/report.json）")
    ap.add_argument("--dhv", type=Path, default=dhv_path(), help="dhv 可执行文件")
    ap.add_argument("--strict", action="store_true", help="任一失败或缺席即判定失败")
    ap.add_argument("--verbose", action="store_true", help="打印每条失败的输出摘要")
    return ap


def parse_corpora(spec: Sequence[str] | None) -> list[tuple[str, str]]:
    """解析 ``--corpus NAME=ENTRY``；未给出时用默认四份.

    Args:
        spec: ``--corpus`` 的原始取值列表。

    Returns:
        ``(语料名, 入口路径)`` 列表。

    Raises:
        ValueError: 条目缺 ``=``。
    """
    if not spec:
        return list(DEFAULT_CORPORA)
    out = []
    for item in spec:
        name, sep, entry = item.partition("=")
        if not sep or not name or not entry:
            raise ValueError(f"--corpus 需要 NAME=ENTRY 形式，收到 {item!r}")
        out.append((name, entry))
    return out


def load_baseline(path: Path) -> report.Baseline:
    """读取基线文件（不存在 = 空基线）.

    Args:
        path: 基线文件路径。

    Returns:
        已知未通过集合（键 → ``fail`` / ``missing``）。
    """
    if not path.exists():
        return {}
    data = json.loads(path.read_text(encoding="utf-8"))
    return {str(k): str(v) for k, v in data.items()}


def dump_baseline(summary: Mapping[str, Mapping[str, str]]) -> str:
    """把当前未通过集合序列化成基线文本（按键排序，便于 diff）.

    Args:
        summary: ``report.aggregate`` 的输出。

    Returns:
        JSON 文本。
    """
    current = {
        report.key(lang, check): status
        for lang, cells in summary.items()
        for check, status in cells.items()
        if status != PASS
    }
    return json.dumps(dict(sorted(current.items())), ensure_ascii=False, indent=1) + "\n"


def build_runner(args: argparse.Namespace, *, locate: Which | None = None) -> Runner:
    """按命令行参数构造默认执行器（PATH、缓存目录、``HSL_HQ_TOOLS``）.

    Args:
        args: 解析后的参数。
        locate: 容器模式下判断「程序在容器里装了没有」的函数（默认真去容器里查；
            测试注入）。

    Returns:
        就绪的执行器。
    """
    base = dict(os.environ)
    # 仓库自带的工具目录（uv 管理的 Python 工具 + bun 管理的 node 工具）。
    # uv 的 venv 在 Windows 上是 .venv/Scripts、POSIX 上是 .venv/bin —— 只认 Scripts
    # 会让 Linux / macOS 的 CI 拿不到仓库级工具目录，PATH 前缀整个空掉
    venv_bin = REPO / ".venv" / ("Scripts" if IS_WINDOWS else "bin")
    prefix: list[Path] = [
        p for p in (venv_bin, REPO / "toolchain" / "node_modules" / ".bin") if p.is_dir()
    ]
    prefix += list(args.path or [])
    if args.tools_root:  # 工具链根：把已知的 bin 目录并入 PATH（shell 不必手工拼一长串）
        prefix += toolchain_dirs(args.tools_root)
    # 前缀为空也成立：join 后等价于原 PATH
    base["PATH"] = os.pathsep.join([str(p) for p in [*prefix, base.get("PATH", "")]])
    if args.cache_root:
        for sub in CACHE_SUBDIRS:
            (args.cache_root / sub).mkdir(parents=True, exist_ok=True)
    tools = args.tools.as_posix() if args.tools else None
    env = {**base, **tool_env(args.cache_root, tools)}
    # dotnet 工具（csharpier / fantomas 的 apphost）按 DOTNET_ROOT 找运行时，不查 PATH
    if dotnet := shutil.which("dotnet", path=env.get("PATH")):  # pragma: no branch
        env.setdefault("DOTNET_ROOT", str(Path(dotnet).parent))
    # Windows：dhv 的格式化并发在「Python 管道下」会连带终止调用进程（并发拉起多个
    # JVM / 守护进程时的控制台行为；bash / CI 下无此问题）。矩阵在 Windows 上串行格式化，
    # 换来可重复的结论；Linux CI 保持并发（缺省 4）。
    if IS_WINDOWS:
        env.setdefault("DHV_FORMAT_JOBS", "1")
    # PowerShell 模块（PSScriptAnalyzer）按 PSModulePath 发现，不查 PATH
    if args.tools_root and (psmods := args.tools_root / "psmodules").is_dir():
        env["PSModulePath"] = os.pathsep.join(
            [str(psmods), env["PSModulePath"]] if "PSModulePath" in env else [str(psmods)]
        )
    container = None
    if args.container:
        container = Container(args.container, os.environ.get("HSL_HQ_DOCKER") or "docker")
        # emit 时两个引擎按 formatters.tsv 调官方格式化器 —— 所选语言的工具只装在容器里：
        # PATH 最前面放一层转发垫片，让这些调用也进容器（否则产物停在未格式化，容器里的
        # --check 类检查必然失败）。容器里没有的格式化器不转发（emit 照旧记「缺席」）；
        # 容器模式必须用 --lang 指明容器提供的语言（见 main）
        find = locate if locate is not None else Runner(env=env, container=container).which
        specs = [spec for spec in formatter_specs(set(args.lang or ())) if find(spec[0])]
        shims = work_root(args) / "shims"
        write_shims(shims, container, specs)
        env["PATH"] = os.pathsep.join([str(shims), env["PATH"]])
    return Runner(
        env=env,
        container=container,
        checks=frozenset(args.check) if args.check else None,
    )


def collect_groups(
    args: argparse.Namespace, runner: Runner, *, work: Path, langs: set[str]
) -> tuple[list[Group], list[str]]:
    """逐语料、逐车道 emit 并分组；收集错误（emit 失败 / 表外语言）而不是中断.

    Args:
        args: 解析后的参数。
        runner: 执行器。
        work: 工作目录。
        langs: 要检查的语言集合。

    Returns:
        ``(分组列表, 错误说明列表)``。
    """
    groups: list[Group] = []
    errors: list[str] = []
    for name, entry in parse_corpora(args.corpus):
        for lane in args.lane or ["ts", "rust"]:
            try:
                emitted = runner.emit(work, name, (REPO / entry).resolve(), lane, args.dhv)
            except (RuntimeError, ValueError, TypeError, OSError, KeyError) as err:
                errors.append(f"{name} / {lane}：{err}")
                continue
            # 检查表与后端注册表不一致（manifest 里出现表外语言）如实报错，不静默跳过
            unknown = {g.lang for g in emitted} - set(LANGS)
            errors += [f"{name} / {lane}：语言 {lang} 不在检查表里" for lang in sorted(unknown)]
            groups += [g for g in emitted if g.lang in langs]
    return groups, errors


def run(args: argparse.Namespace, runner: Runner, lines: list[str] | None = None) -> int:
    """矩阵主流程：emit → 检查 → 聚合 → 棘轮判定 → 输出.

    Args:
        args: 解析后的参数。
        runner: 执行器。
        lines: 文本输出收集列表（``None`` = 打印到标准输出；测试注入）。

    Returns:
        进程退出码（0 / 1 / 2）。

    Raises:
        ValueError: ``--corpus`` 格式不对。
    """
    emit: Callable[[str], object] = print if lines is None else lines.append
    work = work_root(args)
    seed_ocamlformat(work)
    scratch = work / "scratch"
    groups, errors = collect_groups(args, runner, work=work, langs=set(args.lang or LANGS))
    results = [r for group in groups for r in runner.check_group(group, scratch)]

    summary = report.aggregate(results)
    baseline = {} if args.update_baseline else load_baseline(args.baseline)
    problems = errors + report.ratchet(summary, baseline, strict=args.strict)
    if args.update_baseline:
        dumped = dump_baseline(summary)
        args.baseline.parent.mkdir(parents=True, exist_ok=True)
        args.baseline.write_text(dumped, encoding="utf-8")
        emit(f"基线已更新：{args.baseline}（{len(dumped.splitlines()) - 1} 条）")

    for row in report.render(summary, KINDS).splitlines():
        emit(row)
    tally = [sum(1 for r in results if r.status == t) for t in (PASS, MISSING, FAIL)]
    emit("")
    emit(
        f"共 {len(groups)} 组产物 · {len(results)} 条检查："
        f"{tally[0]} 通过 · {tally[1]} 工具缺席 · {tally[2]} 失败"
    )
    for name in report.stale(summary, baseline):
        emit(f"ℹ 基线过期（已不再成立，可收紧）：{name}")
    if args.verbose:
        for name, items in report.failures(results).items():
            head = items[0]
            emit("")
            emit(
                f"--- {name}（{len(items)} 组未通过，{head.status}）"
                f"{head.corpus}/{head.lane}/{head.group}"
            )
            if head.detail:
                emit(head.detail)
    report_path = args.json or work / "report.json"
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(
        report.to_json(summary, results, problems, strict=args.strict), encoding="utf-8"
    )
    emit("")
    emit(f"报告：{report_path}")
    if problems:
        emit("✗ 矩阵门禁未通过：")
        for problem in problems:
            emit(f"  - {problem}")
        return 1
    emit("✓ 矩阵门禁通过")
    return 0


def main(
    argv: Sequence[str] | None = None, runner_factory: Callable[[Runner], Runner] | None = None
) -> int:
    """命令行入口.

    Args:
        argv: 参数列表（默认取 ``sys.argv[1:]``）。
        runner_factory: 替换默认执行器的工厂（测试注入）。

    Returns:
        进程退出码（0 / 1 / 2）。
    """
    args = build_parser().parse_args(argv)
    if args.container and not args.lang:
        # 垫片按语言生成：不指明语言就只能给全部语言生成，那会把 runner 上本来有的
        # 格式化器（prettier / ruff …）也劫持进一个并没有它们的容器
        print("错误：--container 需要同时给出 --lang（该容器提供的语言）", file=sys.stderr)
        return 2
    default = build_runner(args)
    try:
        return run(args, runner_factory(default) if runner_factory else default)
    except (ValueError, OSError, json.JSONDecodeError) as err:
        print(f"错误：{err}", file=sys.stderr)
        return 2
