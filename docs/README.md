# 文档索引

| 文档 | 说明 |
|------|------|
| [README.md](../README.md) | 项目主页 — 安装、使用、配置、CI/CD、安全 |
| [release.md](release.md) | 发布流程 — 版本规范、发布步骤、CI 自动构建说明 |
| [config-reference.md](config-reference.md) | YAML 配置字段完整参考 |
| [changelog.md](changelog.md) | 变更日志格式规范 |
| [ci-test.md](ci-test.md) | CI 测试工作流说明 |

## 模块参考

| 模块 | 文件 | 说明 |
|------|------|------|
| 程序入口 | [`src/main.rs`](../src/main.rs) / [`src/lib.rs`](../src/lib.rs) | CLI 参数解析、直连与 TUI 调度 |
| CLI 定义 | [`src/cli.rs`](../src/cli.rs) | `clap` 参数解析与帮助文本 |
| 错误与退出码 | [`src/error.rs`](../src/error.rs) | 结构化错误与 SSH 退出码映射 |
| TUI 工作区 | [`src/tui/mod.rs`](../src/tui/mod.rs) | Xshell 双栏布局、树形分组、VT100 多标签终端、分屏、主题与表单 |
| SSH 协议栈 | [`src/ssh/mod.rs`](../src/ssh/mod.rs) | `russh` 会话、密钥/密码/2FA 认证、`known_hosts`、跳板机隧道、PTY |
| 异步探活 | [`src/probe/mod.rs`](../src/probe/mod.rs) | 30s TTL 缓存异步 TCP 探活与首跳探测 |
| 配置管理 | [`src/config/mod.rs`](../src/config/mod.rs) | 路径优先级、注释保留 YAML 读写、备份轮转、环境变量凭据 |
| 导入导出 & 历史 | [`src/import_export.rs`](../src/import_export.rs) / [`src/history.rs`](../src/history.rs) | OpenSSH config / Base64 互转与最近连接记录 |

## 脚本参考

| 脚本 | 说明 |
|------|------|
| [`scripts/tag.sh`](../scripts/tag.sh) | 版本更新 + git tag |
| [`scripts/package.sh`](../scripts/package.sh) | 构建 .deb/.rpm/.tar.gz 包 |
| [`scripts/build_makeself.sh`](../scripts/build_makeself.sh) | 构建 .run 自解压安装包 |
| [`scripts/install.sh`](../scripts/install.sh) | 从源码安装到系统路径 |
| [`scripts/release.sh`](../scripts/release.sh) | （旧版）版本发布脚本 |

## CI/CD

| 工作流 | 文件 | 触发条件 |
|--------|------|----------|
| 测试 | `.github/workflows/test.yml` | 每次 push |
| 发布 | `.github/workflows/release.yml` | 推送 v* tag |
