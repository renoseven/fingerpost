<div align="center">

<img src="../assets/fingerpost.svg" width="88" height="88" alt="">

# fingerpost

让编程助手按章节读写 Markdown 文档，不用每次都读完整篇。

[![Crates.io](https://img.shields.io/crates/v/fingerpost.svg)](https://crates.io/crates/fingerpost) [![Docs.rs](https://docs.rs/fingerpost/badge.svg)](https://docs.rs/fingerpost) [![Rust 1.89+](https://img.shields.io/badge/rustc-1.89%2B-orange.svg?logo=rust)](#安装) [![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#许可证)

[English](../../README.md) · **简体中文**

[安装](#安装) · [CLI](#cli-接入) · [MCP](#mcp-接入) · [示例](#命令行示例) · [实测结果](#实测结果) · [文档](#文档)

</div>

知道标题，可以直接读那一节。记不清标题，也可以搜正文里的关键词。

读取一节时，fingerpost 会同时给出**章节指纹**。编辑时带上指纹，就能在写入前核对这一节有没有变。

- 如果只是在前面加了几行，原指纹仍然能用，不必重读。
- 如果这一节的内容变了，哪怕要替换的那句话还在，fingerpost 也会拒绝写入。

## 安装

用 Cargo 安装需要 64 位系统和 Rust 1.89 或更高版本。也可以选用预编译包，无需安装 Rust。

要从源码安装，在仓库根目录运行：

```sh
cargo install --locked --path .
```

也可以直接从 crates.io 安装：

```sh
cargo install fingerpost
```

这两条命令默认都会安装 `fingerpost` 和 `fingerpost-mcp`。安装后，运行 `fingerpost --version` 查看版本号。

<details>
<summary>只安装 CLI 或 MCP 服务</summary>

在安装命令末尾加上以下选项之一：

- 只装 CLI：`--no-default-features --features cli`
- 只装 MCP 服务：`--no-default-features --features mcp`

</details>

<details>
<summary>安装预编译包 · Linux、macOS、Windows · 无需 Rust</summary>

在 [Releases](https://github.com/renoseven/fingerpost/releases) 里找到要安装的版本。如果该版本有预编译包，按下表选择对应系统的文件。文件名以 `fingerpost-<版本>-<目标>` 开头。下载后，检查文件的 SHA-256 校验值是否与 `SHA256SUMS` 中的一致。

| 系统 | 目标 | 安装包 |
|---|---|---|
| Linux x86-64 | `x86_64-unknown-linux-gnu` | `.deb` |
| Linux ARM64 | `aarch64-unknown-linux-gnu` | `.deb` |
| macOS Apple 芯片 | `aarch64-apple-darwin` | `.pkg` |
| Windows x86-64 | `x86_64-pc-windows-msvc` | `.msi` |

- **Debian 12+ 或 Ubuntu 22.04+：** `sudo apt install ./<文件>`
- **macOS：** `sudo installer -pkg <文件> -target /`
- **Windows：** 双击 `.msi` 文件。

Windows 安装程序不需要管理员权限，会自动将可执行文件所在的目录加入 `PATH`。macOS 和 Windows 的安装包都没有签名，双击打开时系统可能会发出警告。

如果不想运行安装程序，可以下载同一目标的 `.zip` 文件，解压后将可执行文件所在的目录加入 `PATH`。其他基于 glibc 的 Linux 发行版也可以用这种方式安装。

重新打开终端并运行 `fingerpost --version`。

</details>

## 接入编程助手

如果助手能运行 shell 命令，可以用 [CLI](#cli-接入)。要让助手直接调用文档工具，可以用 [MCP](#mcp-接入)。两种方式选一种即可。

### CLI 接入

**1. 检查安装位置。** 在助手执行命令的环境里运行 `fingerpost --version`。如果助手在容器里或远程主机上运行，就要在那里安装 `fingerpost`，并将可执行文件所在的目录加入 `PATH`。CLI 不需要启动服务。

**2. 添加使用说明。** 如果助手会读取 `AGENTS.md`，在项目根目录运行一次：

```sh
fingerpost prompt >> AGENTS.md
```

`>>` 会把 `fingerpost prompt` 生成的说明追加到文件末尾，不会覆盖原有内容。如果文件里已有 `## fingerpost` 这一节，直接用新说明替换这一节，不要重复追加。

- Claude Code：将文件名换成 `CLAUDE.md`。
- Agent Skills：将 `fingerpost prompt --skill` 的输出保存到技能目录下的 `fingerpost/SKILL.md`。

**3. 让助手试读一节。** 新开一个会话，给出文档路径和章节标题。例如，在本仓库里可以这样问：

> 只读 `tests/fixtures/handbook.md` 里的“常用单行命令”一节。手册用哪条命令统计最常见的错误码？

助手回答后，查看命令记录，确认它运行了 `fingerpost read`。

### MCP 接入

由客户端启动 `fingerpost-mcp`，两者通过标准输入和标准输出通信。如果客户端找不到命令，把配置中的 `fingerpost-mcp` 换成可执行文件的绝对路径。

<details>
<summary><strong>Cursor、Claude Code、Gemini CLI</strong> · JSON 配置</summary>

按客户端选择配置文件：

- Cursor：`.cursor/mcp.json`
- Claude Code：`.mcp.json`
- Gemini CLI：`~/.gemini/settings.json`

将以下配置写入文件。如果已有 `mcpServers`，只在其中添加 `fingerpost` 这一项：

```json
{
  "mcpServers": {
    "fingerpost": { "command": "fingerpost-mcp" }
  }
}
```

</details>

<details>
<summary><strong>Codex</strong> · <code>~/.codex/config.toml</code></summary>

```toml
[mcp_servers.fingerpost]
command = "fingerpost-mcp"
```

</details>

<details>
<summary><strong>Codex、Claude Code</strong> · 用命令注册</summary>

运行客户端对应的命令：

```sh
# Codex
codex mcp add fingerpost -- fingerpost-mcp
# Claude Code
claude mcp add --transport stdio --scope user fingerpost -- fingerpost-mcp
```

</details>

连接后，检查客户端的工具列表里有没有 `doc_read`、`doc_find` 和 `doc_edit`。这三个工具都需要文件的绝对路径。`doc_edit` 会修改本地文件，请在客户端里按需设置写入权限。

## 命令行示例

[手册](../../tests/fixtures/handbook.md)里有一条命令，用来列出日志中最常见的 10 个错误码。我们把它改成只列前 5 个，并一起改掉手册里的说明。

在仓库根目录打开 Bash，依次运行下面的命令。所有修改都在临时副本上进行，不会改动原文件。

### 在 361 行的手册中定位一条命令

先搜“错误码”。加上 `-n`，就能同时看到匹配的原文、行号和所在章节：

```sh
fingerpost find -n tests/fixtures/handbook.md 错误码
```

```text
@pattern hits=1 错误码 match=inline
@section 263-280 ## 常用单行命令
265: - 统计日志里出现频率最高的前十个错误码，可以把筛选、排序和计数串成一行：`sort errors.log | uniq -c | sort -rn | head -n 10`。
```

给 `find` 加上 `--whole`，还能看到整节内容和章节指纹。如果知道标题，可以直接用 `read`。

### 核对移位的章节

用标题中的“单行命令”读出这一节，把 `fp=` 开头的指纹保存到变量 `section`。再复制一份手册，在副本开头插入两行，用原指纹核对这一节：

```sh
file=tests/fixtures/handbook.md
fingerpost read "$file" 单行命令
section='fp=FigureZuluMacroPhoneUnionCopChangesSpecEnergyApisShipLong'

demo=$(mktemp -d) && copy="$demo/handbook.md" &&
{ printf '> 新版手册\n\n'; cat "$file"; } > "$copy"
fingerpost read -b "$copy" "$section"
```

这一节的起始行从第 263 行变成了第 265 行。内容没变，`read -b` 只返回一行：

```text
@section 265-282 state=moved ## 常用单行命令
```

### 同时修改说明和命令

用同一个指纹，把说明里的“前十个”和命令里的 `head -n 10` 一起改掉。`edit` 写入前会核对指纹，不必先单独运行 `read -b`：

```sh
fingerpost edit "$copy" \
  --section "$section" --old '前十个错误码' --new '前五个错误码' \
  --section "$section" --old 'head -n 10' --new 'head -n 5'
```

这两处都在第 267 行。只要有一处原文对不上，两处都不会改。

### 尝试使用过期指纹

再试着把同一节里的 `errors.log` 改成 `api-errors.log`，这次仍用修改前的指纹：

```sh
fingerpost edit "$copy" --section "$section" --old 'errors.log' --new 'api-errors.log'
```

`errors.log` 还在，但同一节里的“前十个”已经改成了“前五个”，旧指纹不再匹配。`edit` 拒绝写入，返回 `state=changed` 和这一节的最新内容，退出码为 `1`。确认仍要改文件名后，再用新指纹重试。

## 实测结果

在 Cursor 的[对照实验](research.md)中，6 个模型做了相同的 12 项文档任务。与只用 Cursor 自带工具相比，接入 fingerpost 后，完成这些任务所需的工具轮次和 token 总量都有所减少。

| 接入方式 | 工具轮次 | token 总量 |
|---|---:|---:|
| [CLI + `AGENTS.md`](#cli-接入) | **减少 18.6%** | **减少 12.7%** |
| [MCP](#mcp-接入) | **减少 17.0%** | **减少 11.9%** |

每组都有 372 个用户回合，三组都通过了全部文件检查。仅凭这次实验，还不能判断 CLI 和 MCP 哪种接入方式更好。

## 适用范围

- **文件：** 每次处理一个已有文件，不建跨文件索引。Markdown 文档可以按章节读写，纯文本可以按行读取、按内容查找和替换。
- **查找和替换：** 查找时可以用普通文本或正则表达式。替换时要给出完全匹配的原文。
- **其他格式：** 处理代码和配置文件请用专用工具。PDF 和 DOCX 要先转成文本。
- **输出限制：** CLI 默认不限制输出大小。要设置上限，在子命令后加 `--limit`，例如 `fingerpost read --limit 4096 README.md`。MCP 默认上限为 32 KiB，启动服务时可用 `--limit` 调整。两者都可以用环境变量 `FINGERPOST_LIMIT` 设置上限。

## 文档

| 文档 | 内容 |
|---|---|
| [命令行与 MCP 规格](specification.md) | 参数、输出、退出码和错误恢复 |
| [设计](design.md) | 如何按章节定位，减少重读和误改 |
| [指纹算法](fingerprint.md) | 如何找回移动后的章节、确定改动范围 |
| [架构与实现](architecture.md) | 从扫描文件到写入修改的处理流程 |
| [实验与评测](research.md) | 任务、样本、指标和适用范围 |

## 构建与检查

在仓库根目录运行：

```sh
cargo build --locked --release
cargo test --locked
```

提交补丁前请阅读[贡献指南](CONTRIBUTING.md)（[English](../../CONTRIBUTING.md)）和 [Rust 代码检查与测试](../../.github/workflows/check-and-test-code.yml)。

## 许可证

任选 [MIT](../../LICENSE-MIT) 或 [Apache-2.0](../../LICENSE-APACHE) · [第三方依赖许可清单](../../THIRD-PARTY-LICENSES.md)
