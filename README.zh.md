# SSH Manager

基于纯 Rust（`russh` + `ratatui`）的单二进制 SSH 连接管理工具。方向键导航、实时过滤、跳板机穿透、异步 TCP 探活、命令行直连、5 种打包格式。

[![Tests](https://github.com/quintin-lee/ssh-manager/actions/workflows/test.yml/badge.svg)](https://github.com/quintin-lee/ssh-manager/actions/workflows/test.yml)
[![Package](https://github.com/quintin-lee/ssh-manager/actions/workflows/package.yml/badge.svg)](https://github.com/quintin-lee/ssh-manager/actions/workflows/package.yml)
![Version](https://img.shields.io/badge/version-1.2.1-blue)
![License](https://img.shields.io/badge/license-MIT-green)
![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20macOS-lightgrey)

[English](./README.md)

## 项目状态

- **稳定性**：纯 Rust 单二进制重构完成，零外部运行时依赖（无需 `bash 4.2+`、`expect`、`ssh` 或 `ping`），覆盖完整的 Rust 单元测试、内嵌 Mock SSH 集成测试、TUI 渲染测试及 CLI 黑盒测试
- **CI**：每次 push / PR 自动执行 `cargo fmt`、`cargo clippy`、`cargo test`、ShellCheck 与 Bats CLI 黑盒测试，以及五种包格式（deb/rpm/run/tarball/Arch）的安装→运行→卸载验证
- **支持平台**：Linux（`x86_64` / `aarch64`，`.deb`/`.rpm`/`.run`/`tarball`/Arch）、macOS（`x86_64` / `aarch64`）
- **打包格式**：`.deb`、`.rpm`、`.run`（自解压）、通用 `tarball`、Arch `pkg.tar.zst`

## 安装

### 自解压包 (推荐，所有 Linux)

```bash
./scripts/build_makeself.sh
sudo ./ssh-manager-1.2.1.run
```

### 系统包管理器

```bash
# Debian/Ubuntu
sudo dpkg -i ssh-manager_1.2.1-1_amd64.deb

# RHEL/Fedora
sudo rpm -ivh ssh-manager-1.2.1-1.x86_64.rpm

# Arch Linux
sudo pacman -U ssh-manager-1.2.1-1-x86_64.pkg.tar.zst

# 通用 tarball
tar xzf ssh-manager-1.2.1-linux-x86_64.tar.gz
cd ssh-manager-1.2.1-linux-x86_64 && sudo ./install.sh
```

### 从源码构建包

```bash
./scripts/package.sh    # 自动检测系统，生成 .deb/.rpm/.tar.gz
makepkg -si             # Arch (使用 PKGBUILD)
```

### 依赖

运行时**零外部二进制依赖**（单二进制内置纯 Rust SSH 协议栈与异步 TCP 探活）。
从源码构建需要：`rust` / `cargo`（1.80+）。

## 使用

### 交互模式

```bash
sshm
```

| 操作 | 按键 |
|------|------|
| 选择节点 / 树导航 | `↑` `↓` / `j` `k` / `PgUp` `PgDn` / `g` `G` / `Home` `End` |
| 折叠 / 展开分组 | `←` `→` / `Space` / 分组行 `Enter` |
| 切换分组过滤 | `Tab` / `[` `]` |
| 打开会话 Tab / 直连 | `Enter` 智能聚焦或建 Tab · `Shift+Enter` 强制新开 Tab · `1-9` 直连 · `o`/`F4` 原生 PTY |
| 命令面板 | `Ctrl+P`（侧边栏）或 `Alt+K`（全局）打开模糊检索命令面板 |
| 侧边栏焦点与宽度 | `F2` / `Ctrl+B`（无标签页时 `\` 显隐）· `<` `>`（或 `-` `+`、`Alt+-` `Alt+=` / `0` 重置）· 支持鼠标拖拽分隔线（自动持久化） |
| 切换标签页 / 分屏 | `Alt+1-9` / `Alt+←→` · `F3`（单窗/左右/上下分屏）· `Alt+P` 切窗格 · `Alt+X` 互换窗格 |
| 鼠标与原生划词 | 支持滚轮、双击连接、标签切换/中键关闭、左侧拖选自动复制；`Alt+M` 一键暂停/恢复鼠标捕获 |
| 终端回滚 / 搜索 / 复制 / 日志 | `Shift+PgUp/Dn`（`Alt+↑↓`）· `F7` / `Alt+/` 搜索 · `F8` / `Alt+V` 复制 · `F10` / `w` 导出日志 |
| 命令广播 / 片段 / 关 Tab | `F6` / `Alt+B` 广播栏 · `F9` / `Alt+S` 命令片段（支持 `/` 搜索与 `a`/`d` 增删）· `Ctrl+W` · `Alt+0` |
| SFTP 双栏文件传输 | `F11` / `Alt+F` 打开 Xftp 风格双栏管理器（复用活跃 Tab 连接、`Space` 多选、`u`/`F5` 传、`n/r/d/c`） |
| 进入搜索模式 | `/` 或 `Ctrl+F`（支持 `#tag`、`@分组`，`Enter` 锁定筛选，`ESC` 清除） |
| 添加 / 编辑 / 克隆 | `a` / `e` / `c`（表单：直接输入即编辑，`←→` 选分组/跳板/密钥，`Ctrl+T` 显隐密码，`Ctrl+S` 保存） |
| 删除 / 撤销删除 | `d`（`Enter` 确认，`ESC` 退出删除模式）/ `u` |
| 预览 / 排序 / 探活 | `p` / `s`（按组→按名→按状态）/ `F5`（`Ctrl+R` 刷新探活） |
| 导出 / 导入配置 | `x`（完整/脱敏 Base64、YAML 文件、SSH Config）/ `i`（Base64、YAML 或 SSH Config） |
| 最近连接 / 主题 | `r`（支持选中重连）/ `t`（12 套 TrueColor 主题实时预览） |
| 帮助 / 退出 | `h` / `q` |
| 优雅重置 | `Ctrl+C`（清过滤、退出搜索与删除模式） |

宽屏终端（≥90 列）默认采用 Xshell 风格双栏布局：左侧为可折叠分组会话树（带活跃标签 `[T1]` 徽标），右侧未连接时展示属性、跳板链路拓扑与最近连接，连接时支持非阻塞后台连接（可随时切页或 `ESC` 取消）与 TUI 内交互式密码/TOFU 主机指纹确认模态框，连接后支持多标签页终端、分屏与鼠标操作。

### 命令行直连与远程执行

```bash
sshm prod                  # 搜索"prod"，单结果直接 SSH 连接
sshm prod -- uname -a      # 非交互执行远程命令（保留标准输出与退出码）
sshm "#web" -- uptime      # 对匹配的多个节点并行执行（支持 #tag / @分组）
sshm "#web" --parallel 4 --format json -- hostname  # 限制并发并输出 JSON
sshm -N -L 8080:127.0.0.1:80 -D 1080 prod         # 本地端口转发与 SOCKS5 动态代理
sshm db-server             # 多结果列出选项
```

### CLI 选项

```bash
sshm --help                  # 帮助
sshm --version               # 版本
sshm --config <path>         # 指定配置文件
sshm --list                  # 列出所有节点
sshm --list --format json    # 以 JSON 格式列出节点
sshm --validate              # 校验配置文件
sshm --import-ssh-config f   # 导入 ~/.ssh/config 的 Host 条目
sshm --export-ssh-config     # 导出为 SSH config 格式
sshm -L [bind:]lp:h:hp host  # 本地端口转发（可重复多次，支持 IPv6）
sshm -D [bind:]port host     # SOCKS5 动态代理
sshm -N host                 # 仅建连保持隧道不打开远程 shell
sshm host --put f /remote/f     # 纯 Rust SFTP 上传（支持 -r 递归与 #tag/@group 并行分发）
sshm host -r --get /rem/dir loc # 纯 Rust SFTP 递归下载到本地目录（原子写入）
sshm host --sftp                # 启动交互式 SFTP 命令行会话（sftp>）
```

## 配置

### 路径优先级

1. `--config <path>` 命令行参数
2. `SSH_MANAGER_CONFIG` 环境变量
3. `~/.config/ssh-manager/config.yaml`（推荐）
4. `/etc/ssh-manager/config.yaml`
5. `./config.yaml`

### YAML 格式

```yaml
lang: zh-CN   # 可选：界面语言 (en-US / zh-CN)，默认 en-US
nodes:
  - name: bastion
    group: Infra
    host: bastion.example.com
    port: 22
    user: jumper
    type: key
    keypath: "~/.ssh/bastion_key"
    tags: "jump"
  - name: 生产服务器
    group: Production
    host: 192.168.1.100
    port: 22
    user: admin
    type: pass
    pass: "(env:PROD_SSH_PASS)"
    jump: "bastion"
    probe: tcp
    keepalive: 15
    forwards:
      - "L:8080:127.0.0.1:80"
      - "D:1080"
      - "R:9000:127.0.0.1:3000"
    tags: "prod,web"
```

### TUI 高级工作台特性

- **心跳保活与断线重连**：支持节点级 `keepalive`（或 `SSHM_KEEPALIVE_SECS`）与异常断线后保留历史输出的一键重连（`Enter`/`r`/`Alt+R`），可在命令面板开启指数退避自动重连
- **内嵌终端增强**：支持可配置回滚行数（`SSHM_SCROLLBACK`，默认 `5000`）、窗口缩放自动行重排（CJK 宽字符安全）、远端鼠标事件转发（按住 `Shift` 可切回本地划词复制）以及安全的 Bracketed Paste 过滤
- **完整端口转发**：支持 `-L`/`-D`/`-R` 参数与节点 `forwards` 持久化规则，TUI 中按 `Alt+T` 打开隧道管理面板实时启停并写回配置
- **双栏 SFTP（Xftp 风格）**：按 `F11`/`Alt+F` 复用当前会话直连，支持目录快捷切换（`Enter`/`l`、`Backspace`/`h` 返回上级并还原焦点、`~`、`-` 往返、`g` 路径跳转与 `Tab` 补全/`↑↓` 历史及鼠标点击/双击/工具栏导航）、传输队列与实时速率/ETA、`R` 断点续传、`S` 增量同步、`X` 取消任务及 `e` 调用 `$VISUAL`/`$EDITOR` 快捷编辑远端文件并自动回传；CLI `--sftp` 交互模式亦支持 `cd -`/`lcd -`/`lcd ~` 切换

### SSH config 互转

```bash
# 导入 ~/.ssh/config 中的 Host 条目（支持 Include、多别名 Host 与缺省 HostName）
sshm --import-ssh-config ~/.ssh/config

# 导出节点为 ~/.ssh/config 格式
sshm --export-ssh-config
```

## 国际化 (i18n)

界面语言优先级：`--lang <locale>` 命令行参数 > `SSH_MANAGER_LANG` 环境变量 > 配置文件 `lang:` 字段 > 默认 `en-US`。

```bash
sshm --lang en-US            # 单次覆盖
SSH_MANAGER_LANG=en-US sshm  # 会话级别
```

或在 `~/.config/ssh-manager/config.yaml` 中持久化：

```yaml
lang: en-US
nodes:
  ...
```

支持的语言：`en-US`、`zh-CN`。

## Shell 补全

安装后自动部署到系统路径：

| Shell | 路径 |
|-------|------|
| bash | `/usr/share/bash-completion/completions/sshm` |
| zsh  | `/usr/share/zsh/site-functions/_sshm` |
| fish | `/usr/share/fish/vendor_completions.d/sshm.fish` |

`sshm <Tab>` 补全节点名和选项。

## 开发

```bash
cargo run                   # 从源码运行
cargo test                  # 运行 Rust 单元与 Mock SSH / TUI 集成测试
./scripts/ci-check.sh       # 完整 CI 检查 (fmt + clippy + test + bats)
```

## CI/CD

每次 push 触发 `Tests` 工作流：

- `lint-and-test`：`cargo fmt`、`cargo clippy`、`cargo test`、ShellCheck 与 Bats CLI 黑盒测试（Ubuntu 与 macOS 双平台）
- `package-verify`：deb/rpm/run/tarball/arch 五种包格式的安装→运行→卸载循环

tag `v*` 触发 Release 自动构建 Linux（`x86_64`/`aarch64`）与 macOS（`x86_64`/`aarch64`）全格式包并发布到 GitHub Releases。

## 安全

- 配置文件权限自动设为 `600`
- 所有修改操作前自动备份并保留最近 5 份（`config.yaml.bak.<timestamp>`）
- 校验 `known_hosts` 主机密钥，密钥变更时中止连接并返回退出码 `5`
- 支持 `(env:VAR)` / `${VAR}` 环境变量引用，以及 `(cmd:...)` 动态命令取密，避免明文落盘
- 推荐使用 SSH 密钥认证或跳板机配置

### 密码存储警告

本工具在 `config.yaml` 中以**明文**存储密码。请确保：

- 配置文件权限为 `600`（工具已自动设置）
- 不要将 `config.yaml` 提交到版本控制系统
- 导出/分享配置时注意 Base64 编码内容包含明文密码
- 推荐使用 SSH **密钥认证**，避免在配置中保存密码

## 卸载

```bash
sudo sshm-uninstall          # makeself/install.sh 安装
sudo apt remove ssh-manager  # 包管理器安装
```

---

License: MIT
