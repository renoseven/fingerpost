[English](../../CONTRIBUTING.md)

# 贡献指南

提交补丁前，请按 [README 中的构建与检查步骤](README.md#构建与检查)验证改动。

## 提交说明

每次提交只做一项逻辑上独立的改动。除仓库的首次提交 `Initial commit` 外，提交说明的首行采用以下格式：

```text
<type>(<scope>): <subject>
```

首行不超过 72 个字符。各部分的写法如下：

- `type`：从 `feat`、`fix`、`docs`、`refactor`、`perf`、`test`、`build`、`ci`、`chore`、`style`、`revert` 中选择。
- `scope`：可选，按下表选择。省略时一并去掉括号。
- `subject`：用英文祈使句概括改动，首字母小写，末尾不加句号。

| 范围 | 适用的改动 |
|---|---|
| `core` | `fingerpost` 库，即 `src/` 下除 `src/bin/` 以外的模块 |
| `cli` | 仅修改命令行程序 |
| `mcp` | 仅修改 MCP 服务 |
| `integration` | `tests/` 下的集成测试和共享夹具 |
| `bench` | `benches/` 下的性能基准测试 |
| `design` | 设计、指纹算法、规格或[架构与实现](architecture.md) |
| `readme` | README |
| `research` | [实验与评测](research.md) |

单元测试按被测模块选择 `core`、`cli` 或 `mcp`。

例如：

```text
feat(core): match headings by whole words
test(integration): compare CLI and MCP output
test(bench): measure section lookup latency
docs(design): record the build targets
docs(readme): show the install command
```

正文可省略。如有正文，与首行之间留一个空行，每行不超过 72 列。列举多项内容时用 `-` 开头。

如有不向后兼容的改动，在 `type` 或 `(scope)` 后加 `!`，并在提交说明末尾用 `BREAKING CHANGE:` 说明影响。

## 提交署名

每次提交都须以 `Signed-off-by` 结尾，表示你确认本次贡献符合 [Developer Certificate of Origin（DCO）](https://developercertificate.org/) 的要求。`git commit -s` 会自动添加这一行。GPG 签名可选。

## 文件头

所有新建的 `.rs` 文件都要包含以下文件头，包括 `build.rs` 和测试文件。请填入创建年份、你自己的姓名和邮箱：

```text
// SPDX-FileCopyrightText: YYYY 你的姓名 <you@example.com>
// SPDX-License-Identifier: MIT OR Apache-2.0
```

修改已有文件时，保留原有版权声明。如需补充署名，在许可证标识前另加一行 `SPDX-FileCopyrightText`。

## 文档

如果改动影响程序行为，请同步更新相关文档。各篇的范围见 [README 的文档索引](README.md#文档)。

## 许可证

所有贡献均沿用项目的双重许可：[MIT](../../LICENSE-MIT) 或 [Apache-2.0](../../LICENSE-APACHE)。
