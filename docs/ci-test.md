# CI 测试工作流

## 触发条件

每次 push 到 `main`/`master` 分支以及任何 PR 都会触发。

## 工作流文件

`.github/workflows/test.yml`

## 任务结构

```mermaid
graph LR
    A[Push / PR] --> B[lint-and-test]
    B --> C[package-verify]
```

### 1. lint-and-test（双平台）

在 **Ubuntu** 和 **macOS** 上并行运行 `./scripts/ci-check.sh`：

| 步骤 | 检查项 |
|------|--------|
| ShellCheck | 对 `scripts/*.sh`、`completions/sshm.bash` 做语法检查与静态分析 |
| Rust fmt | `cargo fmt --check` 检查代码格式 |
| Rust clippy | `cargo clippy --all-targets -- -D warnings` 静态 lint |
| Rust tests | 运行全部单元、Mock SSH 集成、TUI 渲染与 CLI 兼容测试 |
| 版本一致性 | 检查 `VERSION` 文件与 `sshm --version` 输出一致 |
| Bats 黑盒测试 | 运行 `tests/*.bats` 对编译产物进行 CLI 黑盒验证 |

### 2. package-verify（五种包格式）

依赖 `lint-and-test` 通过后，在 Ubuntu 上逐一验证每种包格式的安装→运行→卸载循环：

| 格式 | 构建命令 | 验证流程 |
|------|----------|----------|
| `.deb` | `scripts/package.sh` | `dpkg -i` → `sshm --version` `--help` `--validate` → `dpkg -r` |
| `.rpm` | `scripts/package.sh`（Fedora Docker） | `rpm -ivh` → 同上 → `rpm -e` |
| `.run` | `scripts/build_makeself.sh` | 运行自解压包 → 同上 → `sshm-uninstall` |
| `.tar.gz` | `scripts/package.sh` | 解压 → `./install.sh` → 同上 → uninstall |
| Arch | `makepkg`（Arch Docker） | `pacman -U` → 同上 → `pacman -R` |

每种格式的验证步骤：

```bash
sshm --version          # 版本号正常输出
sshm --help             # 帮助信息正常
sshm --config /tmp/test-config.yaml --validate  # 配置校验
# 检查 shell 补全已部署到系统路径
test -f /usr/share/bash-completion/completions/sshm  # bash
test -f /usr/share/zsh/site-functions/_sshm          # zsh
```

## 失败排查

| 失败表现 | 常见原因 | 排查方向 |
|----------|----------|----------|
| ShellCheck 报错 | shell 脚本不符合 SC 规范 | 查看 SC 编号，修改变量引用方式 |
| Bats 测试失败 | 功能回归 | 运行 `bats tests/` 本地重现 |
| package-verify 失败 | 打包脚本问题 | 本地运行对应 `scripts/` 脚本 |
| Arch build 失败 | Docker 镜像缓存 | 在 `actions/checkout` 后加 `docker pull archlinux:latest` |
