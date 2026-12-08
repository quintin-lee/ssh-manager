# SSH Manager (`sshm`) Rust 重构实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用纯 Rust 全栈（`russh` + `ratatui` + `clap` + `serde_yaml`）重构 `ssh-manager`，在 100% 兼容现有 `config.yaml` 与 CLI 行为的前提下，消除 `bash 4.2+`、`expect` 与系统 `ssh` 运行时依赖，并原生内置跳板机（`ProxyJump` / `direct-tcpip`）与异步 TCP 探活。

**Architecture:** 单 Cargo crate（`Cargo.toml` 位于仓库根目录，`src/` 下按配置、SSH、探活、导入导出、历史与 TUI 划分模块），以 `tokio` 驱动异步网络与 `russh` 会话/跳板转发，以块级精确修改（`src/config/writer.rs`）写回配置以保留用户注释与排版。过渡期先保留原有 `bin/sshm.sh` 作为对照，在最后任务统一切换测试、打包脚本与 CI。

**Tech Stack:** Rust (`2021` / `1.100+`), `tokio`, `russh`, `russh-keys`, `ssh-key`, `clap` (derive), `serde`, `serde_yaml`, `serde_json`, `ratatui`, `crossterm`, `unicode-width`, `base64`, `rpassword` (或原始终端输入), `tempfile` (dev).

**Spec:** [docs/superpowers/specs/2026-12-08-rust-rewrite-design.md](file:///data/home/quintin/workspace/source/shell/ssh-manager/docs/superpowers/specs/2026-12-08-rust-rewrite-design.md)

## Global Constraints

- **目标平台**：仅限 Linux 与 macOS（Unix-only），不纳入 Windows 支持。
- **零外部运行依赖**：`sshm` 二进制不得调用外部 `bash`、`expect`、`ssh`、`ping`、`sed`、`awk` 或 `base64`。
- **配置路径优先级**：`--config <path>` > `SSH_MANAGER_CONFIG` > `~/.config/ssh-manager/config.yaml` > `/etc/ssh-manager/config.yaml` > `./config.yaml`。
- **配置权限与备份**：写入时自动设为 `chmod 600`（Unix）；每次变更前生成 `<config>.bak.<unix_ts>`（`600`）并最多保留最近 5 份。
- **注释与排版保留**：TUI 增删改及 `--import-ssh-config` 写回 `config.yaml` 时必须保留已有 `#` 注释与空行排版。
- **`jump` 解析规则**：不含 `@`、`:` 且非 IP 字面量的纯字符串一律视为对已配置节点 `name` 的引用；重名节点被 `jump` 引用时 `--validate` 与连接均报错拒绝。
- **认证与退出码**：`russh` 必须支持 `password`、`publickey`（含口令与 `SSH_AUTH_SOCK`）及 `keyboard-interactive`/2FA 交互提示；连接退出码严格对齐 `0`（正常）、`1`（超时/通用失败）、`2`（认证失败）、`3`（连接拒绝）、`4`（主机不可达）、`5`（HostKey 校验失败）、`6`（DNS 解析失败）。
- **版本单一来源**：版本字符串从仓库根目录 `VERSION` 编译期嵌入，输出格式为 `SSH Manager v<VERSION>`。
- **TUI 与辅助文件**：保留 12 套主题名与色板、全部快捷键、`~/.cache/ssh-manager-history`（最多 20 条去重记录）。

## Review Focus

- **YAML 块级写入破坏注释或特殊字符转义**：当原文件含行尾注释、缩进注释、无末尾换行、CRLF 或节点字段包含 `"`、`\`、`:`、`#` 时，写入器仍须无损保留注释并保证结果可被 `serde_yaml` 正确反序列化（覆盖于 **Task 3**）。
- **`jump` 环路、歧义与 IPv6 内联边界**：自环 `A -> A`、多跳闭环 `A -> B -> A`、重名跳板引用、`[::1]:2222` 内联目标与拼写错误纯域名 `bastion-typo` 的区分（覆盖于 **Task 4**）。
- **配置文件缺失与 `/etc` 回退边界**：`--validate` 对缺失文件不得自动创建；正常模式对 `/etc/ssh-manager/config.yaml` 应尝试复制到用户目录或降级只读；CLI 参数顺序（`--format json --list` vs `--list --format json`）需一致（覆盖于 **Task 2 & Task 5**）。
- **`russh` `known_hosts` 与 `keyboard-interactive` 边界**：未知主机自动写入 `known_hosts`，密钥变更返回退出码 `5` 且不覆盖原记录；空密码/未设置 `(env:VAR)` 在交互模式提示输入、多轮 2FA 挑战在跳板链路中也能交互应答（覆盖于 **Task 6**）。
- **终端异常退出后的状态恢复**：TUI 或 SSH 交互连接中途报错、超时或收到信号退出时，必须通过 RAII Drop Guard 退出 raw mode 并离开 alternate screen（覆盖于 **Task 6 & Task 8**）。

---

## File Structure

| 文件路径 | 职责 |
|----------|------|
| `Cargo.toml`, `build.rs` | Crate 清单、依赖锁定与编译期读取 `VERSION` |
| `src/error.rs` | 统一错误类型与连接退出码枚举 `SshExitCode`（`0..=6`） |
| `src/config/mod.rs` | 5 级路径解析、`/etc` 复制/只读回退、`600` 权限、5 份备份轮转 |
| `src/config/model.rs` | `ConfigFile` / `Node` / `AuthType` / `ProbeMode` 模型、默认值与校验 |
| `src/config/secret.rs` | `(env:VAR)` / `${VAR}` 解析与 `~/` 路径展开 |
| `src/config/writer.rs` | 保留 `#` 注释与排版的块级 YAML 追加、替换与删除写入器 |
| `src/ssh/jump.rs` | `JumpTarget` 解析、重名歧义与环检测、多跳 `direct-tcpip` 隧道连接 |
| `src/ssh/client.rs` | `russh::client::Handler` 实现、`known_hosts` `accept-new` 校验与指纹冲突拒绝 |
| `src/ssh/auth.rs` | 密码、私钥/口令、`SSH_AUTH_SOCK` Agent 与 `keyboard-interactive`/2FA 交互流程 |
| `src/ssh/pty.rs` | Raw mode RAII 守卫、PTY 请求、stdin/stdout 透传与 `SIGWINCH` 尺寸同步 |
| `src/ssh/mod.rs` | 对外连接编排入口 `connect_node` 与错误→退出码映射 |
| `src/probe/mod.rs` | 并发上限 16、TTL 30s 的异步 TCP 探活调度器与 `mpsc` 通知 |
| `src/import_export.rs` | OpenSSH config（含 `ProxyJump`）双向转换与 Base64 导入导出 |
| `src/history.rs` | `~/.cache/ssh-manager-history` 读写与 20 条去重截断 |
| `src/cli.rs` | `clap` 参数解析与向后兼容校验 |
| `src/tui/theme.rs` | 12 套主题色板与持久化读写 |
| `src/tui/filter.rs` | 关键词 + `#tag` 过滤、高亮匹配索引、3 态排序（`group`/`name`/`status`） |
| `src/tui/form.rs` | 添加/编辑节点表单状态机（含 `jump` 与 `probe` 字段） |
| `src/tui/render.rs` | `ratatui` 圆角卡片、滚动条、`unicode-width` CJK 排版与各类弹窗 |
| `src/tui/mod.rs` | TUI 主事件循环、快捷键分发、`1-9` 直连、撤销删除缓冲与终端保护 |
| `src/main.rs` | CLI 分发、关键词直连、TUI 启动入口 |

---

### Task 1: Cargo Crate 初始化、退出码定义与版本嵌入

**Files:**
- Create: `Cargo.toml`, `build.rs`, `src/error.rs`, `src/main.rs`
- Modify: `.gitignore`
- Test: `src/error.rs`（`#[cfg(test)]`）

**Interfaces:**
- Consumes: `VERSION` 文件
- Produces:
  - `pub const VERSION: &str = env!("SSHM_VERSION");`
  - `pub enum SshExitCode { Success = 0, Timeout = 1, AuthFailed = 2, ConnectionRefused = 3, HostUnreachable = 4, HostKeyFailed = 5, DnsFailed = 6 }`
  - `pub enum AppError` with `pub fn exit_code(&self) -> i32`

- [ ] **Step 1: 创建最小 `Cargo.toml`、`build.rs` 与失败测试**

在 `Cargo.toml` 声明项目元信息（`name = "ssh-manager"`、`[[bin]] name = "sshm"`）及核心依赖（`tokio`、`russh`、`russh-keys`、`ssh-key`、`clap`、`serde`、`serde_yaml`、`serde_json`、`ratatui`、`crossterm`、`unicode-width`、`base64`、`thiserror`、`dirs`），在 `.gitignore` 追加 `target/`；在 `src/error.rs` 编写退出码映射单元测试 `test_exit_code_mapping` 与 `test_embedded_version_matches_file`。

- [ ] **Step 2: 运行测试确认初始编译/测试失败**

Run: `cargo test --lib error`
Expected: FAIL（`SshExitCode` 与 `AppError` 尚未实现）。

- [ ] **Step 3: 实现 `build.rs`、`src/error.rs` 与 `src/main.rs` 骨架**

`build.rs` 读取根目录 `VERSION` 并输出 `cargo:rustc-env=SSHM_VERSION=<trimmed>` 和 `cargo:rerun-if-changed=VERSION`。`src/error.rs` 实现 `SshExitCode`（`0..=6`）及 `AppError::exit_code(&self) -> i32`（同时映射 `std::io::ErrorKind` 如 `ConnectionRefused -> 3`、`TimedOut -> 1`、`HostUnreachable`/`NetworkUnreachable -> 4`）。

- [ ] **Step 4: 运行测试验证通过**

Run: `cargo test --lib error`
Expected: PASS（`2 passed`）。

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml build.rs src/error.rs src/main.rs .gitignore
git commit -m "chore: scaffold Rust crate, version embedding, and SSH exit code types"
```

---

### Task 2: 配置模型、5 级路径解析、权限/备份与密钥引用解析

**Files:**
- Create: `src/config/model.rs`, `src/config/secret.rs`, `src/config/mod.rs`
- Test: `tests/config_tests.rs`

**Interfaces:**
- Consumes: `crate::error::AppError`
- Produces:
  - `pub enum AuthType { Pass, Key }`
  - `pub enum ProbeMode { Tcp, Icmp, None }`（`ProbeMode::effective(&self, has_jump: bool) -> EffectiveProbe`）
  - `pub struct Node { pub name: String, pub group: String, pub host: String, pub port: u16, pub user: String, pub auth_type: AuthType, pub pass: String, pub keypath: String, pub tags: String, pub jump: Option<String>, pub probe: Option<ProbeMode> }`
  - `pub struct ConfigFile { pub nodes: Vec<Node> }`
  - `pub fn resolve_existing_config(cli_arg: Option<&Path>, env_val: Option<&str>, home: &Path, cwd: &Path) -> Option<PathBuf>`
  - `pub fn init_config(cli_arg: Option<&Path>, env_val: Option<&str>, home: &Path, cwd: &Path) -> Result<ResolvedConfig, AppError>`
  - `pub fn parse_config_str(yaml: &str) -> Result<ConfigFile, AppError>`
  - `pub fn validate_config(cfg: &ConfigFile) -> Result<(), AppError>`（在 Task 2 校验字段合法性，Task 4 接入跳板引用与环路校验）
  - `pub fn backup_config(path: &Path) -> Result<(), AppError>`
  - `pub fn enforce_permissions_600(path: &Path) -> Result<PermissionNote, AppError>`
  - `pub fn resolve_password(raw: &str, lookup: impl Fn(&str) -> Option<String>) -> SecretResult`
  - `pub fn expand_tilde(path: &str, home: &Path) -> PathBuf`

- [ ] **Step 1: 编写覆盖全部约束与边界的集成测试 `tests/config_tests.rs`**

编写以下测试（全部使用临时目录，不依赖真实 `$HOME`）：
- `test_config_priority_chain`：验证 `--config` > `SSH_MANAGER_CONFIG` > `~/.config/ssh-manager/config.yaml` > `/etc/...` > `./config.yaml`。
- `test_validate_does_not_create_missing_file` & `test_init_creates_default_with_600_perms`。
- `test_parse_legacy_omitted_fields_and_null_nodes`：空文件、`nodes:`（`null`）、省略 `group`/`port`/`user`/`type`/`tags` 均可解析为正确默认值并校验通过；不检查 `keypath` 磁盘存在性或环境变量是否存在。
- `test_invalid_port_and_type_rejected`：`port: 0` / `port: 70000` / `type: token` 返回错误。
- `test_backup_rotates_to_max_5`：连续备份 7 次只保留最新 5 份 `.bak.*`，且备份权限为 `0o600`。
- `test_resolve_password_env_variants_and_tilde`：验证 `(env:VAR)`、`${VAR}`、未设置告警标记以及 `~` / `~/key` 展开。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --test config_tests`
Expected: FAIL（模块未创建）。

- [ ] **Step 3: 实现 `src/config/model.rs`、`src/config/secret.rs` 与 `src/config/mod.rs`**

使用 `serde_yaml` 反序列化，通过 `#[serde(default = ...)]` 为 `group`（`"Default"`）、`port`（`22`）、`user`（`"root"`）、`type`（`AuthType::Pass`）等赋默认值；将 `nodes: null` 反序列化为空 `Vec`；当输入完全为空白或缺少顶层 `nodes` 键时提供明确的 `MissingNodesHeader` 错误供 `--validate` 输出中文提示（包含 `"缺少 nodes: 头部"`）。用 `std::os::unix::fs::PermissionsExt` 设置 `0o600` 并保留 `/etc` 复制到用户目录及只读降级逻辑。

- [ ] **Step 4: 运行测试验证通过**

Run: `cargo test --test config_tests`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/config/mod.rs src/config/model.rs src/config/secret.rs tests/config_tests.rs
git commit -m "feat(config): add config path resolution, YAML model validation, backups, and secret helpers"
```

---

### Task 3: 保留注释与排版的块级 YAML 写入器 (`writer.rs`)

**Files:**
- Create: `src/config/writer.rs`
- Modify: `src/config/mod.rs`
- Test: `tests/yaml_writer_tests.rs`

**Interfaces:**
- Consumes: `crate::config::model::Node`, `crate::config::model::parse_config_str`
- Produces:
  - `pub fn format_yaml_scalar(val: &str) -> String`
  - `pub fn render_node_block(node: &Node) -> String`
  - `pub fn append_node_preserving_comments(content: &str, node: &Node) -> String`
  - `pub fn replace_node_preserving_comments(content: &str, one_based_id: usize, node: &Node) -> Result<String, AppError>`
  - `pub fn delete_node_preserving_comments(content: &str, one_based_id: usize) -> Result<String, AppError>`

- [ ] **Step 1: 编写测试 `tests/yaml_writer_tests.rs`（含 Review Focus 边界用例）**

编写测试覆盖：
- `test_append_node_without_trailing_newline_and_preserves_comments`：头部/尾部 `#` 注释及空白保留，无末尾 `\n` 时正确换行追加。
- `test_delete_node_preserves_other_comments_and_collapses_extra_blanks`：删除第 2 个节点时保留第 1、3 节点间的注释与格式。
- `test_replace_node_preserves_surrounding_comments_and_adds_jump_probe`：编辑节点时只替换目标节点块（支持 `jump` / `probe` 字段），不破坏前后的 `#` 注释与缩进注释。
- `test_special_chars_roundtrip_through_serde_yaml`：节点包含 `"`、`\`、`:`、`#`、中文与 `\r\n` 行尾时的序列化与 `parse_config_str` 往返一致性。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --test yaml_writer_tests`
Expected: FAIL。

- [ ] **Step 3: 实现 `src/config/writer.rs`**

识别以 `^\s*-\s*name:` 开头的节点块边界（参考 [lib/yaml_ops.sh](file:///data/home/quintin/workspace/source/shell/ssh-manager/lib/yaml_ops.sh) 的节点起止判断，遇到下一个 `- name:` 或非缩进非空非 `#` 顶层键结束），对目标范围做整块替换或移除；仅当 `jump` / `probe` 为 `Some` 时输出对应字段以保持旧格式简洁；标量序列化统一转义并安全加引号，确保与 `serde_yaml` 100% 互通。

- [ ] **Step 4: 运行测试验证通过**

Run: `cargo test --test yaml_writer_tests`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/config/writer.rs src/config/mod.rs tests/yaml_writer_tests.rs
git commit -m "feat(config): add comment-preserving block-level YAML writer"
```

---

### Task 4: Jump 跳板图解析、环路校验与 SSH Config / Base64 导入导出

**Files:**
- Create: `src/ssh/jump.rs`（先实现目标解析、校验与图构建）, `src/import_export.rs`
- Modify: `src/config/model.rs`（在 `validate_config` 中接入 `validate_jump_graph`）
- Test: `tests/jump_and_import_tests.rs`

**Interfaces:**
- Consumes: `crate::config::model::{ConfigFile, Node}`
- Produces:
  - `pub enum JumpSpec { NodeRef(String), Inline { user: Option<String>, host: String, port: u16 } }`
  - `pub fn parse_jump_list(raw: &str) -> Result<Vec<JumpSpec>, AppError>`
  - `pub fn resolve_jump_chain(cfg: &ConfigFile, node: &Node) -> Result<Vec<ResolvedHop>, AppError>`
  - `pub fn validate_jump_graph(cfg: &ConfigFile) -> Result<(), AppError>`
  - `pub fn import_ssh_config_str(ssh_cfg: &str, existing: &ConfigFile) -> (Vec<Node>, usize /* skipped */)`
  - `pub fn export_ssh_config_str(cfg: &ConfigFile) -> String`
  - `pub fn encode_config_base64(raw: &str) -> String` & `pub fn decode_config_base64(input: &str) -> Result<String, AppError>`

- [ ] **Step 1: 编写测试 `tests/jump_and_import_tests.rs`**

编写测试覆盖：
- `test_jump_spec_bare_string_is_strictly_node_ref`：`bastion`、`jump.internal` 解析为 `NodeRef`；未定义时 `validate_jump_graph` 报错。
- `test_jump_spec_inline_formats_including_ipv4_and_ipv6`：`ops@10.0.1.1:2222`、`10.0.1.1`、`[::1]:2222`、`ops@[2001:db8::1]` 解析为 `Inline`。
- `test_jump_cycle_detection_and_duplicate_name_ambiguity`：自环 `A -> A`、交叉环 `A -> B -> A` 报错；无 `jump` 引用时允许重名节点，有 `jump` 引用重名节点时报错拒绝。
- `test_import_ssh_config_inherits_host_star_and_proxyjump`：复刻 [tests/test_cli.bats](file:///data/home/quintin/workspace/source/shell/ssh-manager/tests/test_cli.bats#L64-L101) 与 [tests/test_features.bats](file:///data/home/quintin/workspace/source/shell/ssh-manager/tests/test_features.bats#L82-L115) 语义，并支持 `ProxyJump` 字段导入与 `--export-ssh-config` 导出。
- `test_base64_roundtrip_and_invalid_input`：编码解码往返与非法 Base64 报错。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --test jump_and_import_tests`
Expected: FAIL。

- [ ] **Step 3: 实现 `src/ssh/jump.rs`（图解析与校验部分）及 `src/import_export.rs`**

按 [docs/superpowers/specs/2026-12-08-rust-rewrite-design.md](file:///data/home/quintin/workspace/source/shell/ssh-manager/docs/superpowers/specs/2026-12-08-rust-rewrite-design.md#L158-L170) 的判定规则实现 `parse_jump_list`、DFS 环检测与 `import_ssh_config_str` / `export_ssh_config_str`。

- [ ] **Step 4: 运行测试验证通过**

Run: `cargo test --test jump_and_import_tests`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/ssh/jump.rs src/import_export.rs src/config/model.rs tests/jump_and_import_tests.rs
git commit -m "feat(jump,import): add ProxyJump chain validation and SSH config/Base64 import-export"
```

---

### Task 5: CLI 参数解析、连接历史记录与非交互命令完整对齐

**Files:**
- Create: `src/cli.rs`, `src/history.rs`
- Modify: `src/main.rs`
- Test: `tests/cli_compat.rs`

**Interfaces:**
- Consumes: `crate::config::*`, `crate::config::writer::append_node_preserving_comments`, `crate::import_export::*`, `crate::error::VERSION`
- Produces:
  - `pub struct CliArgs`（严格兼容 `--help/-h`、`--version/-v`、`--config <path>`、`--validate`、`--import-ssh-config [path]`、`--export-ssh-config`、`--list`、`--format text|json`、`keyword: Option<String>`）
  - `pub fn record_connection(history_path: &Path, name: &str, host: &str, ts: i64) -> Result<(), AppError>`
  - `pub fn load_recent_connections(history_path: &Path, limit: usize) -> Vec<HistoryEntry>`

- [ ] **Step 1: 编写 CLI 黑盒兼容性集成测试 `tests/cli_compat.rs`**

通过 `std::process::Command::new(env!("CARGO_BIN_EXE_sshm"))` 测试：
- `--version` / `-v` 输出 `SSH Manager v<VERSION>`；`--help` / `-h` 退出 0；未知参数 `--unknown` 退出 1；`--config` 缺参退出 1。
- `--format json --list` 与 `--list --format json` 均输出合法转义 JSON 数组（含 `"id"`、`"name"`、`"group"`、`"host"`、`"port"`、`"type"`、`"tags"`，有 `jump` 时附带 `"jump"`）；`--format xml` 退出 1。
- `--validate` 对有效配置退出 0 并输出 `配置有效: N 个节点`；对缺失文件不自动创建且退出 1 并输出 `配置文件不存在`；对缺少 `nodes:` 头退出 1 并输出 `缺少 nodes: 头部`；对有环 `jump` 退出 1。
- `--import-ssh-config`（保留现有注释并跳过重复节点）与 `--export-ssh-config`（含 `ProxyJump`）。
- 历史记录 `record_connection` 去重及最多保留 20 条、`load_recent_connections` 倒序返回最近 10 条。
- 关键词匹配 `0` 条退出 1、`>1` 条列出候选并退出 1（`1` 条连接的端到端行为在 Task 6 测试）。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --test cli_compat`
Expected: FAIL。

- [ ] **Step 3: 实现 `src/cli.rs`、`src/history.rs` 与 `src/main.rs` CLI 分发**

使用 `clap` 匹配原有全部参数与任意顺序（注意 `--import-ssh-config` 可选路径参数：无后续位置参数或下一个以 `-` 开头时默认 `~/.ssh/config`，支持 `sshm --import-ssh-config --config ...` 与 `sshm --import-ssh-config path` 两种写法，并禁用自动将 `--version` 改写为非精确文本，确保与 `SSH Manager v<VERSION>` 100% 一致）。

- [ ] **Step 4: 运行测试验证通过**

Run: `cargo test --test cli_compat`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/cli.rs src/history.rs src/main.rs tests/cli_compat.rs
git commit -m "feat(cli): implement compatible CLI flags, JSON/text list, validate, and connection history"
```

---

### Task 6: 纯 Rust `russh` 连接引擎（认证、`known_hosts`、2FA、Jump 隧道与 PTY）

**Files:**
- Create: `src/ssh/mod.rs`, `src/ssh/client.rs`, `src/ssh/auth.rs`, `src/ssh/pty.rs`
- Modify: `src/ssh/jump.rs`（增加异步 `connect_session_chain`）, `src/main.rs`（接入 `sshm <keyword>` 单结果直连）
- Test: `tests/ssh_mock_integration.rs`

**Interfaces:**
- Consumes: `crate::config::{Node, ResolvedConfig}`, `crate::ssh::jump::resolve_jump_chain`, `crate::error::{AppError, SshExitCode}`
- Produces:
  - `pub trait InteractionPrompt: Send + Sync`（用于提示私钥口令、空密码、2FA/OTP 验证码，CLI 模式从 `/dev/tty`/stdin 隐藏回显读取，TUI 模式先挂起 alt-screen/raw mode 再提示）
  - `pub async fn connect_node(cfg: &ConfigFile, node: &Node, known_hosts_path: &Path, prompter: &dyn InteractionPrompt) -> Result<i32, AppError>`

- [ ] **Step 1: 编写内嵌 Mock `russh::server` 集成测试 `tests/ssh_mock_integration.rs`**

在测试内部启动临时 `russh::server::Server`（绑定 `127.0.0.1:0`），编写测试验证：
- `test_password_auth_with_special_chars_succeeds`（密码含 `p$ss[1]"2\`）；
- `test_wrong_password_returns_exit_code_2`；
- `test_public_key_with_passphrase_succeeds`；
- `test_keyboard_interactive_and_2fa_prompt_succeeds`（首轮密码由 `pass` 自动应答，第二轮 `OTP` 挑战调用 `InteractionPrompt`）；
- `test_known_hosts_accept_new_and_mismatch_returns_5`（首次自动写入临时 `known_hosts`；更换服务端公钥后再次连接返回退出码 `5` 且不覆盖原记录）；
- `test_jump_host_direct_tcpip_forwarding`（`client -> bastion mock -> target mock`，验证数据转发与交互命令回显）；
- `test_connection_refused_returns_3` & `test_connect_timeout_returns_1`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --test ssh_mock_integration`
Expected: FAIL。

- [ ] **Step 3: 实现 `src/ssh/client.rs`、`src/ssh/auth.rs`、`src/ssh/jump.rs`、`src/ssh/pty.rs` 与 `src/ssh/mod.rs`**

关键实现要求：
- `client.rs`：实现 `russh::client::Handler::check_server_key`，读取/追加 `known_hosts`（`accept-new` 语义），对公钥变更立即返回 `AppError::HostKeyMismatch`（退出码 `5`）；配置 `keepalive_interval: Some(Duration::from_secs(30))`、`keepalive_max: 2`。
- `auth.rs`：按设计文档 5.1 顺序处理 `password`、`publickey`（含 `SSH_AUTH_SOCK` 可选尝试）与 `keyboard-interactive`/2FA（支持空密码/未导出环境变量交互提示）。
- `jump.rs`：遍历 `resolve_jump_chain`，逐跳对下一跳执行 `session.channel_open_direct_tcpip(...).into_stream()` 并作为 `russh::client::connect_stream` 的底层流。
- `pty.rs`：RAII `RawModeGuard` 确保任意退出路径恢复终端；支持 `request_pty`、`request_shell`、`tokio::select!` 双向数据透传与 `SIGWINCH` `window_change`。

- [ ] **Step 4: 运行测试验证通过**

Run: `cargo test --test ssh_mock_integration`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/ssh/ tests/ssh_mock_integration.rs src/main.rs
git commit -m "feat(ssh): implement pure-Rust russh client with known_hosts, 2FA, PTY, and jump-host tunneling"
```

---

### Task 7: 异步 TCP 探活调度器 (`probe`)

**Files:**
- Create: `src/probe/mod.rs`
- Test: `tests/probe_tests.rs`

**Interfaces:**
- Consumes: `crate::config::model::{ConfigFile, Node, ProbeMode}`, `crate::ssh::jump::resolve_jump_chain`
- Produces:
  - `pub enum ProbeStatus { Checking, Up, Down, Disabled }`
  - `pub struct ProbeTarget { pub key: (String, u16), pub enabled: bool }`
  - `pub fn resolve_probe_target(cfg: &ConfigFile, node: &Node) -> ProbeTarget`
  - `pub struct ProbeManager` with `schedule_missing(&mut self, targets: Vec<ProbeTarget>)`, `status_of(&self, key: &(String, u16)) -> ProbeStatus`, `poll_updates(&mut self) -> bool`, `invalidate(&mut self, key: &(String, u16))`

- [ ] **Step 1: 编写测试 `tests/probe_tests.rs`**

编写测试覆盖：
- `test_probe_up_and_down_against_ephemeral_listener`（绑定本地 `TcpListener` 返回 `Up`，关闭/未监听端口返回 `Down`）；
- `test_jump_node_defaults_to_probing_first_hop_and_respects_none`（有 `jump` 且未设 `probe` 时返回第一跳跳板机的 `(host, port)`；`probe: none` 返回 `Disabled`；`probe: icmp` 等效回退 `tcp`）；
- `test_ttl_cache_prevents_rescan_within_30s`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --test probe_tests`
Expected: FAIL。

- [ ] **Step 3: 实现 `src/probe/mod.rs`**

使用 `tokio::sync::Semaphore::new(16)` 限制并发，`tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(...))` 探测可达性，结果通过 `tokio::sync::mpsc::unbounded_channel` 回传并写入 `TTL = 30s` 内存缓存。

- [ ] **Step 4: 运行测试验证通过**

Run: `cargo test --test probe_tests`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/probe/mod.rs tests/probe_tests.rs
git commit -m "feat(probe): add async TCP health-check scheduler with jump fallback and TTL cache"
```

---

### Task 8: Ratatui TUI（12 主题、CJK 排版、过滤排序、表单与交互主循环）

**Files:**
- Create: `src/tui/theme.rs`, `src/tui/filter.rs`, `src/tui/form.rs`, `src/tui/render.rs`, `src/tui/mod.rs`
- Modify: `src/main.rs`（无参数时启动 `tui::run_tui`）
- Test: `tests/tui_tests.rs`

**Interfaces:**
- Consumes: `crate::config::*`, `crate::probe::*`, `crate::ssh::connect_node`, `crate::import_export::*`, `crate::history::*`
- Produces:
  - `pub fn run_tui(resolved: ResolvedConfig) -> Result<i32, AppError>`
  - `pub struct ThemePalette` + 12 个主题预设与加载/保存函数
  - `pub fn filter_and_sort_nodes(...) -> Vec<VisibleNode>`

- [ ] **Step 1: 编写测试 `tests/tui_tests.rs`**

使用 `ratatui::backend::TestBackend` 与单元断言覆盖：
- `test_all_12_themes_loaded_and_persisted`（逐一验证 12 套主题名：`dark`, `light`, `ocean`, `sunset`, `forest`, `monokai`, `nord`, `dracula`, `gruvbox`, `tokyo-night`, `catppuccin`, `ayu`）；
- `test_filter_keyword_and_tag_with_highlight_ranges`；
- `test_sort_modes_group_name_status`；
- `test_cjk_display_width_truncation_and_padding`（中英文混排截断不乱码、列对齐准确）；
- `test_form_add_edit_jump_probe_and_undo_delete_buffer`；
- `test_ratatui_test_backend_renders_cards_preview_and_help`（渲染无 panic 且包含节点名、跳板提示、状态标识与底栏按键提示）。

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test --test tui_tests`
Expected: FAIL。

- [ ] **Step 3: 实现 `src/tui/theme.rs`、`filter.rs`、`form.rs`、`render.rs` 与 `src/tui/mod.rs`**

保持与 [lib/tui.sh](file:///data/home/quintin/workspace/source/shell/ssh-manager/lib/tui.sh) 一致的快捷键体验（`↑`/`↓`/`PgUp`/`PgDn`、`g`/`G`、`Enter`/`1-9`、即时过滤、`ESC`/退格、`Ctrl+C` 清过滤回顶部、`a`/`e`/`d`/`u`/`p`/`s`/`r`/`t`/`x`/`i`/`h`/`q`）。当用户从 TUI 发起 SSH 连接或打开 `keyboard-interactive`/2FA 提示时，先通过 RAII 守卫退出 alt-screen/raw mode，连接结束后再重新进入 alt-screen 并记录历史与刷新探活状态。配置增删改全部调用 Task 3 的 `writer.rs` 保留注释。

- [ ] **Step 4: 运行测试验证通过**

Run: `cargo test --test tui_tests`
Expected: PASS。

- [ ] **Step 5: Commit**

```bash
git add src/tui/ src/main.rs tests/tui_tests.rs
git commit -m "feat(tui): implement ratatui TUI with 12 themes, CJK layout, live filter, forms, and SSH session handoff"
```

---

### Task 9: 打包分发、CI 迁移、Bats 黑盒验证与旧 Bash 代码切换

**Files:**
- Modify: `scripts/package.sh`, `scripts/build_makeself.sh`, `scripts/install.sh`, `scripts/verify-install.sh`, `scripts/ci-check.sh`, `PKGBUILD`, `.github/workflows/test.yml`, `.github/workflows/package.yml`, `.github/workflows/release.yml`
- Modify: `tests/test_cli.bats`, `tests/test_config_validation.bats`, `tests/test_import_export.bats`, `README.md`
- Remove/Archive: `bin/sshm.sh`, `lib/*.sh`, `lib/ssh_connect.tcl`, 以及仅测内部 Bash 函数/Expect mock 的旧测试（`tests/test_expect.bats`, `tests/test_functions.bats`, `tests/test_interactive.bats`, `tests/test_perform_delete.bats`, `tests/test_sanitize.bats`, `tests/test_yaml_ops.bats`, `tests/test_yaml_parse.bats`, `tests/test_features.bats` 中纯 Bash 内部函数用例改为验证 Rust CLI）

**Interfaces:**
- Consumes: `cargo build --release` 生成的 `target/release/sshm`
- Produces: 零 `expect`/`bash` 运行时依赖的全格式安装包（Linux `x86_64`/`aarch64` `.deb`/`.rpm`/`.run`/`.tar.gz`/`PKGBUILD` + macOS `x86_64`/`aarch64` `.tar.gz`）

- [ ] **Step 1: 先更新 Bats 黑盒测试使其针对编译出的 `sshm` 二进制运行并验证通过**

将 `tests/test_cli.bats`、`tests/test_config_validation.bats`、`tests/test_import_export.bats` 中的 `SSHM_BIN` 指向 `target/release/sshm`（去掉 `source bin/sshm.sh` 类内部函数调用，保留全部 CLI 契约断言），运行 `cargo build --release && bats tests/test_cli.bats tests/test_config_validation.bats tests/test_import_export.bats` 确认通过。

- [ ] **Step 2: 改造打包脚本、`PKGBUILD` 与 `verify-install.sh`**

- 更新 `scripts/package.sh`、`scripts/build_makeself.sh`、`scripts/install.sh`、`PKGBUILD`：
  - 编译并打包 `target/release/sshm` 到 `/usr/bin/sshm`（或 `/usr/local/bin/sshm`）；
  - 移除 `/usr/share/ssh-manager/*.sh` 与 `ssh_connect.tcl` 拷贝；
  - 将 `.deb` `Architecture` 改为 `amd64`/`arm64`（`dpkg --print-architecture`），`.rpm` `BuildArch` 改为原生 `uname -m`，`PKGBUILD` `arch=('x86_64' 'aarch64')`；
  - 清除 `expect`, `bash`, `sed`, `gawk`, `iputils-ping` 运行时依赖；
  - 继续保留 `completions/`（bash/zsh/fish）与 `doc/sshm.1` 安装。

- [ ] **Step 3: 更新 `scripts/ci-check.sh` 与 `.github/workflows/*.yml`**

- `scripts/ci-check.sh` 改为执行 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`、`VERSION` 一致性检查、保留脚本 `shellcheck` 与改造后的 `bats` 黑盒检查。
- 更新 `.github/workflows/test.yml`、`package.yml`、`release.yml`：
  - `test.yml` 在 `ubuntu-latest` 与 `macos-latest` 上安装 Rust 工具链运行 `scripts/ci-check.sh` 与打包安装验证；
  - `release.yml` 增加 Linux `x86_64`/`aarch64`（`musl` 静态包用于 `.run`/`.tar.gz`）与 macOS `x86_64`/`aarch64` 构建上传任务。

- [ ] **Step 4: 清理旧版 Bash/Expect 源码并运行全量验证**

移除 `bin/sshm.sh`、`lib/` 及仅针对内部 Bash 函数的过期 `.bats` 文件，更新 `README.md` 构建与依赖说明，然后执行完整检查：
- `cargo fmt --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo test`
- `./scripts/ci-check.sh`
Expected: 全部通过，0 警告、0 失败。

- [ ] **Step 5: Commit**

```bash
git add -A
git commit -m "chore: switch packaging, CI, and CLI black-box tests to Rust binary and drop legacy Bash/Expect runtime"
```
