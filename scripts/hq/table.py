# SPDX-FileCopyrightText: 2026 HSL/DHV contributors
# SPDX-License-Identifier: MIT
"""38 语言生成物矩阵的检查表（纯数据 + 解析，不执行任何工具）.

两类事实源都是现成工具，不自写等价物：

- 官方格式化器：``toolchain/dhv-ts/src/backends/formatters.tsv`` —— 两个引擎的 emit
  共用的同一张表，这里用同一套解析规则读出来。
- 逐语言编译 / 解析 / lint 检查：口径取自用户校验包 ``full-suite/languages/<lang>/run.sh``
  （官方编译器严格编译）与 MegaLinter 描述符的默认 linter。
"""

from __future__ import annotations

import shlex
from dataclasses import dataclass
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
FORMATTERS_TSV = REPO / "toolchain" / "dhv-ts" / "src" / "backends" / "formatters.tsv"
LANGS: tuple[str, ...] = (
    "python",
    "typescript",
    "javascript",
    "rust",
    "go",
    "cpp",
    "java",
    "csharp",
    "kotlin",
    "swift",
    "ruby",
    "php",
    "lua",
    "perl",
    "bash",
    "powershell",
    "r",
    "julia",
    "scala",
    "dart",
    "groovy",
    "elixir",
    "erlang",
    "haskell",
    "ocaml",
    "fsharp",
    "zig",
    "nim",
    "crystal",
    "d",
    "vb",
    "objectivec",
    "yaml",
    "markdown",
    "json",
    "toml",
    "ini",
    "xml",
)
CLANG_STYLE = "{BasedOnStyle: Google, ReflowComments: false}"
# 路径经环境变量 HQ_FILE 传入 PowerShell（不拼进命令文本，避免引号 / 空格问题）.
_PWSH = "pwsh|powershell -NoProfile -NonInteractive -Command"
_PWSH_PARSE = (
    "$e = $null; [void][System.Management.Automation.Language.Parser]::ParseFile("
    "$env:HQ_FILE, [ref]$null, [ref]$e); "
    "if ($e.Count) { $e | ForEach-Object { $_.Message }; exit 1 }"
)
_YAML_LOAD = "import sys, yaml; [yaml.safe_load(open(f, encoding='utf-8')) for f in sys.argv[1:]]"
_TOML_LOAD = "import sys, tomllib; [tomllib.load(open(f, 'rb')) for f in sys.argv[1:]]"
_INI_LOAD = (
    "import sys, configparser; c = configparser.ConfigParser(); "
    "c.read(sys.argv[1:], encoding='utf-8')"
)
_XML_PARSE = "import sys, xml.etree.ElementTree as ET; [ET.parse(f) for f in sys.argv[1:]]"


@dataclass(frozen=True)
class Formatter:
    """``formatters.tsv`` 的一行：某个后端语言的官方格式化器.

    Attributes:
        lang: 后端语言 id。
        mode: ``inplace``（原地改写）/ ``stdin``（标准输入喂入、标准输出回写）/ ``none``。
        tool: 展示名。
        argv: 命令模板，含 ``{file}`` / ``{tools}`` 占位符。
    """

    lang: str
    mode: str
    tool: str
    argv: tuple[str, ...]


def parse_formatters(text: str) -> dict[str, Formatter]:
    """解析 ``formatters.tsv``（与两个引擎同规则：注释 / 空行跳过，制表符分列，空列剔除）.

    Args:
        text: 文件全文。

    Returns:
        语言 id 到格式化器的映射（保持文件顺序）。

    Raises:
        ValueError: 行无法解析，或同一语言出现多行。
    """
    out: dict[str, Formatter] = {}
    for lineno, raw in enumerate(text.split("\n"), start=1):
        line = raw.rstrip("\r")
        if not line.strip() or line.startswith("#"):
            continue
        cells = [c.strip() for c in line.split("\t") if c.strip()]
        lang, mode, tool, *argv = cells
        if mode not in {"inplace", "stdin", "none"} or (mode != "none" and not argv):
            raise ValueError(f"formatters.tsv 第 {lineno} 行无法解析：{line[:80]}")
        if lang in out:
            raise ValueError(f"formatters.tsv 第 {lineno} 行：语言 {lang} 重复")
        out[lang] = Formatter(lang, mode, tool, tuple(argv))
    return out


@dataclass(frozen=True)
class Check:
    """一条检查：对「同一语言、同一目录」的一组产物执行一次.

    Attributes:
        id: 检查名（报告与基线的键）。
        kind: ``format`` / ``compile`` / ``lint`` / ``parse``。
        argv: 命令模板（已按 shell 规则切词）。占位符 ``{repo}`` ``{dir}`` ``{out}``
            ``{tools}`` ``{file}`` 逐项替换；``{files}`` 独占一项时展开为该组全部产物路径。
            程序名可用 ``a|b`` 写备选（按顺序取 PATH 上第一个存在的）。
        scaffold: 执行前要在该目录生成的工程脚手架名；``None`` = 不需要。
        fail_on_output: 工具退出码恒为 0、以 stdout 非空表示未通过（如 ``gofmt -l``）。
        per_file: 命令只接受单个输入文件，逐文件各执行一次（此时模板用 ``{file}``）。
    """

    id: str
    kind: str
    argv: tuple[str, ...]
    scaffold: str | None = None
    fail_on_output: bool = False
    per_file: bool = False


def _c(
    check_id: str,
    kind: str,
    cmd: str,
    *,
    scaffold: str | None = None,
    fail_on_output: bool = False,
    per_file: bool = False,
) -> Check:
    """由「shell 风格命令串」构造一条检查（``shlex`` 切词，含空格的参数加引号）."""
    return Check(check_id, kind, tuple(shlex.split(cmd)), scaffold, fail_on_output, per_file)


def _t(
    check_id: str,
    kind: str,
    *argv: str,
    scaffold: str | None = None,
    fail_on_output: bool = False,
    per_file: bool = False,
) -> Check:
    """直接用 argv 元组构造检查（参数含引号 / 空格时用，跳过 shlex 分词）."""
    return Check(check_id, kind, argv, scaffold, fail_on_output, per_file)


def _checks() -> dict[str, tuple[Check, ...]]:
    """逐语言检查表（键 = 后端语言 id，38 个全覆盖）."""
    py_cfg = "--config {repo}/pyproject.toml"
    return {
        # ---- 用户 Python CI 模板 + MegaLinter python 矩阵 ----
        "python": (
            _c("compileall", "compile", "{py} -m compileall -q -f {dir}"),
            _c("ruff-check", "lint", f"ruff check {py_cfg} --force-exclude {{dir}}"),
            _c("ruff-format", "format", f"ruff format --check {py_cfg} {{dir}}"),
            _c("mypy", "lint", "mypy --strict --config-file {repo}/pyproject.toml ."),
            _c("black", "format", f"black --check {py_cfg} {{dir}}"),
            _c("isort", "format", "isort --check-only --settings-path {repo}/pyproject.toml {dir}"),
            _c("flake8", "lint", "flake8 --config {repo}/.flake8 {dir}"),
            _c("pylint", "lint", "pylint --rcfile={repo}/pyproject.toml {files}"),
            _c("bandit", "lint", "bandit -q -c {repo}/pyproject.toml -r {dir}"),
            _c(
                "pyright", "lint", "pyright -p {dir}/pyrightconfig.json {files}", scaffold="pyright"
            ),
        ),
        "typescript": (
            _c("tsc", "compile", "tsc --noEmit -p {dir}/tsconfig.json", scaffold="tsconfig"),
            _c(
                "eslint",
                "lint",
                "eslint --config {repo}/toolchain/eslint.generated.config.mjs {files}",
            ),
            _c("prettier", "format", "prettier --check --print-width 100 --single-quote {files}"),
        ),
        "javascript": (
            _c("node-check", "parse", "node --check {file}", per_file=True),
            _c(
                "eslint",
                "lint",
                "eslint --config {repo}/toolchain/eslint.generated.config.mjs {files}",
            ),
            _c("prettier", "format", "prettier --check {files}"),
        ),
        "rust": (
            _c(
                "cargo-fmt",
                "format",
                "cargo fmt --manifest-path {dir}/Cargo.toml --check",
                scaffold="cargo-lib",
            ),
            _c(
                "cargo-clippy",
                "lint",
                "cargo clippy --manifest-path {dir}/Cargo.toml --all-targets --offline "
                "-- -D warnings",
                scaffold="cargo-lib",
            ),
            _c(
                "cargo-build",
                "compile",
                "cargo build --manifest-path {dir}/Cargo.toml --offline",
                scaffold="cargo-lib",
            ),
        ),
        "go": (
            _c("gofmt", "format", "gofmt -l {files}", scaffold="go-mod", fail_on_output=True),
            _c("go-vet", "lint", "go vet ./...", scaffold="go-mod"),
            _c("go-build", "compile", "go build ./...", scaffold="go-mod"),
            _c("golangci-lint", "lint", "golangci-lint run ./...", scaffold="go-mod"),
        ),
        "cpp": (
            _c(
                "clang-format",
                "format",
                f'clang-format --dry-run --Werror --style="{CLANG_STYLE}" {{files}}',
            ),
            _c(
                "compile",
                "compile",
                "clang++|g++ -std=c++23 -Wall -Wextra -Werror -fsyntax-only {files}",
            ),
            _c("cpplint", "lint", "cpplint --quiet {files}"),
            _c(
                "cppcheck",
                "lint",
                "cppcheck --enable=warning --error-exitcode=1 --suppress=missingIncludeSystem "
                "--quiet {files}",
            ),
        ),
        "java": (
            _c(
                "google-java-format",
                "format",
                "java -jar {tools}/lib/google-java-format.jar "
                "--dry-run --set-exit-if-changed {files}",
            ),
            _c("javac", "compile", "javac -Xlint:all -Werror -d {out} {files}"),
            _c(
                "checkstyle",
                "lint",
                "java -jar {tools}/lib/checkstyle.jar -c {tools}/checkstyle.xml {files}",
            ),
        ),
        "csharp": (
            _c("csharpier", "format", "csharpier check {files}"),
            _c(
                "dotnet-build",
                "compile",
                "dotnet build {dir}/hq_artifacts.csproj --nologo -warnaserror",
                scaffold="csproj",
            ),
        ),
        "kotlin": (
            _c("kotlinc", "compile", "kotlinc -d {out} {files}"),
            _c("ktlint", "lint", "java -jar {tools}/lib/ktlint.jar {files}"),
            _c(
                "detekt",
                "lint",
                "java -jar {tools}/lib/detekt-cli.jar --input {dir} --build-upon-default-config",
            ),
        ),
        "swift": (
            _c("swift-format", "format", "swift-format lint --strict --recursive {dir}"),
            _c("swiftc", "parse", "swiftc -parse {files}"),
        ),
        "ruby": (
            _c("ruby-c", "parse", "ruby -c {file}", per_file=True),
            _c("rubocop", "lint", "rubocop --format simple {files}"),
        ),
        "php": (
            _c("php-l", "parse", "php -l {file}", per_file=True),
            _c(
                "php-cs-fixer",
                "format",
                "php {tools}/lib/php-cs-fixer.phar fix --dry-run --diff {files}",
            ),
        ),
        "lua": (
            _c("luac", "parse", "luac -p {file}", per_file=True),
            _c("stylua", "format", "stylua --check {files}"),
            _c("luacheck", "lint", "luacheck -- {files}"),
        ),
        "perl": (
            _c("perl-c", "parse", "perl -c {file}", per_file=True),
            _c("perlcritic", "lint", "perlcritic {files}"),
        ),
        "bash": (
            _c("bash-n", "parse", "bash -n {file}", per_file=True),
            _c("shfmt", "format", "shfmt -d -i 4 -ci -sr {files}"),
            _c("shellcheck", "lint", "shellcheck -S warning {files}"),
        ),
        "powershell": (
            _c("parser", "parse", f"{_PWSH} '{_PWSH_PARSE}'", per_file=True),
            _c(
                "invoke-scriptanalyzer",
                "lint",
                f"{_PWSH} 'Import-Module PSScriptAnalyzer; Invoke-ScriptAnalyzer -Path' "
                "{dir} -EnableExit",
            ),
        ),
        "r": (
            _c(
                "parse", "parse", "Rscript -e 'invisible(lapply(commandArgs(TRUE), parse))' {files}"
            ),
            _c(
                "lintr",
                "lint",
                "Rscript -e 'library(lintr); l <- lint_dir(commandArgs(TRUE)[1]); print(l); "
                'quit(save = "none", status = length(l) > 0)\' {dir}',
            ),
        ),
        "julia": (
            _c(
                "meta-parseall",
                "parse",
                "julia -e 'foreach(f -> Meta.parseall(read(f, String)), ARGS)' {files}",
            ),
        ),
        "scala": (
            _c(
                "scalafmt",
                "format",
                "scalafmt --test --config {repo}/toolchain/scalafmt.conf {files}",
            ),
            _c("scalac", "compile", "scalac -d {out} {files}"),
        ),
        "dart": (
            _c("dart-format", "format", "dart format --output=none --set-exit-if-changed {dir}"),
            _c("dart-analyze", "lint", "dart analyze {dir}"),
        ),
        "groovy": (_c("npm-groovy-lint", "lint", "npm-groovy-lint --no-insight {files}"),),
        "elixir": (
            _c(
                "code-string-to-quoted",
                "parse",
                "elixir -e 'System.argv() |> "
                "Enum.each(&Code.string_to_quoted!(File.read!(&1), file: &1))' {files}",
            ),
            _c("mix-format", "format", "mix format --check-formatted {files}"),
        ),
        "erlang": (
            _c("erlc", "compile", "erlc -o {out} {files}"),
            _c("erlfmt", "format", "erlfmt -c {files}"),
        ),
        "haskell": (
            _c("fourmolu", "format", "fourmolu --mode check {files}"),
            _c("hlint", "lint", "hlint {files}"),
            _c("ghc", "compile", "ghc -fno-code {files}"),
        ),
        "ocaml": (
            _c(
                "ocamlformat", "format", "ocamlformat --config {tools}/.ocamlformat --check {files}"
            ),
            _c("ocamlc", "compile", "ocamlc -c -I {dir} {files}"),
        ),
        "fsharp": (
            _c("fantomas", "format", "fantomas --check {files}"),
            _c(
                "dotnet-build",
                "compile",
                "dotnet build {dir}/hq_artifacts.fsproj --nologo -warnaserror",
                scaffold="fsproj",
            ),
        ),
        "zig": (
            _c("zig-fmt", "format", "zig fmt --check {files}"),
            _c("zig-ast-check", "parse", "zig ast-check {file}", per_file=True),
        ),
        "nim": (
            _c(
                "nim-check",
                "compile",
                "nim check --hints:off --warningsAsErrors:on {file}",
                per_file=True,
            ),
        ),
        "crystal": (
            _c("crystal-format", "format", "crystal tool format --check {files}"),
            _c("crystal-build", "compile", "crystal build --no-codegen {file}", per_file=True),
        ),
        "d": (
            _c("dfmt", "format", "dfmt --check {files}"),
            _c("dmd", "compile", "dmd -o- -w -I {dir} {file}", per_file=True),
        ),
        "vb": (
            _c(
                "dotnet-format",
                "format",
                "dotnet format whitespace {dir}/hq_artifacts.vbproj "
                "--verify-no-changes --no-restore",
                scaffold="vbproj",
            ),
            _c(
                "dotnet-build",
                "compile",
                "dotnet build {dir}/hq_artifacts.vbproj --nologo -warnaserror",
                scaffold="vbproj",
            ),
        ),
        "objectivec": (
            _c(
                "clang-format",
                "format",
                f'clang-format --dry-run --Werror --style="{CLANG_STYLE}" {{files}}',
            ),
            _c("compile", "compile", "clang -Wall -Werror -fsyntax-only {file}", per_file=True),
        ),
        # ---- 6 种静态格式 ----
        "yaml": (
            _t("pyyaml", "parse", "{py}", "-c", _YAML_LOAD, "{files}"),
            _c("yamllint", "lint", "yamllint -d relaxed {files}"),
            _c("prettier", "format", "prettier --check {files}"),
        ),
        "markdown": (
            _c("markdownlint", "lint", "markdownlint-cli2 {files}"),
            _c(
                "prettier",
                "format",
                "prettier --check --prose-wrap preserve --embedded-language-formatting off {files}",
            ),
        ),
        "json": (
            _c("json-tool", "parse", "{py} -m json.tool {file}", per_file=True),
            _c("prettier", "format", "prettier --check {files}"),
        ),
        "toml": (
            _t("tomllib", "parse", "{py}", "-c", _TOML_LOAD, "{files}"),
            _c("taplo", "format", "taplo fmt --check {files}"),
        ),
        "ini": (_t("configparser", "parse", "{py}", "-c", _INI_LOAD, "{files}"),),
        "xml": (
            _t("elementtree", "parse", "{py}", "-c", _XML_PARSE, "{files}"),
            _c(
                "prettier",
                "format",
                "prettier --plugin={repo}/toolchain/node_modules/@prettier/plugin-xml/dist/index.js "
                "--check {files}",
            ),
        ),
    }


CHECKS: dict[str, tuple[Check, ...]] = _checks()
KINDS: dict[str, dict[str, str]] = {
    lang: {check.id: check.kind for check in checks} for lang, checks in CHECKS.items()
}
