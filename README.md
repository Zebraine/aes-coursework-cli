# aes-coursework-cli (`cw`)

`cw` 是一个基于 Rust 编写的独立命令行客户端，面向未修改的 **AES / Courseworks** 教学系统（官方 REST + WebSocket API）。

它让你可以在本地终端、IDE、**Orca**、**Codex**、**Claude Code** 或 **Antigravity** 中获得高效的命令行与 Agent 协作体验，同时**所有代码修改、编译构建和 QEMU 冒烟测试均通过 Courseworks 服务端正式执行**，完整保留服务端 `.eva_history/session-history.md` 与 `AgentRun` 评分过程记录。

---

## 核心特性

- **100% 保留服务端评分过程**：通过 `POST /api/agent/runs`、`build`、`qemu-smoke` 等官方接口驱动线上 Harness，所有变更都带有真实的 `runId`、`TraceEvent`、`BuildRun` 与 `QemuSmokeRun` 记录。
- **单向只读 Git 镜像（`cw mirror`）**：将远端工作区安全解压到本地并按次自动 `git commit`，随时用本地 IDE / `git diff` / `git log` 审查每一轮修改，杜绝覆盖远端或破坏评分历史。
- **交互式终端（`cw tui`）**：在同一屏幕查看对话、实时 Trace、只读文件和 Git 差异，按 Run 发起构建、冒烟测试及结果分析。
- **Agent / Orca 友好**。原有 23 个顶层命令均支持 `--json`，结果写入 `stdout`，进度与日志写入 `stderr`。配套 [SKILL.md](SKILL.md) 说明了如何安全跟进已有任务并验证结果。
- **断线续看与故障分析**。用 `cw follow` 继续查看同一 Run 的执行过程，用 `cw analyze` 分析已有的构建或 QEMU 输出。`cw doctor` 可检查启动条件和班级 AI 配额。
- **流畅的远程终端与原生 VNC**：`cw shell`、`cw lab-exec`、`cw vnc-proxy` 原生接入 OS Lab WebSocket，自动维护 `presence` 心跳并在退出时释放容器。
- **现代 TLS 兼容性**：内置 `rustls` + `aws-lc-rs`，支持 HTTP/2、系统根证书与 TLS 1.3 后量子密钥交换（`X25519MLKEM768`），兼容各类现代 HTTPS 反代与代理链路。

---

## 安装

### 前置要求

- **Rust 工具链**（Stable，支持 Rust 2024 edition，可通过 [rustup.rs](https://rustup.rs) 安装）
- **Git**（用于 `cw mirror` 自动生成本地只读快照提交）
- **C 编译器 / CMake**（Linux/macOS 构建 `aws-lc-sys` 所需，例如 `build-essential`、`cmake`）

### 方式一：一键安装脚本（推荐）

自动编译安装 `cw` 到 `~/.cargo/bin/cw`，并同步安装 Agent Skill 到 `~/.agents/skills/cw-cli/SKILL.md`：

```bash
curl -fsSL https://raw.githubusercontent.com/Zebraine/aes-coursework-cli/main/install.sh | bash
```

可选参数（如跳过安装 Skill 或指定分支）：

```bash
curl -fsSL https://raw.githubusercontent.com/Zebraine/aes-coursework-cli/main/install.sh | bash -s -- --no-skill
```

### 方式二：克隆仓库后本地安装

```bash
git clone https://github.com/Zebraine/aes-coursework-cli.git
cd aes-coursework-cli
./install.sh
```

查看安装脚本全部选项：

```bash
./install.sh --help
```

### 方式三：直接使用 `cargo install`

```bash
cargo install --git https://github.com/Zebraine/aes-coursework-cli.git --locked
```

安装完成后验证：

```bash
cw --version
cw --help
```

*(若提示 `cw: command not found`，请确认 `~/.cargo/bin` 已加入 `PATH`。)*

---

## 快速上手

> `--url` 填写 Courseworks 站点根地址（不含末尾 `/api`），优先使用 `https://`。

```bash
# 1. 登录学生账号（隐藏密码输入；多班级账号会提示选择 accountId）
cw login --url https://courseworks.example.edu --email student@courseworks.example.edu

# 2. 查看当前账号与工作区状态（首次使用可加 --init-workspace）
cw whoami
cw whoami --init-workspace
cw doctor
cw ai status

# 3. 拉取一份本地只读 Git 镜像（后续 cw run 结束后会自动刷新并 commit）
cw mirror --dir ./course-review

# 4. 查看远端文件树并提交一次正式的线上 Agent Run
cw tree
cw run '检查内核启动流程并修复初始化顺序问题。' --open-file src/main.c

# 5. 查看完整 Trace、执行正式留痕的构建与 QEMU 冒烟测试
cw trace
cw build && cw smoke

# 6. 在本地用 Git 查看线上 Agent 刚才的精确改动
git -C ./course-review log -2 -p
```

---

## 交互式终端 `cw tui`

登录后，在支持交互的终端里运行：

```bash
cw tui
cw tui --mirror-dir ./course-review --poll-ms 1000 --refresh-secs 5
```

建议使用至少 80×24 的终端。顶部显示账号、班级、工作区状态、模型、推理强度、班级剩余配额、上下文用量和运行时长。交互界面要求标准输入与输出均为 TTY，脚本和 Agent 请使用相应的 `cw … --json` 命令。

- **实时对话**。启动时自动接续未完成的 Run。运行期间默认每 1000 毫秒轮询详情和 Trace，对话区同步显示提示词、当前步骤、已返回的回答和最新工具摘要，每 3 秒同步已保存的对话与上下文用量。
- **后台同步**。空闲时默认每 5 秒检查 Run 列表、对话和上下文用量。网页端或其他客户端发起任务后，界面会自动跟进；发现新完成的 Run 时也会刷新文件树和检查点。`--refresh-secs 0` 可关闭空闲同步，`F5` 或 `Ctrl+R` 仍可完整刷新。
- **鼠标操作**。单击标签、顶部模型栏、列表行、补全项或按钮即可操作。滚轮作用于指针所在的面板，在模型和补全列表中可滚动选择。单击输入框可定位光标，支持中文宽字符和多行草稿。单击弹窗外部可取消，恢复检查点仍需明确确认。

| 页面 | 操作 |
| --- | --- |
| `F1` / `Alt+1` 对话与 Trace | 宽度达到 110 列时左右分栏，较窄时上下排列。`PgUp/PgDn`、滚轮或浏览模式下的 `j/k` 滚动对话，`Shift+PgUp/PgDn` 滚动 Trace。 |
| `F2` / `Alt+2` 差异与文件 | 用上下键或 `j/k` 选择文件。`d` 切换最近一次镜像提交的差异与只读预览，优先读取本地镜像，缺失时从服务器读取。`●` 标出改动文件。`a` 添加或移除待提交的文件上下文，`m` 同步镜像，`PgUp/PgDn` 翻页，左右键横向滚动。 |
| `F3` / `Alt+3` 运行与检查点 | `r` 查看 Run，`Enter` 加载详情与 Trace，`b` 构建，成功后用 `s` 做 QEMU 冒烟测试，`A` 后选 `b` 或 `s` 分析结果。`c` 查看检查点，`R` 打开恢复确认框。**只有按 `y` 才会替换服务端当前文件**，随后同步已配置的镜像。 |

按 `Esc` 离开输入框，`Tab` 切换页面，`i` 回到输入框。浏览时按 `?` 或输入时按 `F1` 查看帮助。输入提示词后按 `Enter` 提交，`Alt+Enter` 或终端能识别的 `Shift+Enter` 换行。支持括号粘贴，整段多行内容会作为草稿插入。输入 `@关键词` 后用上下键挑选文件，按 `Tab` 或 `Enter` 补全并加入上下文。

| 输入框命令 | 用途 |
| --- | --- |
| `/help`、`/model` | 打开帮助或模型面板。上下选择个人配置或班级提供方，`Enter` 切换，左右选择推理强度并按 `e` 应用到当前个人配置。按 `t` 测试所选个人配置，位于班级行时测试当前生效配置。 |
| `/open 远端路径`、`/unopen` | 添加或清空远端文件上下文，最多 12 个。 |
| `/attach 本地路径`、`/detach` | 添加或清空附件，最多 12 个。提交时才上传到官方暂存接口。 |
| `/select src/main.c:10-45`、`/unselect` | 设置或清除远端选区。行号从 1 开始，含首尾两行。 |
| `/compact`、`/mirror` | 压缩对话并刷新用量，或单向同步本地 Git 镜像。未指定目录时，手动同步使用 `./cw-mirror`。 |
| `/build`、`/smoke`、`/analyze build`、`/analyze smoke` | 对当前或最近的 Run 执行正式构建、冒烟测试或分析。 |
| `/shell`、`/stop`、`/quit` | 进入实验终端、请求停止活动 Run 或退出界面。 |

- `Ctrl+E` 暂时退出全屏，用 `$VISUAL`、`$EDITOR` 或默认的 `vi` 编辑**提示词临时文件**。保存退出后自动载入草稿，检查后再按 `Enter` 提交。
- `Ctrl+L` 暂停界面，进入原生 `cw shell`。退出 Shell 后自动恢复界面并刷新数据。实验终端适合只读排查，正式修改、构建和验证应通过 Run 完成，才能关联评分记录。
- `Ctrl+C` 依次按当前状态关闭弹窗、停止活动 Run、清空草稿或退出。`Ctrl+Q` 或 `/quit` 在有活动 Run 时会询问：`d` 保留远端运行并退出，`s` 请求停止后退出，`Esc` 返回。
- 所有文件视图均为只读。界面会在本地拦截 `/new`，避免重置工作区、丢失 `.eva_history` 和历史会话。
- 为避免大型提交拖慢终端，差异面板最多显示 1 MiB，超出时会在末尾提示。完整内容可用 `git -C ./course-review show --stat --patch HEAD` 查看。

---

## 接入 Orca / 其他 Coding Agent

`install.sh` 默认已将 [SKILL.md](SKILL.md) 安装到 `~/.agents/skills/cw-cli/SKILL.md`。你也可以手动复制或软链接到对应 Agent 的 skills 目录：

```bash
mkdir -p ~/.agents/skills/cw-cli
cp SKILL.md ~/.agents/skills/cw-cli/SKILL.md
```

推荐的 Agent 协作闭环：

1. **只读本地镜像**：让 Orca / Codex / Claude / Antigravity 阅读 `./course-review` 源码与 `git log -p`，分析问题并起草精确指令（不直接改本地镜像文件）。
2. **线上 Harness 执行**：通过 `cw run --json --stdin < task.md` 将指令提交到 Courseworks 服务端执行，自动刷新本地镜像并拿到 `run_id`。
3. **同 Run 留痕验证**：用同一 `run_id` 执行 `cw build "$run_id" --json` 与 `cw smoke "$run_id" --json`，将构建与 QEMU 冒烟结果正式写入服务端评估历史。

---

## 评分历史保留机制说明

- **`cw run`**：向 `POST /api/agent/runs` 提交 `work` 模式任务，由服务端创建 `AgentRun`、记录完整 `TraceEvent` 并在所有文件修改事件中绑定真实 `runId`。附件先经暂存接口上传再关联至本次 Run。
- **`cw build` / `cw smoke`**：调用指定 Run 的 `build` 与 `qemu-smoke` 接口，服务端持久化 `BuildRun` / `QemuSmokeRun` 并刷新 `.eva_history/session-history.md`（`smoke` 需在同一 Run 构建成功后执行）。
- **单向镜像保护**：故意不提供 `push` / `import` 覆盖命令，也不提供会清空工作区与旧归档的 `/new` 会话重置命令，防止误操作破坏评分记录。
- **OS Lab 说明**：`cw shell` / `cw lab-exec` 属于独立的实验终端通道，其内部命令不会绑定 `AgentRun`，适合只读调试、查看日志或手动交互；正式提交的代码改动与验证请始终走 `cw run` + `cw build` + `cw smoke`。

---

## 全局选项与凭据安全

全局选项可放在子命令之前或之后：

| 选项 | 说明 |
| --- | --- |
| `--url <BASE_URL>` | 覆盖 `CW_URL` 与已保存的服务器地址 |
| `--token <JWT>` | 覆盖 `CW_TOKEN` 与已保存的令牌（脚本中建议优先用环境变量 `CW_TOKEN`，避免令牌暴露在进程参数中） |
| `--config <PATH>` | 指定配置文件路径（Linux 默认 `~/.config/cw-cli/config.json`，多账号可用不同配置文件隔离） |
| `--json` | 将结构化 JSON 写入 `stdout`，所有提示、错误与实时 Trace 输出到 `stderr` |

`cw login` 仅保存服务器地址、JWT、账号元信息和镜像路径，**绝不保存明文密码**；在 Unix 系统上使用原子写入并将文件权限设为 `0600`。支持交互隐藏输入密码或通过 `--password-stdin` 传入。

`cw logout` 尝试通知服务端退出登录，并清除当前配置中的令牌、账号资料与 `last_run_id`，保留站点地址和镜像路径。即使令牌已过期或服务器不可达，也会清理本地登录信息并发出警告。`--json` 返回 `server_logout`、`local_cleared`、`config_removed` 和 `warning`。`cw logout --all` 会删除当前配置文件，保留本地镜像。命令无法清除父进程里的 `CW_TOKEN`，使用临时凭据时请留意配置隔离。

---

## 子命令速查

| 命令 | 说明 |
| --- | --- |
| `cw login --email EMAIL [--url URL] [--account-id ID]` | 登录并安全保存会话（多账号时支持选择 `accountId`） |
| `cw logout [--all]` | 退出登录，按需删除当前配置文件 |
| `cw doctor` | 检查站点、认证、工作区、AI、活动任务和本地镜像 |
| `cw tui [--mirror-dir DIR] [--poll-ms MS] [--refresh-secs SECS]` | 交互式终端，仅供人工操作，不支持 `--json` |
| `cw ai [status]` | 查看生效的模型、推理强度、班级策略及每日配额 |
| `cw ai profiles` | 列出个人配置及选中状态，密钥仅显示掩码 |
| `cw ai use PROFILE_ID` 或 `cw ai use --class` | 选择个人配置或班级提供的 AI 服务 |
| `cw ai effort LEVEL` | 调整当前个人配置的推理强度 |
| `cw ai test [--profile PROFILE_ID]` | 测试服务端访问 AI 服务的连通性并显示耗时 |
| `cw whoami [--init-workspace]` | 查看当前账号与工作区状态，可选初始化工作区 |
| `cw run [PROMPT \| --file PATH \| --stdin]` | 提交线上 Agent 任务并实时流式跟踪 Trace，结束后自动同步镜像 |
| `cw follow [RUN_ID] [--detach-on-interrupt]` | 跟进已有任务，输出与 `cw run` 相同的最终结果 |
| `cw runs [--limit N]` | 列出最近的运行记录（服务端最多返回 20 条，按最新排序） |
| `cw trace [RUN_ID]` | 查看指定 Run（默认最近一次）的详情与完整工具调用 Trace |
| `cw stop [RUN_ID]` | 请求服务端中止正在运行的任务（`cw run` 中按 `Ctrl+C` 也会自动调用） |
| `cw build [RUN_ID]` | 对指定 Run 触发服务端构建（失败返回非零退出码） |
| `cw smoke [RUN_ID]` | 对指定 Run 触发服务端 QEMU 冒烟测试（失败返回非零退出码） |
| `cw analyze build [ARTIFACT_ID] [--run RUN_ID]` | 调用服务端 AI 分析已有的构建日志 |
| `cw analyze smoke [ARTIFACT_ID] [--run RUN_ID]` | 调用服务端 AI 分析已有的 QEMU 冒烟输出 |
| `cw context` | 查看当前会话历史、上下文窗口占用与课程任务进度 |
| `cw compact` | 触发服务端会话上下文压缩（上下文接近上限时使用） |
| `cw checkpoints` | 列出服务端可用的工作区检查点 |
| `cw restore <CHECKPOINT_ID> [--yes]` | 恢复指定检查点（会替换服务端工作区，需交互确认或 `--yes`） |
| `cw tree` | 列出远端工作区文件树 |
| `cw cat <REMOTE_PATH>` | 读取远端单个文本文件内容 |
| `cw mirror [--dir DIR] [--no-commit] [--message MSG]` | 单向下载并安全同步本地只读 Git 镜像 |
| `cw shell` | 打开交互式 OS Lab Bash 终端（支持 raw mode 与窗口自适应，`exit` 或 `Ctrl+C` 退出） |
| `cw lab-exec <CMD> [--timeout 60]` | 在临时 OS Lab 容器中非交互执行一条 Bash 命令并透传真实退出码 |
| `cw vnc-proxy [--bind 127.0.0.1] [--port 5900] [--session-id ID]` | 将本地 TCP 端口转发到 OS Lab 二进制 VNC WebSocket，供原生 VNC 客户端连接 |

### 检查运行环境与 AI 配置

`cw doctor --json` 返回 `ok` 和 `checks` 数组，每项均有 `name`、`status`（`pass`、`warn` 或 `fail`）和 `detail`。`server_health` 不发送令牌，并记录请求耗时 `latency_ms`。仅当 `server_health`、`auth`、`workspace`、`ai_provider` 全部为 `pass` 时退出码为 0。班级当日剩余配额不超过上限的 10% 时，`ai_provider` 显示 `warn` 并返回非零退出码。`active_run` 与 `mirror` 的警告不影响退出码。检查不会初始化工作区、修改文件或发起 AI 请求测试。

```bash
cw ai --json
cw ai profiles
cw ai use "$profile_id"
cw ai effort high
cw ai test --profile "$profile_id"
```

`cw ai` 等同于 `cw ai status`。JSON 中的 `settings` 展示生效模型、`reasoningEffortOptions`、上下文窗口与脱敏密钥。`classProvider.assignment` 下的 `enforced` 表示是否强制使用班级服务，`quotaStatus` 记录当日已用、上限、剩余量和日期。没有班级配置或配额时，相应值可能为 `null`。

`cw ai effort` 接受 `default`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max`。当前 AES 的读接口返回实际生效的服务，写接口只更新个人配置。班级服务生效时，CLI 会拒绝将其地址写入个人配置。该版本 AES 会把除 `low`、`high` 以外的请求保存为 `medium`，再按模型能力调整，以服务端返回值为准。`cw ai test` 不带参数时，当前 AES 测试选中的个人配置，可能无法测试班级服务。`latencyMs` 为 CLI 测得的往返耗时。

### 精确选区、断线续看与分析

```bash
cw run '检查这段初始化逻辑。' --selection src/main.c:10-45
cw follow --detach-on-interrupt --poll-ms 1000
cw follow "$run_id" --no-mirror --json
cw analyze build --run "$run_id"
cw analyze smoke "$smoke_artifact_id" --json
```

- `--selection PATH:START[-END]` 读取远端文本，行号从 1 开始，包含首尾两行。`src/main.c:12` 只选第 12 行。越界或超过 6,000 个 UTF-16 代码单元时会在上传附件和提交任务前报错，请缩小选区。
- `cw follow` 不会新建 Run。省略 ID 时先查找活动任务，再用 `last_run_id`，最后取服务端最近一次记录。跟进成功后会记住 ID。`run` 与 `follow` 共用 `--poll-ms`（默认 1000）、`--mirror-dir DIR` 和 `--no-mirror`，完成后输出 Markdown 或包含 `run`、`trace` 与可选 `mirror` 的 JSON。
- 跟踪期间按 Ctrl+C 会请求服务端停止对应任务并以 130 退出。若只需离开本地观察，请用 `cw follow --detach-on-interrupt`，Ctrl+C 时仍以 130 退出，远端继续。中断 `build` 或 `smoke` 只会停止本地等待，请先用 `cw trace RUN_ID` 核对服务端结果。镜像开始替换本地文件后会完成本轮同步，避免清单和 Git 状态不一致。
- `cw analyze` 的位置参数是构建或冒烟记录的 ID，不能与 `--run` 同用。省略记录 ID 时取指定 Run 的最新同类记录，未指定 Run 时依次使用 `last_run_id` 和服务端最近记录。分析会使用 AI 并写入原 Run 的 Trace，普通模式输出 `analysisMarkdown`，`--json` 返回完整服务端结果。分析不会重新构建或启动 QEMU。

### 自动化脚本示例

```bash
set -euo pipefail
cw run --file task.md --attach screenshot.png --open-file src/main.c src/boot.c \
  --poll-ms 1000 --json > run.json
run_id=$(jq -er '.run.id' run.json)
cw build "$run_id" --json
cw smoke "$run_id" --json
```

### 镜像安全与 OS Lab 细节

- **ZIP 防护**：`cw mirror` 流式下载 `export.zip` 到临时目录，严格拦截符号链接、绝对路径与 `..` 路径穿越（zip-slip），跳过受保护的 `.git/` 与 `.cw/`，通过 `.cw/` 清单精确清理远端已删除文件。
- **VNC 前置条件**：服务端 `/lab/open` 默认拉起 Bash 容器，使用 `cw vnc-proxy` 前需先在对应实验会话内启动带图形/VNC 监听的 QEMU 进程；默认仅绑定 `127.0.0.1`。
- **容器清理**：所有 OS Lab 命令均维护 `presence` WebSocket 心跳，退出时自动关闭自身创建的 Shell 并发送 `{"type":"exit"}` 释放服务端容器资源。

---

## 本地开发与测试

测试套件基于本地 `axum` HTTP/WebSocket Mock 服务器运行，无需连接真实 Courseworks 服务器：

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
./target/release/cw --help
./target/release/cw tui --help
```

Agent 工作流规范详见 [SKILL.md](SKILL.md)。
