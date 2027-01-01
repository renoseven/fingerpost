[English](../en-US/specification.md)

# fingerpost 命令行与 MCP 规格

本文定义输入、命令、输出和错误处理，不涉及内部实现。

[命令行](#3-命令行) · [输出格式](#4-输出格式) · [各命令的输出](#5-各命令的输出) · [退出码与调用错误](#6-退出码与调用错误) · [MCP 服务](#7-mcp-服务)

## 引例

`tests/fixtures/handbook.md` 的“常用单行命令”一节里有一个统计错误码的例子。要从前十改成前五，说明和命令必须同时修改。以下示例在仓库根目录用 Bash 运行。读取使用原始手册，修改只在临时副本上进行。

## 1 输入

### 1.1 二进制文件与字符编码

fingerpost 先检查文件头，再确定编码，最后检查解码后的控制字符。取样范围和样本量依据《实验与评测》中的编码取样实验确定。

#### 文件头检查

文件开头若匹配已知二进制格式的魔数，即使显式指定了编码，也会拒绝读取，退出码为 `2`。检查范围包括 PDF（`%PDF`）、ZIP 及其衍生格式（`PK\x03\x04`，如 DOCX、XLSX、EPUB）、ELF、Windows 可执行文件（`MZ`）、PNG、JPEG、GIF、gzip 和 SQLite。

#### 编码选择

按以下顺序选择编码。选定后，即使后续字节无法解码，也不再切换编码。

1. 如果命令行用 `--encoding` 指定了非空的编码名，则使用该编码。否则按以下步骤自动探测。
2. 根据字节顺序标记（BOM）识别 UTF-8、UTF-16 或 UTF-32。
3. 如果前 8 KiB 含零字节，依次尝试无 BOM 的 UTF-32 和 UTF-16，每种编码先试小端，再试大端。
4. 检查样本是否为合法的 UTF-8。样本从首个非 ASCII 字节开始，读到第 512 个非 ASCII 字节所在行的行尾，最多取 1 MiB。纯 ASCII 文件按 UTF-8 处理。
5. 样本不符合 UTF-8 时，用 `chardetng` 推断编码。

无 BOM 的 UTF-32 样本必须全部由有效的 Unicode 标量值组成。UTF-16 样本不得含孤立的代理码元，且高字节为零的码元须同时满足三个条件：至少 4 个、占样本码元总数的 5% 以上（含 5%）、数量至少是低字节为零的码元的两倍。两种编码均排除 U+FFFE 和 U+FFFF。

#### 控制字符与输出编码

解码文件的前 8 KiB 后，如果出现 U+0000 或其他不允许的控制字符，程序按二进制文件拒绝读取，退出码为 `2`。U+0000 至 U+001F 中只允许 `\t`、`\n`、`\r`、`\x0c`、`\x08`、`\x07` 和 `\x1b`。

在前 8 KiB 之后遇到 NUL 时，`read` 和 `find` 在该行停止，输出 `@error`，退出码为 `1`；`edit` 报调用错误，不写入，退出码为 `2`。

输出统一使用 UTF-8 和 LF。输入中的 LF 和 CRLF 都算换行，单独的 CR 保留在行内。无法解码的字节以 `U+FFFD` 替代。`bytes=` 按原文件的字节数计算，文件总大小包含 BOM。

### 1.2 格式与标题

扩展名为 `.md`、`.mdc`、`.mdx` 或 `.markdown` 的文件默认按 Markdown 读取，其余文件按纯文本读取。`--format` 只接受 `markdown` 和 `text`。例如，直接读取 `.rst` 文件会按纯文本处理，指定 `--format rst` 则报错。

Markdown 识别两种标题：

- ATX 标题：行首的 1–6 个 `#` 表示级别，与标题文字之间用空白分隔。提取标题时去掉末尾的闭合 `#`。
- Setext 标题：普通段落下方的 `=` 或 `-` 下划线分别表示一级或二级标题。

代码围栏、缩进代码、HTML 块和注释中的文字不算标题。单独加粗的文字也不算标题。文首以 `---` 分隔的元数据块只有闭合时才会被忽略。

### 1.3 区块切分

章节正文不超过 2,000 字节时保留为一块。更长的正文优先在段落之间的空行切分，围栏内的空行不作为段落边界。窗口、阈值和块大小取自《实验与评测》中的区块切分实验。

1. 单个段落超过 8,000 字节时，优先在段内空行处切分，其次选缩进最浅的行，最后按行尾切分。单行不拆分。
2. 在段落边界两侧按完整片段取样，每侧的目标长度为 1,000 字节。根据词集合的余弦相似度计算 TextTiling 话题变化分。分数达到 0.2 时切分，但有两种例外：前段以冒号结尾，或普通文字后紧接代码或表格。
3. 如果区块仍超过 8,000 字节，优先在话题变化分最高处再次切分。不足 500 字节的区块尽量并入内容更连贯的相邻区块，但合并后不能超过 8,000 字节。

## 2 错误分类

| 类别 | 典型情况 | 命令行输出 | 退出码 | MCP |
|---|---|---|---:|---|
| 业务失败 | 目标未找到、匹配不唯一、原文不符或行号越界 | 标准输出中的 `@error` 记录 | `1` | `isError: false` |
| 调用错误 | 参数无效、文件读写失败、检测到并发修改或程序内部出错 | 标准错误中的 `error: …` | `2` | `isError: true` |

业务失败表示请求有效，但至少一个目标未能处理。调用错误表示程序无法完成这次调用。常见的参数错误包括：

- `find` 未提供模式、模式为空，或 `-r` 指定的正则表达式无效。
- `edit` 的 `old` 或 `end` 为空，或使用 `--all` 时 `old` 或 `new` 含换行符。
- `--section` 指定的指纹无效，或程序无法识别指定的编码名或格式名。

## 3 命令行

基本用法为 `fingerpost <命令> <文件> [参数…]`。除 `prompt` 不接收文件名外，每次调用只处理一个普通文件。fingerpost 不展开通配符，`--` 之后的内容均按位置参数处理。

### 3.1 命令与选项

| 命令 | 常用选项 | 作用 |
|---|---|---|
| `read 文件 [标题\|行号\|指纹…]` | `-n` 行号前缀、`-b` 简略、`-d N` 深度 | 读取章节或行范围，或核对指纹；不指定目标时返回目录 |
| `find 文件 模式…` | `-n`、`-b`、`--section`、`--whole`、`-i`、`-r`、`-w` | 多模式查找并按最小章节分组（`--whole` 与 `-b` 互斥） |
| `edit 文件 --old 原文 --new 新文` | `--section`、`--all`、`--end` | 按原文替换，同批修改全部生效或全部不写入；不支持 `-n` |
| `prompt [--skill]` | `--skill` | 输出供编程助手使用的 CLI 指引；`--skill` 附加 YAML 文件头 |

### 3.2 选项的适用范围与环境变量

#### 全局选项

- `-v, --verbose`：向标准错误写入诊断信息，可重复指定以增加细节。可以放在子命令之前或之后。
- `-h, --help`：显示帮助。例如，`fingerpost --help` 列出子命令，`fingerpost read --help` 列出读取选项。
- `-V, --version`：显示版本。

#### 文件操作选项与环境变量

以下选项仅适用于 `read`、`find` 和 `edit`，必须写在子命令之后，文件名之前或之后均可。例如，`fingerpost read --format text handbook.md 265` 按纯文本读取第 265 行。`prompt` 不接受这些选项，也不读取对应的环境变量。

| 选项 | 环境变量 | 默认行为 |
|---|---|---|
| `--encoding 名称` | 无 | 自动探测文件编码 |
| `--format 格式` | 无 | 按文件扩展名判断格式 |
| `-l, --limit N` | `FINGERPOST_LIMIT` | 不限制输出；`0` 也表示不限 |
| `--threads N` | `FINGERPOST_THREADS` | 自动选择线程数；`0` 也表示自动 |

命令行选项优先于环境变量。程序不读配置文件或 `.env`。

### 3.3 文件和读取目标

`@file` 记录只显示文件名，调用错误则显示传入的路径。错误中的路径分隔符统一显示为 `/`，控制字符按标签规则转义。Unix 文件名中的 `\` 不是分隔符，原样保留。

`read` 的文件名后可指定多个目标。每个目标按以下顺序解析：

1. 行号：接受单行、闭区间、逗号分隔的列表和 `文件:行号`，例如 `265`、`263-280`、`265,267`。
2. 指纹：以 `fp=` 开头时只按指纹解码。无前缀、无空白且按大写字母切出至少 12 段的目标，解码失败时报指纹错误。合法指纹即使没找到章节，也不再按标题查找。
3. 标题：其余目标按标题文字或路径匹配。

也可以复制记录行中从 `fp=` 到行尾的全部内容，作为一个参数传入。解析时跳过 `state=`、`parent=` 和 `path=` 字段，其余标题标签必须与目标章节相符。

### 3.4 标题与章节范围

按以下顺序匹配标题。一旦找到匹配项，就不再尝试后续方式：

1. 含标题标记的原文完全相同。
2. 去掉标记，做 NFKC 规范化、转小写、合并空白后相同。
3. 查询中的词全部出现，且不从 ASCII 单词中间截取。

标题开头的 `#` 表示优先匹配的级别，`A > B` 表示标题路径。纯文本没有标题，请按内容查找或按行读取。

- `read`：如果同一标题匹配多节，且原文总量超过 8 KiB，只列出候选章节。
- `find` 和 `edit`：`--section` 先按指纹解析，再尝试标题匹配。排除已包含在其他命中章节中的子节后，必须恰好剩下一节。

### 3.5 查找模式

`find` 默认区分大小写，按字面匹配。模式中的一串空白可匹配空格、制表符及至多一次换行和缩进。不跨空行，换行两侧不能是标题、代码围栏标记或表格行。

- `-i` 忽略大小写。
- `-r` 把所有模式按 Rust `regex` 语法解析。
- `-w` 限定整词匹配，连续汉字算一个词。

### 3.6 编辑选项配对

`--old` 与 `--new` 成对出现，空的 `--new` 表示删除。`--section`、`--all`、`--end` 只作用于对应的一处编辑。

- 单处编辑：限定选项可放在这对参数之前、之间或之后。
- 多处编辑：一对 `--old` 和 `--new` 之间的限定选项作用于这一处，其他限定选项作用于其后的第一处 `--old`。每种限定选项的第 N 次出现必须对应第 N 处编辑。例如，只有一处需要 `--section` 时，必须把这处编辑放在最前面。
- 同一处不能同时用 `--all` 和 `--end`。

## 4 输出格式

默认输出由 `@` 记录行和原文行组成。`read` 和 `edit` 的正文行数由 `@text` 或上条记录的行号确定，额外的未改邻行以 `N- ` 标记。不要把正文中以 `@` 开头的行当成记录。

`find` 的正文前没有 `@text`。需要逐行区分时加 `-n`，命中行以 `N: ` 开头，上下文以 `N- ` 开头。

### 4.1 记录与截断

- 标题路径：正文以唯一标题开头时不重复标题。除目录外，重名标题向上补足能够唯一定位的最短标题路径。仍有歧义时标 `path=ambiguous`，可能误指其他章节或被当作字段的标签会省略。
- 标签转义：换行和回车写作 `\n` 和 `\r`，制表符保留，其他控制字符写作三位八进制 `\ddd`。目录中的 `@block` 标签截到 40 列后加 `…`。
- 简略输出：`read -b` 按标题或行号取原文时省略普通记录和指纹。`find -b` 省略章节标签和上下文。两者都保留业务错误 `@error` 和省略提示 `@more`。
- 字节预算：按实际输出的 UTF-8 字节计算，包括记录、行号和换行。按行截断，至少保留首行正文。截断补出的 `@more` 和 `--depth` 产生的 `@more section` 不计入预算。
- 保留记录：即使超出预算，仍会输出 `@error`、紧随其后的 `@similar`、`@replaced` 和使用指纹编辑后返回的 `@section`。因此，实际输出可能超过 `--limit` 指定的字节数。
- 行号汇总：`@more` 和 `@replaced` 合并相邻行号后，前 64 段与末段之间仍有至少两段时，中间部分可缩写为 `,…,`，末尾附 `hits=N next=M`。

### 4.2 记录文法

```
record  = "@" kind object? lines? field* label? tail?
kind    = "file" | "section" | "block" | "lines" | "pattern" | "text"
        | "edited" | "saved" | "removed" | "replaced" | "write" | "more" | "error" | "similar"
object  = SP ( "section" | "text" | "lines" | "pattern" | "old" | "end" | "fingerprint" | "new" )
lines   = SP item ( "," item )* summary?
item    = INT | INT "-" INT
summary = ",…," item SP "hits=" INT SP "next=" INT
field   = SP "edit=" INT ( "," INT )*
        | SP "applied=" INT SP "of=" INT
        | SP "kind=" "whitespace"
        | SP "hits=" INT
        | SP "count=" INT
        | SP "remaining=" INT
        | SP "bytes=" INT
        | SP "sections=" INT SP "blocks=" INT
        | SP ( "encoding=" | "newline=" ) WORD
        | SP "fp=" WORD
        | SP "state=" ( "same" | "moved" | "changed" )
        | SP "parent=" "different"
        | SP "shift=" "-"? INT
        | SP "loose"
        | SP "path=ambiguous"
label   = SP TEXT
tail    = SP "not found" ( SP "in" SP TEXT )? ( ":" SP TEXT )? | SP "not unique" | SP "not valid" ( ":" SP TEXT )?
        | SP "changed since its fingerprint;" SP TEXT
        | SP match ( SP "seen=" item ( "," item )* )?
        | SP "different case: lines=" item ( "," item )*
match   = "match=inline" | "match=wrapped"
        | "match=inline lines=" starts SP "match=wrapped lines=" starts
starts  = item ( "," item )* ",…"?
```

`field` 按上表顺序出现、每种至多一个；混合命中的 `lines=` 各列至多 40 行，超出以 `,…` 收尾。

## 5 各命令的输出

### 5.1 目录（无目标 `read`）

默认目录展开到首次出现多个标题的层级，在末尾汇总未列出的章节和区块。指定 `--depth N` 时，目录展开到指定深度，省略的下级章节在原位置标为 `@more section`。空文件只输出 `@file bytes=0 <文件名>`。

例如，预算只够列出篇名前的区块和篇名时，还有 15 节没有展开：

```console
$ fingerpost read tests/fixtures/handbook.md -l 165
@file 1-361 bytes=26128 handbook.md
@block 1-3 bytes=344 🧭 终端工作手册（自建测试语料：…
@section 5-361 bytes=25783 # 终端工作手册
@more sections=15 blocks=0
```

### 5.2 `find`

`find` 先列出各模式的匹配结果，再按命中行所属的最小章节分组输出正文。同一行只输出一次。省略范围和 `--whole` 请求的整节内容排在最后。例如：

```console
$ fingerpost find -n tests/fixtures/handbook.md 错误码
@pattern hits=1 错误码 match=inline
@section 263-280 ## 常用单行命令
265: - 统计日志里出现频率最高的前十个错误码，可以把筛选、排序和计数串成一行：`sort errors.log | uniq -c | sort -rn | head -n 10`。
```

- `hits` 统计不同的匹配起始行。同一行有多处匹配时，另用 `count` 给出匹配总数。`match` 区分行内匹配和跨行匹配，`seen` 列出此前的模式已经输出的行。
- 单个模式命中不超过 5 个起始行时，一并返回命中行所在的文字单元。单元超过 8 行时，只附前后各 1 行。预算不足时优先省略上下文，多个模式轮流输出新的命中行。
- 每个模式最多输出 40 行命中正文。其余命中按章节汇总，最多列出 15 条 `@more section`，剩余部分合并到 `@more text`。未能输出命中行的模式用 `@more pattern` 标明。
- 没有匹配项时输出 `@error pattern hits=0 … not found`。如果去掉标点前的 `\` 才能按字面匹配，则提示相应行号。如果仅大小写不同且未启用 `-i`，则附加 `@similar pattern different case: lines=…`。
- `--section` 将查找范围限定在一节及其下级章节。此处的指纹只用于定位，不检查内容是否改变。`--whole` 按 `read` 的规则返回命中章节，与查找结果共用输出预算。

### 5.3 `read`

按请求顺序输出。默认模式下，完整读出带标题的章节时附指纹，按行读取恰好覆盖整节也一样。

举例，取引例里的这一节：“常用单行命令”。把预算限制在 230 字节，观察哪些行没有返回：

```console
$ fingerpost read tests/fixtures/handbook.md 单行命令 -l 230
@section 263-280
@text 263-266
## 常用单行命令

- 统计日志里出现频率最高的前十个错误码，可以把筛选、排序和计数串成一行：`sort errors.log | uniq -c | sort -rn | head -n 10`。

@more text 267-280
```

需要剩余正文时，运行 `fingerpost read tests/fixtures/handbook.md 267-280`。要取得整节指纹，去掉 `-l 230` 后重新按标题读取，确保没有其他预算限制。

- 同时请求父节和子节时，如果父节已完整输出，不再重复子节。预算不足时，先输出父节自身的正文，再用剩余预算输出指定的子节。其余直接子节标为 `@more section`。
- 未找到标题时，输出 `@error section <原串> not found`，并列出至多 3 条 `@similar section`（Ratcliff/Obershelp 相似度至少为 0.5）。指纹解码失败时，输出 `@error fingerprint <原串> not valid: <原因>`。
- 如果有标题或有效指纹未能定位到章节，在所有目标的结果之后附一次目录。目录预算取剩余字节数和 8 KiB 中的较小值。

### 5.4 按指纹核对

运行 `fingerpost read tests/fixtures/handbook.md 单行命令`，将首行的 `fp=` 连同后面的完整词串交回 `read`。文件未改时，核对结果只有一行：

```console
$ fingerpost read tests/fixtures/handbook.md fp=FigureZuluMacroPhoneUnionCopChangesSpecEnergyApisShipLong
@section 263-280 state=same ## 常用单行命令
```

- `state=same`：章节内容和位置未变，不重复输出指纹。父标题有变化时附 `parent=different`。
- `state=moved`：章节内容未变，位置已变。只输出一条章节记录，包含新行号和新指纹。`--brief` 省略新指纹。
- `state=changed`：写新行号和新指纹。短节返回整节；长节优先返回 `@block … state=changed`，无法缩小范围时返回整节。完整输出的块在预算允许时附前后各一条未改的非空邻行，前缀为 `N- `。
- 同批请求已经输出整节时不重复正文。`--brief` 只给状态和区块记录，不写正文。
- 候选不唯一时，输出 `@error section <原行号> not unique` 和全部候选，不附目录。没有候选时，输出 `@error section <原行号> not found` 并附目录。

### 5.5 `edit`

同批修改都以编辑前的文件为准，替换范围不得重叠。任一处失败，整批都不写入。

#### 原文匹配

1. 字面匹配，先把 CRLF 归一为 LF。`--all` 只用这一步，允许多个匹配，原文和新文都不得含换行。
2. 只有放宽空白才能匹配时，不写入。返回 `@error old <行> kind=whitespace not found` 和文件中的精确原文。
3. 若每行都有 `N:`、`N: ` 或 `N- ` 前缀，尝试去前缀后再作字面匹配。成功时标 `loose`。新文必须全部带或全部不带前缀，否则报 `@error new not valid: line labels on some lines only`。

#### 范围和写入条件

`--section` 必须唯一定位到一节。用指纹限定范围时，只有核对结果为 `same` 或 `moved` 才允许写入，否则返回核对结果。

使用 `--end` 时，替换范围从 `--old` 的起点到其后唯一匹配的 `--end` 的末尾，首尾都包含在内。这种替换需要章节指纹。未提供指纹时，程序不写入，而是用 `@section` 返回当前指纹，用 `@lines` 标明待替换的原文。

#### 示例：原文只差空白

`--old` 中的 `head` 和 `-n` 之间有两个空格，文件中只有一个。命令返回文件中的原文，退出码为 `1`，不写入：

```console
$ demo=$(mktemp -d) && cp tests/fixtures/handbook.md "$demo/handbook.md" &&
  fingerpost edit "$demo/handbook.md" --old 'head  -n 10' --new 'head -n 5'
@error old 265 kind=whitespace not found
@lines 265 ## 常用单行命令
@text
- 统计日志里出现频率最高的前十个错误码，可以把筛选、排序和计数串成一行：`sort errors.log | uniq -c | sort -rn | head -n 10`。
```

#### 示例：同一行的两处替换

在新的临时副本中，文首增加一行说明和一个空行，目标行从第 265 行移到第 267 行。两处替换都使用移位前的章节指纹，`head` 和 `-n` 之间按原文保留一个空格：

```console
$ demo=$(mktemp -d) && file="$demo/handbook.md" &&
  { printf '> 新版手册\n\n'; cat tests/fixtures/handbook.md; } > "$file" &&
  section='fp=FigureZuluMacroPhoneUnionCopChangesSpecEnergyApisShipLong' &&
  fingerpost edit "$file" \
    --section "$section" --old '前十个错误码' --new '前五个错误码' \
    --section "$section" --old 'head -n 10' --new 'head -n 5'
@edited 267 edit=1,2 shift=0 ## 常用单行命令
@saved
@text
- 统计日志里出现频率最高的前五个错误码，可以把筛选、排序和计数串成一行：`sort errors.log | uniq -c | sort -rn | head -n 5`。
@section 265-282 fp=ShapeDeepIchSupplyNotQuiteChangesForceBlocksEnabledMorningProvider ## 常用单行命令
```

`edit=1,2` 表示两处修改落在同一行。`shift=0` 表示这批替换没有改变后续行号，不计操作开始前已经插入的两行。

#### 示例：章节已改

在同一会话里继续执行 `fingerpost edit "$file" --section "$section" --old 'errors.log' --new 'api-errors.log'`。`$section` 仍是旧指纹。即使文件名还能匹配，命令也会返回 `@error section`、`state=changed` 和当前原文，退出码为 `1`。

先对照当前正文确认修改是否仍然适用，再用新指纹和准确原文重试。去掉指纹会跳过章节内容核对。

#### 结果和错误

- `--all` 的 `@replaced` 排在最前，含 `count`、`remaining` 和 `shift=0`，不附正文。相邻修改合并显示，整行删除用 `@removed`。
- 普通修改用 `@edited`、`@saved`、`@text` 回显。预算允许时，6 行以内全写，更长则写头尾各 2 行和 `@more text`。首段之后另受累计 2 KiB 正文预算约束。段落替换还会带前后各一条未改非空邻行及中间空行。
- 业务失败时，多处编辑先写 `@write applied=0 of=N`，再按失败项写 `@error`。原文未找到时最多给一处近似原文；不唯一或只在节外匹配时最多给五处候选。近似结果仅供重试。
- 新文沿用原编码和所在行的换行符。无法编码、目标原文无法解码或修改后超过 16,777,215 行时不写入。写回前复核文件，检测到并发修改时报 `run again`（退出码 2）。

## 6 退出码与调用错误

- `0`：成功。核对发现变化或移位也算成功。帮助、版本和下游关闭管道同样返回 `0`。
- `1`：业务失败。查找和读取保留同批成功结果，编辑则整批不写。
- `2`：调用错误。若报 `file '…' was edited, but output may be incomplete`，文件已修改，只是回显失败。重试前先检查文件，避免重复写入。
- `101`：Rust 默认的 panic 退出码。

调用错误以 `error: <错误说明>` 开头。如果有底层原因，空一行后输出 `Caused by:`，再逐项列出原因，每行缩进 4 个空格。无需启用 `-v`。

命令行先检查用法和编码、格式名称，再打开文件。其余参数在扫描前校验。下表中的 `…` 表示传入的路径。

| 情形 | `error:` 后的错误说明 |
|---|---|
| 无法打开文件 | `cannot open file '…'` |
| 路径指向的不是普通文件 | `path '…' is not a regular file` |
| 读取失败 | `cannot read file '…'` |
| 文件头匹配已知二进制格式 | `file '…' is binary (<种类>); convert it to text first` |
| 前 8 KiB 含不允许的控制字符 | `file '…' is binary` |
| 超过 16,777,215 行 | `file '…' has more than 16777215 lines` |
| 读取期间或写回前检测到文件变化 | `file '…' changed while reading; run again` |
| 编辑时在前 8 KiB 之后遇到 NUL | `cannot write file '…': binary data after the first 8192 bytes` |
| 无法以可写方式打开文件 | `cannot open file '…' for writing` |
| 无法在同一目录创建临时文件 | `cannot create temporary file beside '…'` |
| 写回失败 | `cannot write file '…'` |

## 7 MCP 服务

`fingerpost-mcp` 通过标准输入输出（stdio）向编程助手提供三个工具。标准输出仅用于协议消息。

### 7.1 工具与命令行对应

| 工具 | 对应命令 | 工具行为 |
|---|---|---|
| `doc_read` | `read` | 正文默认不带行号；不指定目标时返回目录，传入指纹时核对章节 |
| `doc_find` | `find -n` | 始终显示行号，支持 `section`、`regex` 和 `whole` |
| `doc_edit` | `edit` | 通过 `edits` 数组批量编辑；同一进程对同一路径的编辑请求依次执行 |

### 7.2 参数

所有工具都必须提供 `path`，值为非空的文件绝对路径。以下只列出各工具的其他参数，`?` 表示可选。

- `doc_read`：`sections?: string[]` 接受标题关键词、标题路径或完整指纹。`lines?: [int, int][]` 接受从 1 开始、包含首尾的行号区间。例如，读取第 265 行写作 `[[265, 265]]`。无效区间返回 `@error lines … not valid`。
- `doc_find`：`patterns: string[]` 为查找模式。可用 `section?: string` 限定章节，`regex?: bool` 启用正则表达式，`whole?: bool` 请求完整章节。
- `doc_edit`：`edits` 为编辑数组，每项的格式为 `{ section?: string, old: string, new: string, all?: bool, end?: string }`。

单次工具调用不接受与 `--encoding`、`--format`、`-b`、`-d`、`-i`、`-w` 或 `-l` 对应的参数。

### 7.3 注解与入参校验

| 工具 | `readOnlyHint` | `destructiveHint` | `idempotentHint` | `openWorldHint` |
|---|---|---|---|---|
| `doc_read`、`doc_find` | `true` | `false` | `true` | `false` |
| `doc_edit` | `false` | `true` | `false` | `false` |

三个工具的输入 schema 均设置 `additionalProperties: false`。客户端应按 schema 传参。为了兼容已有调用，服务还会处理以下写法：

- 忽略客户端附加的顶层 `description` 和 `mcpDetails`。
- `doc_read.lines` 也接受单个区间 `[263, 280]`、字符串 `"265"` 或 `"263-280"`，以及字符串数组 `["263-280"]`。
- `doc_read.section` 为字符串时，将其追加到 `sections`。
- `doc_find.regex` 为字符串且 `patterns` 为空时，将该字符串作为唯一的正则表达式。

如果参数仍无法反序列化，`rmcp` 返回 `isError: true`。

### 7.4 工具结果

结果包含文本 `content` 和 `isError`，不包含 `structuredContent`。业务失败时，`isError` 仍为 `false`，调用方应检查文本中的 `@error`。调用错误或参数校验失败时，`isError` 为 `true`。

- 空路径：`error: path cannot be empty`。
- 相对路径：`error: path must be absolute`。
- `doc_edit` 的工作线程异常退出，无法确认写入结果：`error: write outcome unknown; verify before retrying`。重试前先检查文件。

### 7.5 服务进程

服务启动时可用 `-l` 或 `--limit` 设置输出预算，默认 32,768 字节，`0` 表示不限。`--threads` 设置线程数，`-v` 或 `--verbose` 启用诊断。预算和线程数也可以通过 `FINGERPOST_LIMIT` 和 `FINGERPOST_THREADS` 设置。

服务自动探测编码，按文件扩展名选择格式。`doc_read` 和 `doc_find` 可并发执行，`doc_edit` 按目标路径排队。服务报告的名称为 `fingerpost-mcp`，版本与 Cargo 包一致。

### 7.6 描述原则

握手说明工具的适用范围、发现方式和参数名。每个工具的描述只说明自身行为，以及何时可以复用已读内容。参数格式由各字段的说明给出。

### 7.7 三份描述

握手是 `instructions` 的正文，用 tiktoken 0.14.0 的 `o200k_base` 计是 167 个 token。下面三份是服务现在交给 agent 的描述正文，同法计 `doc_find` 34、`doc_read` 79、`doc_edit` 131 个 token。

`doc_find`：

```
Find patterns in one document. Hits are grouped by the smallest section: N: marks a hit, N- nearby text. hits=0 means no match in scope.
```

`doc_read`：

```
Read sections by heading, line ranges, or both, all in one call; omit all targets for the outline. Put fp= values from earlier output in sections to check them: state=same, or state=moved (only its lines shifted), means the text you have is unchanged, so it is not printed and needs no reread; state=changed prints it with a new fp=.
```

`doc_edit`：

```
Replace exact passages in one document, all or none: if any old fails to match, nothing is written and the current text is shown to copy. If you already have the exact text, edit without reading; batch edits in one call. To replace a passage of many lines, give its first line in old, its last in end, and its section's fp= in section instead of copying it whole. An fp= in section needs no check first: if its section changed, nothing is written; if it only moved, the edit applies. Text after @saved is the file as saved; do not reread (@replaced: lines only).
```

### 7.8 服务说明

`initialize` 结果里的 `instructions` 原样交给 agent（共 716 字节，与 `tools/list` 工具数和参数名保持同步）：

```
fingerpost reads and edits long Markdown documents by section; use other tools for code or config.
If you know words of the heading, call doc_read with them directly; use doc_find only to locate a phrase.
Edit these documents only with doc_edit, not the host's edit tool. Copy fp= values exactly, and take old from the latest printed text.
Looking up this server once (no tool name) returns all 3 tool schemas; do not look up each tool.
The tools stay available for the whole session; do not look them up again in later turns or for other files.
Arguments: doc_read{path, sections[], lines[]}; doc_find{path, section, patterns[], regex, whole}; doc_edit{path, edits[{section, old, new, all, end}]}; path is absolute.
```

## 8 指纹的使用时机

- 准备编辑已读章节：将完整指纹传给 `edit --section` 或 `doc_edit` 的 `section` 参数。编辑时会核对内容，无需先单独核对。
- 跨会话或任务交接：同时传递文件路径和指纹。如果接收方没有原文，应按标题读取。只传指纹核对时，未改的章节不会返回正文。
- 继续编辑同一节：使用上一次成功编辑返回的新指纹。如果没有新指纹，重新定位目标。

## 9 限制

- 文件：每次只处理一个普通文件，不展开 `docs/zh-CN/*.md`。MCP 要求绝对路径，不接受 `handbook.md` 这样的相对路径。
- 格式：只有 Markdown 识别标题。其他格式按纯文本处理；只有 CR、没有 LF 的文件读成一行。
- 二进制：开头检查不能排除文件后部的二进制数据。超过前 8 KiB 才遇到 NUL 时，读取在该行停止。
- 正则：`-r` 不支持反向引用或前后断言，例如 `(?<=foo)bar`。
- 编辑：`old` 是原文，不是行号。传入 `265` 会查找字符 `265`。多处编辑的 `--section`、`--all`、`--end` 各自只能从第一处开始连续指定；更灵活的组合可分次调用或使用 `doc_edit`。
- 指纹：短于 4,096 字节的章节发生变化时返回整节，不给逐行差异。升级后旧指纹可能失效，此时按标题重新读取。
