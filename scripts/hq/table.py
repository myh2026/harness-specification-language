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
        post: 可选的收尾步（表里 ``post=`` 开头的单元格，空白分词）；格式化成功后执行，
            只做与排版口径绑定的机械清理。
    """

    lang: str
    mode: str
    tool: str
    argv: tuple[str, ...]
    post: tuple[str, ...] = ()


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
        lang, mode, tool, *rest = cells
        # argv 与收尾步（post=…）同在一行：按单元格前缀分流（与两个引擎的加载器同规则）
        post = tuple(word for cell in rest if cell.startswith("post=") for word in cell[5:].split())
        argv = tuple(cell for cell in rest if not cell.startswith("post="))
        if mode not in {"inplace", "stdin", "none"} or (mode != "none" and not argv):
            raise ValueError(f"formatters.tsv 第 {lineno} 行无法解析：{line[:80]}")
        if lang in out:
            raise ValueError(f"formatters.tsv 第 {lineno} 行：语言 {lang} 重复")
        out[lang] = Formatter(lang, mode, tool, argv, post)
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
        same_as_file: stdout 必须与 ``{file}`` 的内容一致才算通过（不比较行尾与结尾换行数）——
            给没有「检查模式」的格式化器用（dfmt 不带 ``-i`` 时把格式化后的全文打到 stdout，
            退出码恒为 0）。
    """

    id: str
    kind: str
    argv: tuple[str, ...]
    scaffold: str | None = None
    fail_on_output: bool = False
    per_file: bool = False
    same_as_file: bool = False


def _c(
    check_id: str,
    kind: str,
    cmd: str,
    *,
    scaffold: str | None = None,
    fail_on_output: bool = False,
    per_file: bool = False,
    same_as_file: bool = False,
) -> Check:
    """由「shell 风格命令串」构造一条检查（``shlex`` 切词，含空格的参数加引号）."""
    return Check(
        check_id, kind, tuple(shlex.split(cmd)), scaffold, fail_on_output, per_file, same_as_file
    )


def _t(
    check_id: str,
    kind: str,
    *argv: str,
    scaffold: str | None = None,
    fail_on_output: bool = False,
    per_file: bool = False,
    same_as_file: bool = False,
) -> Check:
    """直接用 argv 元组构造检查（参数含引号 / 空格时用，跳过 shlex 分词）."""
    return Check(check_id, kind, argv, scaffold, fail_on_output, per_file, same_as_file)


def _checks() -> dict[str, tuple[Check, ...]]:
    """逐语言检查表（键 = 后端语言 id，38 个全覆盖）."""
    py_cfg = "--config {repo}/pyproject.toml"
    # ruff：生成物专用基线（继承仓库 pyproject 的最严规则集，只豁免生成物结构性规则）
    ruff_cfg = "--config {repo}/toolchain/ruff.generated.toml"
    return {
        # ---- 用户 Python CI 模板 + MegaLinter python 矩阵 ----
        "python": (
            _c("compileall", "compile", "{py} -m compileall -q -f {dir}"),
            _c("ruff-check", "lint", f"ruff check {ruff_cfg} --force-exclude {{dir}}"),
            _c("ruff-format", "format", f"ruff format --check {ruff_cfg} {{dir}}"),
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
            # 与 formatters.tsv 的 javascript 行同口径（--print-width 100 --single-quote）
            _c("prettier", "format", "prettier --check --print-width 100 --single-quote {files}"),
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
            # unused：产物是「一项一文件」的库片段，导出面由 project{} 决定，未导出函数不是缺陷
            _c(
                "golangci-lint",
                "lint",
                "golangci-lint run --disable unused ./...",
                scaffold="go-mod",
            ),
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
            # Clang Static Analyzer（路径敏感的缺陷分析）：逐文件，输出全部路径诊断。
            # -std=c++23 必须与 compile 检查一致：不给时默认 C++14，std::optional 等会直接报错
            _c(
                "clang-analyze",
                "lint",
                "clang++ --analyze -std=c++23 -Xanalyzer -analyzer-output=text {file}",
                per_file=True,
            ),
            # clang-tidy：编译器诊断 + Clang Static Analyzer + bugprone / cert / performance /
            # portability（缺陷类）。风格族（readability / modernize / cppcoreguidelines 的
            # 风格项）交给 clang-format + cpplint：它们与生成器的排版契约冲突（trailing return
            # type、braces、identifier-length 等）。bugprone-reserved-identifier 排除：
            # `_dhv*` 前缀是 38 个后端统一的运行期助手命名，只在 .cpp 编译单元内可见。
            _c(
                "clang-tidy",
                "lint",
                "clang-tidy --quiet --warnings-as-errors=* "
                "--checks='-*,clang-diagnostic-*,clang-analyzer-*,bugprone-*,"
                "-bugprone-reserved-identifier,cert-*,"
                "-cert-dcl37-c,-cert-dcl51-cpp,performance-*,portability-*' "
                "{file} -- -std=c++23",
                per_file=True,
            ),
            # cpplint：Google 风格（与 clang-format 的 Google 基式同源）。行宽 140 =
            # 镜像围栏里的 HSL 源行上限（与 python 的 pycodestyle.max-line-length 同口径）；
            # legal/copyright 由 REUSE（SPDX）权威校验 —— 生成物是派生文件，版权归宿主工程
            _c(
                "cpplint",
                "lint",
                "cpplint --quiet --linelength=140 --filter=-legal/copyright {files}",
            ),
            _c(
                "cppcheck",
                "lint",
                # 最严：全部检查类（warning/style/performance/portability）+ 不确定结论也报告；
                # unusedFunction 需要整程序视角、与逐文件分析矛盾，单列排除
                "cppcheck --enable=warning,performance,portability --inconclusive --suppress=unusedFunction "
                "--error-exitcode=1 --suppress=missingIncludeSystem --quiet {files}",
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
            # PMD：缺陷类规则类别（errorprone / security / multithreading / performance）。
            # 风格与设计类（bestpractices / codestyle / design）由 checkstyle +
            # google-java-format 负责；其中 NoPackage / TypeNameMismatch 等与「投射路径即
            # 文件名、包名由宿主工程决定」的约定天然冲突。版本钉死（java -cp 的 * 只匹配
            # 目录内文件名，不匹配目录名）
            _c(
                "pmd",
                "lint",
                "java -cp {tools}/pmd/pmd-bin-7.30.0/lib/* net.sourceforge.pmd.cli.PmdCli check "
                "-d {dir} --use-version java-21 "
                "-R category/java/errorprone.xml,category/java/security.xml,"
                "category/java/multithreading.xml,category/java/performance.xml "
                "--fail-on-violation --no-cache --no-progress",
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
            # -Werror：警告即错误（K2 编译器支持）
            _c("kotlinc", "compile", "kotlinc -Werror -d {out} {files}"),
            _c("ktlint", "lint", "java -jar {tools}/lib/ktlint.jar {files}", scaffold="ktlint"),
            # --all-rules：全部可用规则（最严）；生成物专用配置只用 detekt.yml 覆盖两条
            # 与投射形态冲突的规则（镜像行宽 140 / 占位函数参数），其余全开
            _c(
                "detekt",
                "lint",
                "java -jar {tools}/lib/detekt-cli.jar --input {dir} --config {dir}/detekt.yml "
                "--build-upon-default-config --all-rules",
                scaffold="detekt",
            ),
        ),
        "swift": (
            # 口径与 emit 时的自动格式化同一份配置（formatters.tsv 的 swift 行）：
            # 4 空格缩进 + 行宽 100，命名规则关掉（生成物按 HSL 源名直译，与源镜像对应）
            _c(
                "swift-format",
                "format",
                "swift-format lint --configuration {repo}/toolchain/swift-format.generated.json "
                "--strict --recursive {dir}",
            ),
            # -typecheck：完整语义分析（类型检查），不做代码生成 —— 校验包是完整编译，
            # 仅 -parse（语法级）不够严
            _c("swiftc", "compile", "swiftc -typecheck {files}"),
        ),
        "ruby": (
            _c("ruby-c", "parse", "ruby -c {file}", per_file=True),
            # 口径与 emit 时的自动格式化同一份配置（formatters.tsv 的 ruby 行）——
            # NewCops 全开，只豁免对生成物没有意义的约定
            _c(
                "rubocop",
                "lint",
                "rubocop --format simple --config {repo}/toolchain/rubocop.generated.yml {files}",
            ),
        ),
        "php": (
            _c("php-l", "parse", "php -l {file}", per_file=True),
            # php-cs-fixer 在「多路径」时必须给 config；逐文件执行（per_file）不需要，
            # 且生成物目录不是 composer 工程 —— composer.json 由脚手架提供 PHP 版本约束
            _c(
                "php-cs-fixer",
                "format",
                "php {tools}/lib/php-cs-fixer.phar fix --dry-run --diff "
                "--allow-unsupported-php-version=yes {file}",
                scaffold="composer",
                per_file=True,
            ),
        ),
        "lua": (
            _c("luac", "parse", "luac -p {file}", per_file=True),
            _c("stylua", "format", "stylua --check {files}"),
            # 生成物的模块形态是「顶层全局表 + 全局函数」（Lua 没有 export 语法），
            # 桩函数的签名形参按 HSL 源保留 —— 由脚手架 .luacheckrc 关掉对应三条
            # 告警（111 定义非标准全局 / 113 访问未定义变量 / 212 未用形参）
            _c("luacheck", "lint", "luacheck -- {files}", scaffold="luacheck"),
        ),
        "perl": (
            _c("perl-c", "parse", "perl -c {file}", per_file=True),
            # --severity 1：Perl::Critic 全部策略（severity 5 是最松档，只含最严重的策略）；
            # 对生成物无意义的五条约定由脚手架 .perlcriticrc 关闭
            _c(
                "perlcritic",
                "lint",
                "perlcritic --severity 1 {files}",
                scaffold="perlcritic",
            ),
        ),
        "bash": (
            _c("bash-n", "parse", "bash -n {file}", per_file=True),
            _c("shfmt", "format", "shfmt -d -i 4 -ci -sr {files}"),
            # --severity=style：连风格类也报（默认 warning）；--enable=all 含可选检查
            _c("shellcheck", "lint", "shellcheck --severity=style --enable=all {files}"),
        ),
        "powershell": (
            _c("parser", "parse", f"{_PWSH} '{_PWSH_PARSE}'", per_file=True),
            # 三档严重度全报（默认只有 Error / Warning）；-EnableExit 有发现即非零退出。
            # 生成物专用设置：contract 桩函数的参数按签名保留、函数体是未实现标记 ——
            # PSReviewUnusedParameter 对占位形态没有意义（其余规则全开）
            _c(
                "invoke-scriptanalyzer",
                "lint",
                f"{_PWSH} 'Import-Module PSScriptAnalyzer; Invoke-ScriptAnalyzer -Path' "
                "{dir} -Settings {dir}/PSScriptAnalyzerSettings.psd1 "
                "-ExcludeRule PSReviewUnusedParameter -EnableExit "
                "-Severity Error,Warning,Information",
                scaffold="psanalyzer",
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
                'quit(save = "no", status = length(l) > 0)\' {dir}',
                scaffold="lintr",
            ),
        ),
        "julia": (
            _c(
                "meta-parseall",
                "parse",
                "julia -e 'foreach(f -> Meta.parseall(read(f, String)), ARGS)' {files}",
            ),
            # 编译级：include 进沙盒模块（宏展开 / lowering / 顶层求值错误都会暴露；
            # Meta.parseall 只是语法级）
            _c(
                "julia-include",
                "compile",
                "julia -e 'module DhvCheck; foreach(include, ARGS); end' {files}",
            ),
        ),
        "scala": (
            _c(
                "scalafmt",
                "format",
                "scalafmt --test --config {repo}/toolchain/scalafmt.conf {files}",
            ),
            # Scala 3（scalafmt 配置的 dialect 是 scala3；顶层 def 仅 Scala 3 合法）。
            # 用 scala-cli 驱动官方 Scala 3 编译器：独立 scala3 Windows 发行包在当前
            # 网络下无法下载，而 scala-cli 已在工具链里且能解析到编译器的 Maven 构件
            _c(
                "scalac",
                "compile",
                "scala-cli compile --scala 3.3.7 --server=false {files}",
            ),
        ),
        "dart": (
            _c("dart-format", "format", "dart format --output=none --set-exit-if-changed {dir}"),
            # info / warning 也致败（默认只 error 致败）；严格分析选项由 dart-options 脚手架提供
            _c(
                "dart-analyze",
                "lint",
                "dart analyze --fatal-infos --fatal-warnings {dir}",
                scaffold="dart-options",
            ),
        ),
        "groovy": (
            # --noserver：默认的常驻 CodeNarc 服务会继承 cwd（= 产物分组目录）并一直活着，
            # Windows 上该目录随后无法删除（下一轮 emit 的 rmtree 直接 WinError 32）。
            # 每次现起 JVM 慢一点，换来可重复的结论
            _c(
                "npm-groovy-lint",
                "lint",
                "npm-groovy-lint --no-insight --noserver {files}",
                scaffold="groovylint",
            ),
            # 编译级（校验包用 groovy 实际加载运行；静态矩阵取编译这一层）
            _c("groovyc", "compile", "groovyc -d {out} {files}"),
        ),
        "elixir": (
            _c(
                "code-string-to-quoted",
                "parse",
                "elixir -e 'System.argv() |> "
                "Enum.each(&Code.string_to_quoted!(File.read!(&1), file: &1))' {files}",
            ),
            _c("mix-format", "format", "mix format --check-formatted {files}"),
            # 编译级 + 警告即错误
            _c("elixirc", "compile", "elixirc --warnings-as-errors {files}"),
        ),
        "erlang": (
            # -Werror：警告即错误
            _c("erlc", "compile", "erlc -Werror -o {out} {files}"),
            _c("erlfmt", "format", "erlfmt -c {files}"),
        ),
        "haskell": (
            _c("fourmolu", "format", "fourmolu --mode check {files}"),
            _c("hlint", "lint", "hlint {files}", scaffold="hlint"),
            # -Wall + 警告即错误（校验包的 runghc / 表的原 -fno-code 都没开）
            _c("ghc", "compile", "ghc -fno-code -Wall -Werror {files}"),
        ),
        "ocaml": (
            # 口径与 emit 时的自动格式化同一份 .ocamlformat（矩阵把
            # toolchain/ocamlformat.generated 复制到工作根，ocamlformat 向上查找命中）；
            # --enable-outside-detected-project：产物目录不在 ocaml 工程里也读配置
            _c(
                "ocamlformat",
                "format",
                "ocamlformat --enable-outside-detected-project --check {files}",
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
            # 语义级：完整类型检查 / 语义分析并产出目标文件（校验包是 zig test 完整编译；
            # ast-check 只有 AST）。根文件各异 → 逐文件
            _c(
                "zig-build-obj",
                "compile",
                "zig build-obj {file} -femit-bin={out}/zig-obj.o",
                per_file=True,
            ),
        ),
        "nim": (
            _c(
                "nim-check",
                "compile",
                # --styleCheck:error：违反 Nim 官方命名风格即错误（Nim 2.x 无「全部警告转错误」开关，
                # 逐类 --warningAsError:X:on 只对具体警告有效；未使用 import 由格式化器/审查兜底）
                "nim check --hints:off --styleCheck:error {file}",
                per_file=True,
            ),
        ),
        "crystal": (
            _c("crystal-format", "format", "crystal tool format --check {files}"),
            _c("crystal-build", "compile", "crystal build --no-codegen {file}", per_file=True),
        ),
        "d": (
            # dfmt 没有 --check（0.15.2 实测）：不带 -i 时把格式化后的全文打到 stdout，
            # 退出码恒 0 —— 与原文比对才是有效的检查
            _c("dfmt", "format", "dfmt {file}", per_file=True, same_as_file=True),
            _c("dmd", "compile", "dmd -o- -w -I{dir} {file}", per_file=True),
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
            # --strict：warning 也判失败（默认只 error 失败）。产物是 YAML 片段（无 ---）
            # 且长行常见：document-start 关闭、行宽 120（与仓库 .yamllint.yml 同口径）；
            # 不读产物目录的配置，直接内联 -d 数据
            _c(
                "yamllint",
                "lint",
                'yamllint --strict -d "{extends: default, rules: {document-start: disable, '
                'line-length: {max: 120}}}" {files}',
            ),
            _c("prettier", "format", "prettier --check {files}"),
        ),
        "markdown": (
            # 规则口径 = 仓库自己的 .markdownlint.yaml（与「生成物套件与仓库同源」一致）：
            # 静态资源是逐字保留的作者内容（如 dsh 的 AGENTS.md 智能体提示词），
            # 默认规则会把 `<relative path>` 这类占位符判成行内 HTML（MD033）、
            # 把长提示行判成 MD013 —— 这些在 .markdownlint.yaml 里已有明确豁免理由
            _c(
                "markdownlint",
                "lint",
                "markdownlint-cli2 --config {repo}/.markdownlint.yaml {files}",
            ),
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
            _c("taplo-lint", "lint", "taplo lint {files}"),
        ),
        "ini": (_t("configparser", "parse", "{py}", "-c", _INI_LOAD, "{files}"),),
        "xml": (
            _t("elementtree", "parse", "{py}", "-c", _XML_PARSE, "{files}"),
            _c(
                "prettier",
                "format",
                # 插件按目录导入（与 formatters.tsv 同口径）：dist/index.js 不是该包的导出入口
                "prettier --plugin={repo}/toolchain/node_modules/@prettier/plugin-xml/src/plugin.js "
                "--check {files}",
            ),
        ),
    }


CHECKS: dict[str, tuple[Check, ...]] = _checks()
KINDS: dict[str, dict[str, str]] = {
    lang: {check.id: check.kind for check in checks} for lang, checks in CHECKS.items()
}
