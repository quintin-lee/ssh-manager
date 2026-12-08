# SSH Manager (`sshm`) Rust 重构设计文档

## 1. 背景与目标

### 1.1 动机
当前 `ssh-manager`（v0.5.5）由 `Bash 4.2+`（[bin/sshm.sh](file:///data/home/quintin/workspace/source/shell/ssh-manager/bin/sshm.sh)、`lib/*.sh`）与 `expect`（[lib/ssh_connect.tcl](file:///data/home/quintin/workspace/source/shell/ssh-manager/lib/ssh_connect.tcl)）构成，存在以下固有瓶颈：
- **运行时强依赖多**：强制依赖 `bash >= 4.2`（macOS 默认仅有 3.2）、`expect`、`sed`、`awk`、`ping`、`base64`。
- **可维护性与性能受限**：纯 Bash 实现的 YAML 解析器（`lib/yaml_parser.sh`）依赖正则逐行匹配、难以安全扩展嵌套字段；TUI 渲染与异步任务管理（`lib/tui.sh`，1200+ 行）基于临时文件轮询与子进程调度。
- **核心运维能力缺口**：缺乏跳板机（`ProxyJump`）原生支持；仅依赖 ICMP `ping` 探测在线状态，在禁 ICMP 的云主机/跳板环境中易误判。

### 1.2 目标（Goals）
1. **单二进制零外部运行依赖**：使用纯 Rust 技术栈重写 `sshm`，不依赖 `bash`、`expect`、系统 `ssh` 客户端或外部 `ping` 二进制。
2. **配置与 CLI 严格向后兼容**：100% 兼容现有 `config.yaml` 路径优先级、字段格式、密码环境变量引用、备份与 `600` 权限管理、全部 CLI 参数与 JSON/Text 输出，以及退出码约定（`0–6`）。
3. **TUI 交互与视觉体验对齐**：使用 `ratatui` + `crossterm` 复刻并提升当前圆角卡片 UI、12 套主题、CJK 宽度对齐、实时过滤（含 `#tag`）、排序、增删改查、撤销删除、导入导出与连接历史。
4. **内置核心新特性**：
   - **纯 Rust 跳板机（Jump Host）**：支持引用已有节点或内联目标进行单跳/多跳链式连接（`direct-tcpip` 隧道），并在 SSH config 导入/导出中双向支持 `ProxyJump`。
   - **异步 TCP 端口探活**：默认通过异步 TCP 握手检测 `host:port` 可达性，替代单纯依赖 ICMP `ping`。

### 1.3 非目标（Non-Goals）与反目标（Anti-Goals）
- **非目标（本阶段不做）**：
  - SFTP/SCP 图形化文件传输界面、多窗格分屏终端、分组批量命令编排（`sshm exec`）留待后续版本扩展。
  - 完整解析 `~/.ssh/config` 的所有高级指令（如 `ProxyCommand`、`Match`、`Include`、`ControlMaster`）；`--import-ssh-config` 保持对 `Host`/`HostName`/`Port`/`User`/`IdentityFile` 的支持并新增 `ProxyJump`。
- **反目标（必须避免）**：
  - 不破坏用户现有的 `config.yaml` 格式或强制要求迁移配置文件。
  - 不在错误提示、日志或 `--list --format json` 输出中泄露明文密码或私钥口令。
  - 在过渡期完成验证前，不破坏原有包分发目录结构和补全脚本路径。

---

## 2. 技术方案对比与选型

在明确“兼容现有配置与 CLI 行为，并纳入跳板机与 TCP 探活”的前提下，评估了以下两条可行路线：

| 维度 | 方案一：Rust 外壳 + PTY 托管系统 `ssh` | 方案二：纯 Rust 全栈方案（`russh` + `ratatui`）（**已选定**） |
|------|---------------------------------------|-------------------------------------------------------------|
| 运行时依赖 | 仍需目标机安装 OpenSSH `ssh` 客户端 | **零外部二进制依赖**，单静态/原生二进制即可运行 |
| SSH 协议与认证 | 复用系统 `ssh`、Agent、`~/.ssh/config` | 由 `russh` + `ssh-key` 实现密码、私钥/口令、Agent 与 `known_hosts` |
| 跳板机实现 | 拼接 `ssh -J` 参数 | 基于 `russh` 会话的 `channel_open_direct_tcpip` 链式隧道 |
| 安全与跨平台 | Linux/macOS 一致，但受宿主 `ssh` 版本影响 | 密码全程留存在 Rust 进程内存，不经过子进程环境变量或命令行 |
| 测试复杂度 | 可直接复用 mock `ssh` 二进制的 Bats 测试 | 需在 Rust 测试中内嵌 `russh::server` Mock 服务完成全链路验证 |

用户已确定采用 **方案二（纯 Rust 全栈方案）**，核心追求单二进制自包含交付能力与纯 Rust 生态的长期扩展性（为未来连接池、批量执行、SFTP 等奠定底座）。

---

## 3. 约束条件

### 3.1 配置文件兼容性
- **目标运行平台**：严格限定 **Linux 与 macOS（Unix）**，不纳入 Windows 支持。
- **路径解析优先级**（与 [lib/config.sh](file:///data/home/quintin/workspace/source/shell/ssh-manager/lib/config.sh) 完全一致）：
  1. `--config <path>`
  2. `SSH_MANAGER_CONFIG` 环境变量
  3. `~/.config/ssh-manager/config.yaml`
  4. `/etc/ssh-manager/config.yaml`（非显式指定且落在此路径时，尝试复制到用户目录并设 `600`，否则只读模式运行）
  5. `./config.yaml`
- **默认创建、注释保留与权限**：
  - 与现有一致：`--validate` 在配置文件缺失时**不自动创建**，直接报错退出（exit 1）；正常运行时若不存在则初始化仅含 `nodes:` 的文件并设置 `chmod 600`。
  - **注释与排版保留**：TUI 增删改（`a` / `e` / `d` / `u`）及 `--import-ssh-config` 写回 `config.yaml` 时，**必须保留用户手写的 `#` 注释、空行与既有排版格式**（不可使用 `serde_yaml::to_string` 全量重写文件，而应采用节点块级精确插删/替换，延续并升级 [lib/yaml_ops.sh](file:///data/home/quintin/workspace/source/shell/ssh-manager/lib/yaml_ops.sh) 的机制；Base64/文件导入整体覆盖场景除外）。
  - 每次写入配置前自动生成 `<config>.bak.<unix_ts>`（权限 `600`），并只保留最近 5 个备份。
- **YAML Schema 兼容性**：
  - 原有 9 字段完全兼容：`name`、`group`（默认 `"Default"`）、`host`、`port`（默认 `22`）、`user`（默认 `"root"`）、`type`（`pass` | `key`，默认 `pass`）、`pass`、`keypath`、`tags`。
  - 容忍旧配置文件中 `nodes:` 为空（`null`）、省略默认值字段（如缺少 `group`、`port`、`user`、`type`、`tags`、`keypath`）以及引号/转义/行尾空白。
  - 新增可选字段（不写或为空时不强制输出，保持旧文件整洁）：
    - `jump`: 可选字符串，支持逗号分隔多跳；**不带 `@`/`:` 且非 IP 字面量的纯字符串一律视为对已配置节点 `name` 的引用**，内联目标须写成 `user@host`、`host:port` 或 IP 地址。
    - `probe`: 可选枚举 `tcp` | `none` | `icmp`（默认策略见 5.3；为保持零外部依赖，历史配置中的 `icmp` 自动降级等效为 `tcp`）。

### 3.2 CLI 行为与退出码兼容性
完整保留 [bin/sshm.sh](file:///data/home/quintin/workspace/source/shell/ssh-manager/bin/sshm.sh) 的所有参数与行为：
- `sshm`：进入交互式 TUI。
- `sshm <keyword>`：大小写不敏感匹配（支持 `#tag`），`0` 条退出 1，`1` 条直接连接，`>1` 条打印匹配列表并退出 1。
- `--help` / `-h`、`--version` / `-v`（输出 `SSH Manager v<VERSION>`，版本内嵌自 `VERSION` 文件）。
- `--config <path>`：任意位置生效，缺失参数退出 1。
- `--validate`：不自动创建文件，检查存在性、可读性、`nodes:` 顶层结构及字段合法性。允许省略有默认值的字段（`group`/`port`/`user`/`type`/`pass`/`keypath`/`tags`）及空 `nodes:`，且不要求 `keypath` 磁盘文件或 `(env:VAR)` 环境变量在校验时已就绪；严格校验端口范围 `1..=65535`、`type`（`pass|key`）、`probe`（`tcp|icmp|none`），以及 `jump` 引用存在性、重名歧义与环检测。合法输出包含 `配置有效: N 个节点` 并退出 0，否则退出 1。
- `--list [--format text|json]`：
  - `text`：`[id] name (host:port) [group] [type] [tags:...]`（有 `jump` 时可附带标记或保持兼容性）。
  - `json`：保持现有字段 `id`、`name`、`group`、`host`、`port`、`type`、`tags` 不变；若节点配置了 `jump`，可追加可选字段 `"jump"`（消费方按 JSON 对象读取不影响旧字段）。
- `--import-ssh-config [path]`：默认读取 `~/.ssh/config`，继承 `Host *` 的 `Port`/`User`/`IdentityFile`/`ProxyJump`，跳过通配符主机与同名重复节点，写入前自动备份。
- `--export-ssh-config`：输出标准 SSH config 格式（含 `Host`、`HostName`、`Port`、`User`、`IdentityFile`、`ProxyJump`（如有）、`# Group: ...`）。
- **连接退出码约定**（对齐 [lib/ssh_connect.tcl](file:///data/home/quintin/workspace/source/shell/ssh-manager/lib/ssh_connect.tcl)）：
  - `0`：正常结束会话（包含远端返回 0）
  - `1`：连接超时 / 一般连接失败
  - `2`：认证失败（密码错误 / 私钥口令错误 / Permission denied）
  - `3`：连接被拒绝（Connection refused）
  - `4`：主机不可达（No route to host / Network unreachable）
  - `5`：主机密钥验证失败（Host key verification failed / mismatch）
  - `6`：DNS 解析失败（Could not resolve hostname）
  - 若远程 shell 返回非零退出码（且不属于上述连接阶段错误），透传或按约定返回。

### 3.3 辅助数据文件兼容
- **连接历史**：沿用 `~/.cache/ssh-manager-history`（格式 `name|host|epoch_ts`，去重并保留最近 20 条）。
- **主题持久化**：兼容现有主题配置文件路径与主题名称（12 套主题：`dark`、`light`、`ocean`、`sunset`、`forest`、`monokai`、`nord`、`dracula`、`gruvbox`、`tokyo-night`、`catppuccin`、`ayu`）。

---

## 4. 系统架构与模块划分

采用单 Crate 结构（`Cargo.toml` 位于仓库根目录），基于 `tokio` 异步运行时驱动网络、探活与终端事件循环：

```text
src/
├── main.rs            # 入口、CLI 分发、全局 panic/终端恢复守卫
├── cli.rs             # clap 参数定义（严格兼容现有 flag 组合与任意顺序）
├── config/
│   ├── mod.rs         # 路径解析优先级、权限 600、备份轮转（最多 5 份）
│   ├── model.rs       # Config / Node / AuthType / ProbeMode 数据模型与校验
│   ├── writer.rs      # 块级精确修改/插删（保留原有 # 注释与排版格式）
│   └── secret.rs      # (env:VAR) / ${VAR} 解析、~ 路径展开
├── ssh/
│   ├── mod.rs         # 连接编排：直连与 Jump Chain 解析/防环
│   ├── client.rs      # russh ClientHandler（known_hosts 校验、keepalive）
│   ├── auth.rs        # 密码、私钥（含口令解密）与可选 SSH Agent 认证
│   ├── jump.rs        # 基于 channel_open_direct_tcpip 的跳板机隧道转发
│   └── pty.rs         # 终端 raw mode 切换、PTY 请求、stdin/stdout 透传与 SIGWINCH
├── probe/
│   └── mod.rs         # 异步后台 TCP 探活调度器（并发上限 16、TTL 30s 缓存）
├── import_export.rs   # SSH config 解析/导出、Base64 导入导出
├── history.rs         # ~/.cache/ssh-manager-history 读写
└── tui/
    ├── mod.rs         # TUI 主事件循环（alt-screen、100ms-500ms tick 刷新探活状态）
    ├── theme.rs       # 12 套主题色板定义与持久化
    ├── filter.rs      # 关键词 + #tag 过滤、匹配高亮索引、排序（group/name/status）
    ├── form.rs        # 添加/编辑节点表单状态机（含 jump/probe 字段）
    └── render.rs      # ratatui 圆角卡片绘制、CJK 宽度截断对齐、预览/帮助/历史/主题弹窗
```

### 核心选型依赖（由构建阶段锁定小版本）
- **异步运行时**：`tokio`（`full` 或精确按需开启 `rt-multi-thread`, `net`, `io-util`, `sync`, `time`, `signal`, `macros`）
- **纯 Rust SSH**：`russh` + `russh-keys`（或配合 `ssh-key` 处理现代 OpenSSH 私钥与 `known_hosts` 解析）
- **CLI 与序列化**：`clap`（derive）、`serde`、`serde_yaml`、`serde_json`、`base64`
- **TUI 与宽度**：`ratatui`、`crossterm`、`unicode-width`

---

## 5. 关键子系统设计

### 5.1 纯 Rust SSH 连接与错误码映射
1. **建立底层传输流**：
   - 无 `jump`：先做地址解析与 `TcpStream::connect`（超时 `10s`），将 `DNS 失败 -> 6`、`ConnectionRefused -> 3`、`HostUnreachable/NetworkUnreachable -> 4`、`TimedOut -> 1` 精确映射。
   - 有 `jump`：按跳板链顺序（详见 5.2）逐级打开 `direct-tcpip` 通道并建立下一跳 `russh` 会话。
2. **Host Key 校验（对齐 `StrictHostKeyChecking=accept-new`）**：
   - 读取 `~/.ssh/known_hosts`。
   - 未知主机：自动追加公钥记录到 `~/.ssh/known_hosts`（并确保目录/文件存在与权限安全）后放行。
   - 已有主机且公钥匹配：放行。
   - 已有主机但公钥不匹配：打印明确的安全告警（含主机与指纹）并以退出码 `5` 中止连接。
3. **认证流水线（含 `keyboard-interactive` 与 2FA）**：
   - `type = pass`：解析 `(env:VAR)` / `${VAR}` 后优先尝试 `authenticate_password`；若服务器禁用 `password` 而启用 PAM `keyboard-interactive`，或触发二次验证（2FA/OTP），自动切入 `authenticate_keyboard_interactive` 流程：首轮若提示为常规密码且已配置非空 `pass`，自动应答 `pass`，后续挑战（如 `Verification code:` / `OTP:`）或空密码/未导出环境变量场景则**挂起 TUI/提示用户交互输入**（跳板机连接阶段同样适用）；认证失败返回退出码 `2`。
   - `type = key`：展开 `~/` 并读取私钥；若私钥加密，优先使用节点 `pass`（解析环境变量后）解密，否则交互式提示输入口令；`keypath` 为空时可依次尝试 `SSH_AUTH_SOCK` Agent 及默认 `~/.ssh/id_ed25519` / `~/.ssh/id_rsa`。若远端在公钥认证后仍要求 `keyboard-interactive` 二次验证（partial auth / 2FA），继续进入交互式应答；全部失败返回退出码 `2`。
4. **交互式会话与终端保护**：
   - 在建立 `russh` session channel 后，发送 `request_pty`（读取当前终端尺寸 `crossterm::terminal::size()` 及 `TERM` 环境变量）并 `request_shell`。
   - 进入终端 raw mode，使用 `tokio::select!` 并发处理：
     - 本地 stdin 读取并写入 SSH channel；
     - SSH channel data/extended_data 输出到 stdout；
     - `SIGWINCH`（Unix）触发 `window_change`；
     - Keepalive（`ServerAliveInterval=30s`，连续 2 次超时断开）。
   - 使用 RAII Drop Guard 确保无论正常退出还是 panic/错误中断，必定恢复终端原始状态（退出 raw mode 并恢复光标/alt-screen）。

### 5.2 跳板机（Jump Host / `ProxyJump`）设计
- **配置表达与语法边界**：
  - 支持逗号分隔多跳：`jump: "jump-a,jump-b"`，从左到右依次穿透。
  - **节点引用 vs 内联目标判定规则**（严格区分，避免拼写错误被静默当作主机名）：
    - 包含 `@`、`:`（如 `ops@10.0.1.1:2222`、`bastion:2222`、`ops@bastion`）或本身为合法 IPv4/IPv6 字面量（如 `10.0.1.1`）→ 解析为**内联跳板目标**（缺省端口 `22`，缺省用户取当前节点 `user` 或当前系统用户，认证复用默认密钥 / Agent / 交互式提示）。
    - **纯字符串（不含 `@`、`:` 且非 IP 地址，如 `bastion-prod` 或 `jump.internal`）** → **一律视为对当前配置文件中已有节点 `name` 的引用**，复用其 `host`、`port`、`user`、`type`、`pass`、`keypath`（以及其自身的 `jump`）。若未找到对应节点，`--validate` 与连接均直接报错。
  - **重名节点处理**：为保持旧配置兼容性，未被 `jump` 引用的普通节点仍允许重名；但若某 `jump` 引用指向的 `name` 在配置中出现多次（存在歧义），`--validate` 与连接均报错拒绝，要求节点 `name` 唯一。
- **防环与校验**：
  - 连接前及 `--validate` 阶段构建跳板链（`Vec<JumpTarget>`），检测自引用或闭环引用（如 `A -> B -> A`），发现环路立即报错返回非零状态，不发起网络连接。
- **数据通路**：
  - 连接到第 1 跳跳板机并完成完整认证（含可能的 `keyboard-interactive`/2FA）后，调用 `session.channel_open_direct_tcpip(next_host, next_port, "127.0.0.1", 0)`，将返回的 `ChannelStream` 直接作为下一跳 `russh::client::connect_stream` 的底层字节流（支持任意级嵌套并正确保持端到端加密）。

### 5.3 异步 TCP 探活（Probe）设计
- **默认行为**：
  - 普通直连节点默认使用异步 TCP 探活（`tokio::net::TcpStream::connect` + `2s` 超时检测 `host:port`）。
  - 若节点配置了 `jump` 且未显式指定 `probe`：默认探测**第一跳跳板机的可达性**（若第一跳为节点引用则取该跳板节点的 `(host, port)`），避免对本机不可直连的内网目标 IP 产生误报红灯；若希望强制关闭或显式探测目标，可配置 `probe: none` 或 `probe: tcp`。
  - 历史配置中若存在 `probe: icmp`，自动按 `tcp` 处理以保持零外部 `ping` 依赖。
- **调度与缓存**：
  - 使用 `tokio::sync::Semaphore` 限制最大并发度为 `16`，避免在数百节点配置下耗尽文件描述符。
  - 维护内存缓存 `(host, port) -> (ProbeStatus, Instant)`，`TTL = 30s`；状态枚举为 `Checking`、`Up`、`Down`、`Disabled`（`probe: none` 时显示中性标识）。
  - 探活状态变化通过 `mpsc` 通道通知 TUI 主循环局部重绘，无需轮询临时文件。

### 5.4 TUI 与主题、宽度兼容
- 使用 `ratatui` + `crossterm`（`EnterAlternateScreen` / `LeaveAlternateScreen`）实现：
  - **12 套主题**：1:1 移植 [lib/tui.sh](file:///data/home/quintin/workspace/source/shell/ssh-manager/lib/tui.sh#L96-L110) 的 256 色色板定义与主题名称。
  - **CJK 排版**：使用 `unicode-width` 精确计算中文与 emoji 展示宽度，替代 Bash 手写字节宽度计算。
  - **按键兼容**：保留全部快捷键（`↑`/`↓`/`PgUp`/`PgDn`、`g`/`G`、`Enter`/`1-9`、直接输入过滤含 `#tag`、`ESC`/退格、`Ctrl+C` 清过滤回顶部、`a`/`e`/`d`/`u`/`p`/`s`/`r`/`t`/`x`/`i`/`h`/`q`），并在删除模式下保持红色高亮提示与 `u` 撤销缓冲。
  - **表单与预览**：在节点表单（`a` / `e`）及预览弹窗（`p`）中增加 `jump` 与 `probe` 可选字段，列表行或预览框清晰展示跳板链（如 `via bastion`）。

---

## 6. 迁移、测试与打包演进策略

### 6.1 仓库过渡策略
- 在重构实现期，直接在仓库根目录建立 Cargo 工程（`Cargo.toml`、`src/`、`tests/`），**暂不立刻删除** `bin/sshm.sh` 与 `lib/*.sh`，将其作为行为对照基线与参考。
- 当 Rust 版本通过全量功能、CLI 兼容、TUI 交互与 Mock SSH 集成测试后，在切换阶段统一：
  1. 更新 `scripts/package.sh`、`scripts/build_makeself.sh`、`scripts/install.sh`、`PKGBUILD`、`scripts/ci-check.sh` 与 `.github/workflows/`，编译发布 `target/release/sshm` 二进制；
  2. 发行版打包矩阵：Linux 覆盖 `x86_64` 与 `aarch64`（`.deb`/`.rpm`/Arch `PKGBUILD`，以及优先采用 `musl` 静态编译的 `.run` 与通用 `.tar.gz`），同时在 `release.yml` 发布 macOS（`x86_64` / `aarch64`）预编译压缩包；
  3. 移除安装包对 `expect`、`bash`、`sed`、`gawk`、`iputils-ping` 的强制运行时依赖（`Architecture` 从 `all`/`any`/`noarch` 改为对应原生架构）；
  4. 归档或清理原 `bin/sshm.sh`、`lib/` 与过时的 shellcheck/expect 专项测试。

### 6.2 多层测试验证体系
1. **Rust 单元测试**：覆盖配置路径解析、YAML 往返序列化（含特殊字符与旧格式兼容）、`(env:VAR)` 解析、跳板环路检测、`#tag` 过滤与排序、SSH config 双向转换、JSON 转义。
2. **Rust 嵌入式 Mock SSH 集成测试**：基于 `russh::server` 在测试进程内启动本地临时 SSH Server 与 Jump Bastion Server，端到端验证：
   - 正确密码登录与特殊字符密码；
   - 错误密码返回退出码 `2`；
   - 私钥 + passphrase 登录；
   - `known_hosts` 首次接受与密钥变更拒绝（退出码 `5`）；
   - 经过跳板机 `direct-tcpip` 转发访问目标节点；
   - TCP 端口拒绝返回退出码 `3`、超时返回 `1`、TCP 探活 Up/Down 状态切换。
3. **CLI 黑盒兼容测试（保留并改造 Bats 测试）**：将 `tests/test_cli.bats`、`tests/test_config_validation.bats`、`tests/test_import_export.bats` 中的被测入口切换指向编译出的 `sshm` 二进制，验证全部 CLI 输出与退出码与既有契约一致。

---

## 7. 留待构建阶段决定的细节
- 具体 crate 小版本号与 TLS/crypto 后端特性选择（如 `russh` 默认 `ring` vs `aws-lc-rs`，以 Linux/macOS 静态或低依赖编译顺利为优先）。
- TUI 卡片布局在不同终端尺寸下的具体列宽比例分配、滚动条绘制字符细节，以及表单输入框光标编辑实现方式。
- `cargo test` 内部模块拆分粒度与错误类型枚举组织。
