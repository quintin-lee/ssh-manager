# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.3.2] - 2026-12-18

### Added
- Word editing in TUI input fields and regression tests for paste terminal handling and modal views

### Changed
- Restrict i18n locale loading to trusted paths

### Fixed
- Harden temp-file handling across SFTP downloads, fallback transfers, config backups and history writes: `0600` permissions, atomic writes, and no symlink following
- Harden SSH host-key confirmation and tunnel handling
- Enforce a single connect timeout across jump-host lookup and addresses; fall back to target probe when jump resolution fails
- Only prompt for a passphrase when the key is actually encrypted
- Validate/reject control characters in node tags and sanitize SSH config export
- Preserve quoted hashes and unrelated blank lines in YAML edits; handle quoted hashes and global defaults on SSH config import
- Bound captured SSH output, terminal event backlog, clipboard helper and authentication-prompt waits to avoid blocking the TUI
- Isolate SFTP filter state between panes; preserve active jobs and failed edits
- Make fallback transfers atomic and non-blocking
- Preserve modal views and report auth-prompt outcomes; stop list shortcuts from swallowing input

## [1.3.1] - 2026-12-13

### Added
- Support multiple concurrent connections to the same server: each new connection opens a separate tab with connection number suffix (e.g. `server1 #2`, `server1 #3`)
- Press `g` in list view to focus an existing connection tab instead of opening a new one
- Tab bar shows connection number suffix when multiple connections to the same server exist
- TUI configuration menu (press `,` in list view): language, theme, sidebar width, probe mode
- Configuration persistence via `lang:` field in config file

### Fixed
- Config menu exit (Esc/q key) not working
- i18n language not applied after saving config (reinitialize I18n singleton)
- Cargo.lock version mismatch with --locked builds

## [1.3.0] - 2026-12-13

### Added
- Full multi-language (i18n) support: English (en-US) and Chinese (zh-CN) via lightweight `serde_json`-based locale files (`locales/*.json`) with 720+ keys, kept in sync
- Custom `t!` macro: `t!("key")` or `t!("key", "k1", v1, "k2", v2)` with `{arg}` placeholder substitution, backed by a `OnceLock` singleton
- `--lang <locale>` CLI arg and `SSH_MANAGER_LANG` env var for runtime language switching
- Persistent `lang:` field in config file (`~/.config/ssh-manager/config.yaml`) to remember language preference across sessions
- Language priority: `--lang` > `SSH_MANAGER_LANG` env > config `lang:` field > default `en-US`
- Compile-time embedded locale JSON (`include_str!`) so packaged installs work without external `locales/` directory

### Changed
- All user-visible strings migrated from hardcoded Chinese to `t!()` macro calls backed by JSON locale files
- `CliArgs.lang` changed from `String` (with default) to `Option<String>` to allow config/env fallback
- README.md / README.zh.md: added Internationalization (i18n) section documenting `--lang`, `SSH_MANAGER_LANG`, and config `lang:` field

### Fixed
- Full-screen "connecting" overlay not dismissed after tab connection completes (wide screen tab mode)
- Various clippy warnings: useless `format!`, `String::from()`, duplicate `is_terminal_focus` branch, useless `.into()` conversions

## [1.2.1] - 2026-12-11

### Changed
- SFTP header: keep status/reuse tag visible when local path is long
- Refactor CLI `run()` into focused sub-functions (`handle_validate` / `handle_list` / `dispatch_matched_nodes` …) and split the 17-branch `ListCommand` match into three semantic dispatch groups, with a shared `connect_ctx` helper — behavior unchanged

## [1.2.0] - 2026-12-09

### Added
- SSH keepalive & resilient reconnect: per-node `keepalive` interval (`SSHM_KEEPALIVE_SECS` fallback), one-key reconnect (`Enter`/`r`/`Alt+R`) preserving terminal scrollback, and exponential-backoff auto-reconnect toggle in the Command Palette
- Embedded terminal upgrades: configurable scrollback buffer (`SSHM_SCROLLBACK`, default `5000`), CJK-safe resize line reflow, remote mouse-event forwarding (hold `Shift` to bypass for local drag-copy), and Bracketed Paste control-sequence filtering
- Complete port forwarding & tunnel manager: `-R` reverse forwarding, persistent per-node `forwards` rules (`L:`/`D:`/`R:`), and in-TUI tunnel management modal (`Alt+T`) to start/stop/persist active tunnels
- SFTP transfer queue & remote quick-edit: queued transfers with live speed, ETA, and progress gauge, `R` resume transfer (`.sshm.part` + remote offset), `S` incremental sync (size/mtime), `X` job cancel, and `e` quick-edit remote files via `$VISUAL`/`$EDITOR` with automatic upload on save
- SFTP directory switching & navigation: TUI shortcuts (`Enter`/`l` enter dir/symlink, `Backspace`/`h` parent dir with cursor focus restoration, `~` home, `-` previous dir toggle, `g` path jump modal with `~`/`-`/`..`/relative resolution, `Tab` completion & `↑`/`↓` MRU history), per-pane quick-nav toolbar & mouse double-click/wheel support, plus CLI `--sftp` `cd -`, `lcd`, `lcd ~`, and `lcd -`

## [1.1.0] - 2026-12-09

### Added
- Xshell-style workspace TUI: collapsible group tree, node inspector panel, embedded VT100 multi-tab terminal sessions, vertical/horizontal split panes (`Alt+S`/`Alt+V`/`Alt+X`), command broadcast (`Alt+B`), and active tab badges (`[T{n}]`)
- Native SFTP support powered by `russh-sftp`: embedded dual-pane Xftp-style TUI file manager (`F11`/`Alt+F`) with active-tab session reuse, interactive `--sftp` CLI shell, recursive `-r` transfers, and parallel multi-node `--put`/`--get` with exec fallback
- Embedded terminal scrollback viewing, `/`-search, mouse wheel navigation, drag-to-copy selection, and session log export
- Non-blocking cancellable (`ESC`) tab connection with in-TUI password/2FA/TOFU host-key confirmation modal and flicker-free session opening
- Fuzzy Command Palette (`Ctrl+P`/`Alt+K`), quick command snippets with `/` search and in-TUI editing, and leveled TTL toast notifications
- SSH port forwarding (`-L`/`-D`/`-N`), non-interactive single/parallel remote execution (`sshm "#tag" -- <cmd>`), `(cmd:...)` external secret commands, and probe RTT display
- Enhanced `~/.ssh/config` import (CLI & TUI modal) and redacted/SSH config export menu
- Resizable sidebar width (`<`/`>`/`0`, `Alt+-`/`=`, and mouse drag on the divider) with ultrawide 15%–65% scaling and persistent `.sidebar_width` storage

### Changed
- Isolated search mode from single-key shortcuts, streamlined node form editing (`Ctrl+T` reveal, candidate cycling), and surfaced SFTP / Command Palette shortcut hints in the footer and inspector
- Improved `ProxyJump` exact node matching, connection history reconnect, and group tab/badge display

## [1.0.0] - 2026-12-08

### Added
- Pure-Rust single-binary architecture (`russh` + `ratatui` + `tokio`) with zero external runtime dependencies
- Pure-Rust SSH client supporting key/password/keyboard-interactive/2FA authentication, `known_hosts` verification, interactive PTY, and `ProxyJump` multi-hop tunneling
- Asynchronous TCP health-check scheduler with jump-host fallback and 30s TTL cache
- Comment-preserving YAML config writer, encrypted/env-referenced secret resolution, config backup rotation, and SSH config / Base64 import-export
- TUI polish: TrueColor semantic palettes for all 12 themes, full-row selection highlights, keycap footer hints, dimmed backdrop modals with padding, and theme color swatches
- Compatible CLI flags (`--list`, `--format json`, `--validate`, `--init`, `--import-ssh-config`, etc.) and connection history tracking

### Changed
- Replaced legacy Bash/Expect runtime with native Rust binary across packaging, CI, and CLI black-box tests

### Fixed
- Restored terminal cursor visibility (`DECTCEM` show-cursor) when suspending TUI or entering SSH PTY sessions

## [0.6.0] - 2026-12-08

### Added
- TUI: rounded card UI, alternate screen, row highlight, scrollbar, and calibrated themes
- CI: multi-platform matrix (deb/rpm/run/tarball/Arch), Git hooks, verify scripts, and Expect mock tests
- Expanded real unit/Expect test coverage; unified uninstaller naming across formats

### Changed
- TUI: optimized rendering; resize/highlight/truncation handling; config backup rotation; macOS history fixes
- Hardened YAML parser/ops, SSH expect helper, and CLI import/export/json output
- TUI: deduplicated node form, fixed tag filter, status sort, CJK padding, and ping auto-refresh

### Fixed
- RPM packaging: `%install` now copies man pages/reliably and pre-compresses `sshm.1.gz` so Fedora `brp-compress` no longer breaks the `%files` check; rpm builds cleanly on Fedora/RHEL
- CI (Tests · rpm): install the unsigned local rpm with `rpm -ivh --nosignature` (dnf's `tsflags=nodocs` silently skips man pages) and add `openssh-clients` to the fedora container so `verify-install.sh`'s dependency check passes
- CJK/ANSI width calculation is portable on macOS bash 3.x
- TUI: read-timeout no longer treated as EOF; `declare -gA` restored when sourcing associative arrays on IP hosts
- SSH: keepalive options for LAN connections (ServerAliveInterval=30, TCPKeepAlive=yes); key auth via `$NODE_KEYPATH`; expect timeout so sessions stay alive; terminal state restored after `expect interact`
- Hardened CLI parsing, expect login, ping polling, key reading, and input validation
- Resolved critical config path, uninstaller, and lint issues

## [0.5.5] - 2026-07-16


## [0.5.4] - 2026-07-15


### Added
- Module split: extracted `lib/config.sh`, `lib/util.sh`, `lib/ssh.sh`, `lib/tui.sh`, `lib/node_cmd.sh`
- `lib/ssh_connect.tcl`: externalized expect SSH template
- `--list` and `--format json` machine-readable output
- Environment variable password references: `pass: (env:NAME)` or `pass: ${NAME}`
- `_sshm_resolve_pass()` helper for env-based password resolution
- `CHANGELOG.md` for tracking versioned changes

### Changed
- `bin/sshm.sh` reduced from ~1322 lines to entry-point-only loader
- `lib/ssh.sh`: `ssh_connect()` now reads TCL template from `lib/ssh_connect.tcl`
- `lib/node_cmd.sh`: consolidated add/edit/delete/import/export commands

### Fixed
- `--validate` now checks file existence, readability, and `nodes:` header
- Version management unified to `VERSION` file only
- Removed hardcoded `v0.2` from `show_help` and header comments
- CI: `lint-and-test` 安装 `expect`/`iputils-ping`，修复 ShellCheck 警告
  （`lib/tui.sh` 分离声明与赋值、`lib/yaml_parser.sh` 导出 `NODE_*` 全局变量）
- `--validate` 在 `init_env` 自动创建配置之前先检测缺失文件并报告
- `bin/sshm.sh` 在被 source（如测试）时不执行主逻辑（BASH_SOURCE 守卫）
- `get_all_nodes` 对缺失配置文件返回空列表而非报错
- tarball `install.sh` 卸载脚本 heredoc 加引号，避免 `set -u` 下未绑定变量 `_f` 报错

## [0.5.3] - 2026-01-10

### Added
- Node tags field with `#tag` filtering in interactive list
- Live theme preview with 5 palettes (dark/light/ocean/sunset/forest)
- Undo delete (`u`) with `_SSHM_DELETED_YAML` buffer
- Scroll indicators and auto-scroll in TUI
- 1-9 quick connect shortcuts
- Connection history (`r`) with recent 20 entries
- `--import-ssh-config` / `--export-ssh-config` support
- Base64 export/import with interactive menu

### Changed
- `sanitize_yaml_value` expanded to handle colons, hashes, quotes, backslashes
- Config backup before every mutation (`.bak.<timestamp>`)
- Auto `chmod 600` on config writes

### Fixed
- Strip quotes from tags in parser for backward compatibility
- Fix `sed_i` portability between GNU and BSD sed
