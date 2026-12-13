# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""engine：环境构造、manifest 分组、脚手架、命令行展开、检查执行（全部走假执行器）."""

import json
import os
import subprocess
import threading
from pathlib import Path

import pytest

from conftest import Fake
from hq import cli, engine, table
from hq.engine import FAIL, MISSING, PASS, Group, Runner, cache_env, fill, group_files, tool_env
from hq.table import Check, parse_formatters

PYTHON_IDS = [c.id for c in table.CHECKS["python"]]


def group(tmp_path: Path, lang: str = "python", files: tuple[str, ...] = ("a.py", "b.py")) -> Group:
    base = tmp_path / "out" / lang
    base.mkdir(parents=True, exist_ok=True)
    for name in files:
        (base / name).parent.mkdir(parents=True, exist_ok=True)
        (base / name).write_text("x\n", encoding="utf-8")
    return Group("demo", "ts", lang, base, f"gen/{lang}", tuple(base / n for n in files))


def test_cache_env_none_and_root(tmp_path: Path) -> None:
    assert cache_env(None) == {}
    env = cache_env(tmp_path)
    root = tmp_path.as_posix()
    assert env["CARGO_TARGET_DIR"] == f"{root}/cargo-target"
    assert env["GOMODCACHE"] == f"{root}/gopath/pkg/mod"
    assert len(env) == 11


def test_tool_env_variants(tmp_path: Path) -> None:
    bare = tool_env(None, None)
    assert "HSL_HQ_TOOLS" not in bare and bare["GOPROXY"] == "off"
    full = tool_env(tmp_path, "/tools")
    assert full["HSL_HQ_TOOLS"] == "/tools"
    assert full["NUGET_PACKAGES"] == f"{tmp_path.as_posix()}/nuget/packages"


def test_group_files_orders_and_nests(tmp_path: Path) -> None:
    manifest = {
        "files": [
            {"path": "gen/python/a.py", "lang": "python"},
            {"path": "gen/python/b.py", "lang": "python"},
            {"path": "gen/rust/x/src/lib.rs", "lang": "rust"},
            {"path": "config/agent.yml", "lang": "yaml"},
        ]
    }
    groups = group_files("c", "ts", tmp_path, manifest)
    assert [(g.lang, g.rel, len(g.files)) for g in groups] == [
        ("python", "gen/python", 2),
        ("rust", "gen/rust/x/src", 1),
        ("yaml", "config", 1),
    ]
    assert groups[1].files[0] == tmp_path / "gen" / "rust" / "x" / "src" / "lib.rs"
    assert groups[2].dir == tmp_path / "config"


@pytest.mark.parametrize(
    "manifest",
    [
        {},
        {"files": "x"},
        {"files": [1]},
        {"files": [{"lang": "python"}]},
        {"files": [{"path": "a"}]},
    ],
)
def test_group_files_rejects_bad_manifest(tmp_path: Path, manifest: dict[str, object]) -> None:
    with pytest.raises(TypeError):
        group_files("c", "ts", tmp_path, manifest)


def test_ident_and_fill() -> None:
    taken: set[str] = set()
    assert engine._ident("agent", taken) == "agent"
    assert engine._ident("2fast", taken) == "m_2fast"
    assert engine._ident("a-b", taken) == "a_b"
    assert engine._ident("a_b", taken) == "a_b_2"
    assert (
        fill("--style={BasedOnStyle: Google} {repo}", {"repo": "/r"})
        == "--style={BasedOnStyle: Google} /r"
    )


class Script:
    """直接构造 ``subprocess.run`` 兼容的假执行器（异常路径用）."""

    def __init__(self, exc: Exception | None = None) -> None:
        self.exc = exc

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
        del argv, cwd, env, capture_output, text, encoding, errors, timeout
        if self.exc:
            raise self.exc
        return subprocess.CompletedProcess(["p"], 0, "out", "err")


def test_runner_run_outcomes() -> None:
    default = Runner()
    assert default.env == {} and default.timeout == 600 and default.grace == 30
    code, out = Runner(spawn=Script()).run(["p"], Path())
    assert (code, out) == (0, "outerr")
    code, out = Runner(spawn=Script(OSError("nope"))).run(["p"], Path(), {"X": "1"})
    assert code == 1 and out == "OSError: nope"
    code, out = Runner(spawn=Script(subprocess.TimeoutExpired("p", 1))).run(["p"], Path())
    assert code == 1 and "TimeoutExpired" in out
    # 与「超时 / 无法启动」无关的异常原样上抛（emit 的调用方按类型分别处理）
    with pytest.raises(ValueError, match="boom"):
        Runner(spawn=Script(ValueError("boom"))).run(["p"], Path())


@pytest.mark.parametrize("argv", [["slow-tool", "x"], []])
def test_runner_run_gives_up_when_the_output_pipe_is_never_returned(argv: list[str]) -> None:
    # 子进程超时后仍不交还输出管道（常驻进程继承了句柄）：宽限一过按失败处理，
    # 不能让整个矩阵停在这一步
    release = threading.Event()

    def stuck(cmd: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        del kwargs
        release.wait(10)
        return subprocess.CompletedProcess(cmd, 0, "", "")

    try:
        code, out = Runner(spawn=stuck, timeout=0, grace=0).run(argv, Path())
    finally:
        release.set()
    assert code == 1
    assert "TimeoutExpired" in out and "0s" in out and "输出管道" in out
    assert (argv[0] if argv else "?") in out


def test_emit_groups_and_errors(tmp_path: Path, fake: Fake) -> None:
    runner = Runner(spawn=fake, which=fake.which)
    work = tmp_path / "work"
    groups = runner.emit(work, "demo", tmp_path / "e.hsl", "ts", tmp_path / "dhv")
    assert [(g.lang, g.rel) for g in groups] == [("python", "gen/python")]
    assert fake.calls[0][0][-2:] == ["--format", "auto"]
    # 重复 emit（同车道）：旧目录被清掉重来
    (work / "demo" / "ts" / "stale.txt").write_text("x", encoding="utf-8")
    runner.emit(work, "demo", tmp_path / "e.hsl", "ts", tmp_path / "dhv")
    assert not (work / "demo" / "ts" / "stale.txt").exists()
    runner.emit(work, "demo", tmp_path / "e.hsl", "rust", tmp_path / "dhv")
    assert "-o" in fake.calls[-1][0] and "--out" not in fake.calls[-1][0]
    with pytest.raises(KeyError):
        runner.emit(work, "demo", tmp_path / "e.hsl", "cobol", tmp_path / "dhv")
    fake.emit_mode = "code"
    with pytest.raises(RuntimeError, match="exit=1"):
        runner.emit(work, "demo", tmp_path / "e.hsl", "ts", tmp_path / "dhv")
    fake.emit_mode = "nomanifest"
    with pytest.raises(RuntimeError, match="emit 失败"):
        runner.emit(work, "demo", tmp_path / "e.hsl", "ts", tmp_path / "dhv")


def test_emit_bad_manifest_shape(tmp_path: Path, fake: Fake) -> None:
    real = fake._emit

    def emit(argv: list[str]) -> subprocess.CompletedProcess[str]:
        done = real(argv)
        out = Path(argv[argv.index("--out") + 1])
        (out / "manifest.json").write_text(json.dumps({"files": "nope"}), encoding="utf-8")
        return done

    fake._emit = emit  # type: ignore[method-assign]
    with pytest.raises(TypeError):
        Runner(spawn=fake, which=fake.which).emit(
            tmp_path, "d", tmp_path / "e.hsl", "ts", tmp_path / "dhv"
        )


def test_scaffolds(tmp_path: Path) -> None:
    runner = Runner()
    py = group(tmp_path, "python")
    runner.scaffold(
        "cargo-lib", group(tmp_path, "rust", ("agent.rs", "lib.rs", "main.rs", "2x.rs", "a-b.rs"))
    )
    rust = tmp_path / "out" / "rust"
    # crate 根 = 分组目录：lib.rs 与产物同层，保留名（lib/main）经 #[path] 别名
    lib = (rust / "lib.rs").read_text(encoding="utf-8")
    assert "pub mod agent;" in lib
    assert "pub mod m_lib;" in lib and "pub mod m_main;" in lib
    assert "pub mod m_2x;" in lib and "pub mod a_b;" in lib
    # 模块声明按字母序（cargo fmt 要求）
    mods = [ln for ln in lib.splitlines() if ln.startswith("pub mod")]
    assert mods == sorted(mods)
    assert "[workspace]" in (rust / "Cargo.toml").read_text(encoding="utf-8")
    # 嵌套目录：中间层模块文件逐级生成（crate::sub::deep 可解析），两层嵌套也覆盖 else 分支
    nested = group(tmp_path / "nest", "rust", ("sub/deep.rs", "sub/deeper/x.rs"))
    runner.scaffold("cargo-lib", nested)
    sub_mod = (nested.dir / "sub.rs").read_text(encoding="utf-8")
    assert '#[path = "sub/deep.rs"]' in sub_mod and "pub mod deep;" in sub_mod
    assert "pub mod deeper;" in sub_mod
    deeper = (nested.dir / "sub" / "deeper.rs").read_text(encoding="utf-8")
    assert '#[path = "sub/deeper/x.rs"]' in deeper
    runner.scaffold("go-mod", group(tmp_path, "go"))
    # go 1.25：与校验包 go/go.mod 的语言版本一致
    assert (tmp_path / "out" / "go" / "go.mod").read_text(
        encoding="utf-8"
    ) == "module hqartifacts\n\ngo 1.25\n"
    runner.scaffold("tsconfig", group(tmp_path, "typescript", ("a.ts",)))
    config = json.loads(
        (tmp_path / "out" / "typescript" / "tsconfig.json").read_text(encoding="utf-8")
    )
    opts = config["compilerOptions"]
    assert opts["strict"] is True and len(config["files"]) == 1
    # strict 之外的编译器严格开关（最严口径）
    for flag in (
        "noUncheckedIndexedAccess",
        "exactOptionalPropertyTypes",
        "noImplicitReturns",
        "noImplicitOverride",
        "noFallthroughCasesInSwitch",
        "noUnusedLocals",
        "noUnusedParameters",
        "forceConsistentCasingInFileNames",
    ):
        assert opts[flag] is True, flag
    runner.scaffold("pyright", group(tmp_path, "python", ("a.py",)))
    pyright = json.loads(
        (tmp_path / "out" / "python" / "pyrightconfig.json").read_text(encoding="utf-8")
    )
    assert pyright["typeCheckingMode"] == "strict" and pyright["include"] == ["a.py"]
    runner.scaffold("dart-options", group(tmp_path, "dart"))
    assert "strict-casts: true" in (tmp_path / "out" / "dart" / "analysis_options.yaml").read_text(
        encoding="utf-8"
    )
    runner.scaffold("csproj", group(tmp_path, "csharp"))
    cs = (tmp_path / "out" / "csharp" / "hq_artifacts.csproj").read_text(encoding="utf-8")
    assert "<ImplicitUsings>disable</ImplicitUsings>" in cs and "OptionStrict" not in cs
    runner.scaffold("fsproj", group(tmp_path, "fsharp"))
    fs = (tmp_path / "out" / "fsharp" / "hq_artifacts.fsproj").read_text(encoding="utf-8")
    assert '<Compile Include="a.py" />' in fs and "<EnableDefaultCompileItems>false" in fs
    runner.scaffold("vbproj", group(tmp_path, "vb"))
    vb = (tmp_path / "out" / "vb" / "hq_artifacts.vbproj").read_text(encoding="utf-8")
    assert "<OptionStrict>On</OptionStrict>" in vb and "ItemGroup>" not in vb
    assert "<RootNamespace>hq_artifacts</RootNamespace>" in vb
    runner.scaffold("ktlint", group(tmp_path, "kotlin"))
    assert "ktlint_standard_filename = disabled" in (
        tmp_path / "out" / "kotlin" / ".editorconfig"
    ).read_text(encoding="utf-8")
    runner.scaffold("unknown", py)  # 未登记的脚手架名：只建目录


def test_scaffolds_tool_configs(tmp_path: Path) -> None:
    # 生成物专用工具配置（每条都只豁免「投射形态」冲突的规则，其余全开）
    runner = Runner()
    runner.scaffold("detekt", group(tmp_path, "kotlin", ("a.kt",)))
    detekt = (tmp_path / "out" / "kotlin" / "detekt.yml").read_text(encoding="utf-8")
    assert "maxLineLength: 140" in detekt and "active: false" in detekt
    runner.scaffold("psanalyzer", group(tmp_path, "powershell", ("a.ps1",)))
    ps = (tmp_path / "out" / "powershell" / "PSScriptAnalyzerSettings.psd1").read_text(
        encoding="utf-8"
    )
    assert "PSReviewUnusedParameter" in ps
    runner.scaffold("lintr", group(tmp_path, "r", ("a.R",)))
    assert "line_length_linter(140)" in (tmp_path / "out" / "r" / ".lintr").read_text(
        encoding="utf-8"
    )
    runner.scaffold("hlint", group(tmp_path, "haskell", ("A.hs",)))
    assert "Use camelCase" in (tmp_path / "out" / "haskell" / ".hlint.yaml").read_text(
        encoding="utf-8"
    )
    runner.scaffold("luacheck", group(tmp_path, "lua", ("a.lua",)))
    luacheck = (tmp_path / "out" / "lua" / ".luacheckrc").read_text(encoding="utf-8")
    # 111 定义 / 112 改写 / 113 访问非标准全局：全局表形态的固有告警；行宽放宽到 140
    # （生成物头部注释行固定较长，注释不参与 StyLua 折行）
    for fragment in ("unused_args = false", '"111"', '"112"', '"113"', "max_line_length = 140"):
        assert fragment in luacheck, fragment
    runner.scaffold("groovylint", group(tmp_path, "groovy", ("a.groovy",)))
    assert "UnusedMethodParameter" in (
        tmp_path / "out" / "groovy" / ".groovylintrc.json"
    ).read_text(encoding="utf-8")
    runner.scaffold("composer", group(tmp_path, "php", ("a.php",)))
    assert '"name": "hq/artifacts"' in (tmp_path / "out" / "php" / "composer.json").read_text(
        encoding="utf-8"
    )


def test_build_argv(tmp_path: Path, fake: Fake) -> None:
    fake.installed = {"second", "prog"}
    runner = Runner(spawn=fake, which=fake.which, env={"HSL_HQ_TOOLS": "/t"})
    mapping = {"repo": "/r", "dir": "/d", "out": "/o", "tools": "/t", "py": "python", "file": "/f"}
    argv = runner.build_argv(
        Check("c", "lint", ("first|second", "--style={A: b}", "{repo}", "{files}")),
        mapping,
        ["a", "b"],
    )
    assert argv == ["second", "--style={A: b}", "/r", "a", "b"]
    assert runner.build_argv(Check("c", "lint", ("nope", "{file}")), mapping, []) is None
    runner_check = Check("c", "lint", ("first|nope",))
    assert runner.build_argv(runner_check, mapping, []) is None


def test_check_statuses(tmp_path: Path, fake: Fake) -> None:
    scratch = tmp_path / "scratch"
    py = group(tmp_path)
    check = Check("ruff-check", "lint", ("ruff", "check", "{repo}", "{files}"))
    runner = Runner(spawn=fake, which=fake.which)
    assert runner.check(py, check, scratch).status == MISSING
    fake.installed = {"ruff"}
    assert runner.check(py, check, scratch).status == PASS
    argv, cwd, env = fake.calls[-1]
    assert argv[-3:] == [table.REPO.as_posix(), *[f.as_posix() for f in py.files]]
    assert Path(cwd) == py.dir and "HQ_FILE" in env
    fake.script["ruff"] = (2, "boom")
    bad = runner.check(py, check, scratch)
    assert (bad.status, bad.detail) == (FAIL, "boom")
    del fake.script["ruff"]
    listed = Check("gofmt", "format", ("ruff", "-l", "{files}"), fail_on_output=True)
    assert runner.check(py, listed, scratch).status == PASS
    fake.script["ruff"] = (0, "unformatted.py")
    assert runner.check(py, listed, scratch).status == FAIL
    del fake.script["ruff"]
    per_file = Check("ruby-c", "parse", ("ruff", "-c", "{file}"), per_file=True)
    assert runner.check(py, per_file, scratch).status == PASS
    assert [c[0][-1] for c in fake.calls[-2:]] == [f.as_posix() for f in py.files]
    fake.script["ruff"] = (1, "syntax")
    calls_before = len(fake.calls)
    assert runner.check(py, per_file, scratch).status == FAIL
    assert len(fake.calls) == calls_before + 1  # 第一个文件就失败，不再跑第二个
    fake.script.pop("ruff")
    scaffolded = Check("tsc", "compile", ("ruff", "-p", "{dir}/tsconfig.json"), scaffold="tsconfig")
    assert (
        runner.check(group(tmp_path, "typescript", ("a.ts",)), scaffolded, scratch).status == PASS
    )
    assert (tmp_path / "out" / "typescript" / "tsconfig.json").exists()


def test_check_group(tmp_path: Path, fake: Fake) -> None:
    runner = Runner(spawn=fake, which=fake.which)
    results = runner.check_group(group(tmp_path, "ini"), tmp_path / "scratch")
    assert [r.check for r in results] == ["configparser"]
    assert all(r.status == MISSING for r in results)
    with pytest.raises(KeyError):
        runner.check_group(group(tmp_path, "klingon"), tmp_path / "scratch")


def test_check_group_honours_the_check_filter(tmp_path: Path, fake: Fake) -> None:
    """``--check`` 只跑选中的检查（其余不执行、不出现在结果里）。"""
    runner = Runner(spawn=fake, which=fake.which, checks=frozenset({"ruby-c"}))
    results = runner.check_group(group(tmp_path, "ruby", ("a.rb",)), tmp_path / "scratch")
    assert [r.check for r in results] == ["ruby-c"]


def test_same_as_file_compares_stdout_with_the_artifact(tmp_path: Path, fake: Fake) -> None:
    """dfmt 类格式化器：退出码恒 0，stdout 必须与原文一致才算已格式化（行尾不参与）。"""
    art = group(tmp_path, "d", ("a.d",))
    check = Check("dfmt", "format", ("dfmt", "{file}"), per_file=True, same_as_file=True)
    runner = Runner(spawn=fake, which=fake.which)
    fake.installed = {"dfmt"}
    fake.script["dfmt"] = (0, "x\n")  # 与产物内容一致
    assert runner.check(art, check, tmp_path / "scratch").status == PASS
    fake.script["dfmt"] = (0, "x")  # 少了结尾换行：格式化器会规范化文件末尾，仍算一致
    assert runner.check(art, check, tmp_path / "scratch").status == PASS
    fake.script["dfmt"] = (0, "y\n")
    bad = runner.check(art, check, tmp_path / "scratch")
    assert (bad.status, bad.detail) == (FAIL, "dfmt 的输出与原文不一致：a.d 未格式化")
    fake.script["dfmt"] = (1, "error")
    assert runner.check(art, check, tmp_path / "scratch").status == FAIL


def test_container_mode_locates_and_runs_inside_the_box(tmp_path: Path, fake: Fake) -> None:
    """--container：工具定位与检查命令都经 ``docker exec``（工作目录原样带入、root 落盘）。"""
    box = engine.Container("hq", "docker")
    runner = Runner(spawn=fake, which=fake.which, container=box, env={"PATH": "/usr/bin"})
    fake.script["docker"] = (0, "/usr/bin/rubocop\n")
    assert runner.which("rubocop") == "/usr/bin/rubocop"
    argv, _, _ = fake.calls[-1]
    # 镜像默认用户与 runner uid 不一致（crystal / opam），写挂载目录会被拒 —— 一律 -u root
    assert argv[:6] == ["docker", "exec", "-u", "root", "hq", "sh"]
    fake.script["docker"] = (1, "")
    assert runner.which("rubocop") is None
    fake.script["docker"] = (0, "")
    assert runner.which("rubocop") is None

    art = group(tmp_path, "ruby", ("a.rb",))
    check = Check("rubocop", "lint", ("rubocop", "{file}"), per_file=True)
    fake.script["docker"] = (0, "/usr/bin/rubocop\n")  # which 命中；实际运行的 stdout 只作输出
    result = runner.check(art, check, tmp_path / "scratch")
    assert result.status == PASS
    run_argv = [c[0] for c in fake.calls if "-w" in c[0]][-1]
    assert run_argv[:5] == ["docker", "exec", "-u", "root", "-w"]
    assert Path(run_argv[5]) == art.dir
    assert run_argv[6:8] == ["-e", "HQ_FILE"]
    assert run_argv[8] == "hq" and run_argv[9].endswith("rubocop")
    assert run_argv[-1] == art.files[0].as_posix()
    # 容器外的工作目录不参与：docker 客户端在仓库根运行
    assert Path([c[1] for c in fake.calls if "-w" in c[0]][-1]) == table.REPO


def test_scaffolds_perlcritic(tmp_path: Path) -> None:
    runner = Runner()
    runner.scaffold("perlcritic", group(tmp_path, "perl", ("a.pl",)))
    perl = (tmp_path / "out" / "perl" / ".perlcriticrc").read_text(encoding="utf-8")
    assert "severity = 1" in perl and "[-CodeLayout::RequireTidyCode]" in perl


def test_shared_config_files_back_both_emit_and_check() -> None:
    """emit 的自动格式化与矩阵检查必须指向同一份配置（否则「已格式化」与「检查不过」并存）."""
    formatters = parse_formatters(engine.FORMATTERS_TSV.read_text("utf-8"))
    for lang, check_id, path in (
        ("ruby", "rubocop", "toolchain/rubocop.generated.yml"),
        ("swift", "swift-format", "toolchain/swift-format.generated.json"),
    ):
        assert (table.REPO / path).is_file(), path
        check = next(c for c in table.CHECKS[lang] if c.id == check_id)
        shared = f"{{repo}}/{path}"
        # 检查命令不靠脚手架：配置就在仓库里，容器车道同样拿得到
        assert check.scaffold is None
        assert check.argv[0] == formatters[lang].argv[0]
        assert shared in check.argv
        assert formatters[lang].argv[0] == check.argv[0] and shared in formatters[lang].argv


def test_ocamlformat_config_is_seeded_into_the_work_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """ocamlformat 只从 .ocamlformat 读配置：矩阵把它种到工作根，emit 与检查同一口径."""
    work = tmp_path / "work"
    seeded = cli.seed_ocamlformat(work)
    assert seeded == work / ".ocamlformat"
    source = (table.REPO / "toolchain/ocamlformat.generated").read_text(encoding="utf-8")
    assert seeded is not None and seeded.read_text(encoding="utf-8") == source
    # 注释必须是 `#` 行：ocamlformat 的配置解析器按 `=` 切分，`(* … *)` 会被当成选项名。
    # 非注释行只能是 key = value（每行一个设置）
    settings = [
        line.strip()
        for line in source.splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]
    assert settings == ["profile = default", "margin = 100"]
    # emit 与检查都带「不在工程里也读配置」的开关，且都不再传 `--config`（它不是文件参数）
    check = next(c for c in table.CHECKS["ocaml"] if c.id == "ocamlformat")
    formatters = parse_formatters(engine.FORMATTERS_TSV.read_text("utf-8"))
    for argv in (check.argv, formatters["ocaml"].argv):
        assert "--enable-outside-detected-project" in argv
        assert "--config" not in argv
    # 仓库里没有这份口径源时如实返回 None（不凭空造配置）
    monkeypatch.setattr(cli, "REPO", tmp_path)
    assert cli.seed_ocamlformat(tmp_path / "work2") is None


def test_formatter_specs_read_the_shared_table() -> None:
    """容器垫片的程序名来自 formatters.tsv：备选拆开、jar / phar 路径不计、none 行不计."""
    text = (
        "# 注释行\n"
        "\n"
        "ruby\tstdin\trubocop\trubocop\t--autocorrect\t{file}\tpost=ruff\tcheck\n"
        "lua\tinplace\tStyLua\tstylua\t{file}\n"
        "go\tinplace\tgofmt|goimports\tgofmt|goimports\t-w\t{file}\n"
        "java\tinplace\tgoogle-java-format\t{tools}/google-java-format\t{file}\n"
        "vb\tnone\t—\t-\n"
    )
    assert engine.formatter_specs({"ruby"}, text) == [("rubocop", "stdin")]
    assert engine.formatter_specs({"lua", "go"}, text) == [
        ("stylua", "inplace"),
        ("gofmt", "inplace"),
        ("goimports", "inplace"),
    ]
    assert engine.formatter_specs({"java", "vb", "cpp"}, text) == []
    # 真实的表：容器车道用到的语言都要有可转发的程序名
    real = engine.formatter_specs(set(table.LANGS))
    for spec in (
        ("rubocop", "stdin"),
        ("mix", "inplace"),
        ("fourmolu", "inplace"),
        ("ocamlformat", "inplace"),
        ("swift-format", "inplace"),
        ("crystal", "inplace"),
    ):
        assert spec in real


def test_write_shims_forward_calls_into_the_container(tmp_path: Path) -> None:
    shims = tmp_path / "shims"
    (shims).mkdir()
    (shims / "stale").write_text("#!/bin/sh\n", encoding="utf-8")  # 上一轮别的语言留下的
    written = engine.write_shims(
        shims, engine.Container("hq", "podman"), [("rubocop", "stdin"), ("fourmolu", "inplace")]
    )
    assert [p.name for p in written] == ["rubocop", "fourmolu"]
    stdin_mode = (shims / "rubocop").read_text(encoding="utf-8")
    inplace = (shims / "fourmolu").read_text(encoding="utf-8")
    assert stdin_mode.startswith("#!/bin/sh\n")
    # stdin 模式的格式化器靠 -i；工作目录与文件路径在容器内外是同一份（同路径挂载）；
    # -u root：镜像默认用户写不进挂载目录（格式化器要原地改写产物）
    assert 'exec podman exec -i -u root -w "$PWD" hq rubocop "$@"\n' in stdin_mode
    # inplace 模式的工具不读标准输入：调用方若继承了终端，垫片不能跟着等输入
    assert 'exec podman exec -u root -w "$PWD" hq fourmolu "$@" < /dev/null\n' in inplace
    assert "\r" not in stdin_mode and "\r" not in inplace
    assert not (shims / "stale").exists()
    if os.name != "nt":
        assert os.access(shims / "fourmolu", os.X_OK)


def test_python_checks_match_user_template() -> None:
    for expected in ("ruff-check", "ruff-format", "mypy", "pylint", "flake8", "bandit", "pyright"):
        assert expected in PYTHON_IDS
    mypy = next(c for c in table.CHECKS["python"] if c.id == "mypy")
    assert "--strict" in mypy.argv
    formatters = parse_formatters(
        (table.REPO / "toolchain/dhv-ts/src/backends/formatters.tsv").read_text("utf-8")
    )
    assert formatters["python"].tool == "ruff format"
