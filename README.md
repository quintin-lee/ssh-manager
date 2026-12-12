# SSH Manager

A single-binary, interactive SSH connection manager written in pure Rust (`russh` + `ratatui`). Features arrow-key navigation, live filtering, jump host traversal, async TCP probing, CLI direct connection, and five package formats.

[![Tests](https://github.com/quintin-lee/ssh-manager/actions/workflows/test.yml/badge.svg)](https://github.com/quintin-lee/ssh-manager/actions/workflows/test.yml)
[![Package](https://github.com/quintin-lee/ssh-manager/actions/workflows/package.yml/badge.svg)](https://github.com/quintin-lee/ssh-manager/actions/workflows/package.yml)
![Version](https://img.shields.io/badge/version-1.2.0-blue)
![License](https://img.shields.io/badge/license-MIT-green)
![Platform](https://img.shields.io/badge/platform-Linux%20%7C%20macOS-lightgrey)

[中文](./README.zh.md)

## Project Status

- **Stability**: Pure Rust single-binary rewrite complete, zero external runtime dependencies (no `bash 4.2+`, `expect`, `ssh`, or `ping` required). Covers full Rust unit tests, embedded Mock SSH integration tests, TUI rendering tests, and CLI black-box tests.
- **CI**: On every push / PR, automatically runs `cargo fmt`, `cargo clippy`, `cargo test`, ShellCheck, and Bats CLI black-box tests, plus install → run → uninstall verification for five package formats (deb/rpm/run/tarball/Arch).
- **Supported platforms**: Linux (`x86_64` / `aarch64`, `.deb`/`.rpm`/`.run`/`tarball`/Arch), macOS (`x86_64` / `aarch64`).
- **Package formats**: `.deb`, `.rpm`, `.run` (self-extracting), universal `tarball`, Arch `pkg.tar.zst`.

## Installation

### Self-extracting package (recommended, all Linux)

```bash
./scripts/build_makeself.sh
sudo ./ssh-manager-1.2.0.run
```

### System package manager

```bash
# Debian/Ubuntu
sudo dpkg -i ssh-manager_1.2.0-1_amd64.deb

# RHEL/Fedora
sudo rpm -ivh ssh-manager-1.2.0-1.x86_64.rpm

# Arch Linux
sudo pacman -U ssh-manager-1.2.0-1-x86_64.pkg.tar.zst

# Universal tarball
tar xzf ssh-manager-1.2.0-linux-x86_64.tar.gz
cd ssh-manager-1.2.0-linux-x86_64 && sudo ./install.sh
```

### Build packages from source

```bash
./scripts/package.sh    # Auto-detects system, generates .deb/.rpm/.tar.gz
makepkg -si             # Arch (using PKGBUILD)
```

### Dependencies

**Zero external binary dependencies at runtime** — single binary embeds a pure Rust SSH stack and async TCP probing.

To build from source: `rust` / `cargo` (1.80+).

## Usage

### Interactive mode

```bash
sshm
```

| Action | Key |
|--------|-----|
| Select node / tree nav | `↑` `↓` / `j` `k` / `PgUp` `PgDn` / `g` `G` / `Home` `End` |
| Collapse / expand group | `←` `→` / `Space` / group row `Enter` |
| Toggle group filter | `Tab` / `[` `]` |
| Open session tab / direct connect | `Enter` (smart focus or new Tab) · `Shift+Enter` (force new Tab) · `1-9` (direct connect) · `o`/`F4` (native PTY) |
| Command palette | `Ctrl+P` (sidebar) or `Alt+K` (global) opens fuzzy search command palette |
| Sidebar focus & width | `F2` / `Ctrl+B` (`\` to show/hide when no tabs) · `<` `>` (or `-` `+`, `Alt+-` `Alt+=`, `0` to reset) · mouse drag divider (auto-persisted) |
| Switch tabs / split | `Alt+1-9` / `Alt+←→` · `F3` (single / left-right / top-bottom split) · `Alt+P` (switch pane) · `Alt+X` (swap panes) |
| Mouse & native selection | Scroll wheel, double-click connect, tab switch / middle-click close, left drag auto-copy; `Alt+M` toggles mouse capture |
| Terminal scrollback / search / copy / log | `Shift+PgUp/Dn` (`Alt+↑↓`) · `F7` / `Alt+/` (search) · `F8` / `Alt+V` (copy) · `F10` / `w` (export log) |
| Command broadcast / snippets / close tab | `F6` / `Alt+B` (broadcast bar) · `F9` / `Alt+S` (command snippets, supports `/` search and `a`/`d` add/delete) · `Ctrl+W` · `Alt+0` |
| SFTP dual-panel file transfer | `F11` / `Alt+F` (Xftp-style dual panel, reuses active Tab connection, `Space` multi-select, `u`/`F5` transfer, `n/r/d/c`) |
| Enter search mode | `/` or `Ctrl+F` (supports `#tag`, `@group`, `Enter` to lock filter, `ESC` to clear) |
| Add / edit / clone | `a` / `e` / `c` (form: type to edit, `←→` select group/jump/key, `Ctrl+T` toggle password, `Ctrl+S` save) |
| Delete / undo delete | `d` (`Enter` confirm, `ESC` exit delete mode) / `u` |
| Preview / sort / probe | `p` / `s` (sort by group → name → status) / `F5` (`Ctrl+R` refresh probe) |
| Export / import config | `x` (full / masked Base64, YAML file, SSH Config) / `i` (Base64, YAML, or SSH Config) |
| Recent connections / theme | `r` (reconnect support) / `t` (12 TrueColor themes, live preview) |
| Help / quit | `h` / `q` |
| Graceful reset | `Ctrl+C` (clear filter, exit search & delete mode) |

Wide terminals (≥90 columns) default to an Xshell-style dual-column layout: left side is a collapsible grouped session tree with active tab badges `[T1]`; right side shows properties, jump chain topology, and recent connections when not connected. When connected, supports non-blocking background connection (switch tabs or `ESC` to cancel anytime) and interactive password / TOFU host fingerprint confirmation modal inside TUI. After connection, supports multi-tab terminals, split panes, and mouse operations.

### CLI direct connect & remote execution

```bash
sshm prod                  # Search "prod", single result connects directly via SSH
sshm prod -- uname -a      # Non-interactive remote command execution (keeps stdout & exit code)
sshm "#web" -- uptime      # Parallel execution on multiple matched nodes (supports #tag / @group)
sshm "#web" --parallel 4 --format json -- hostname  # Limit concurrency and output JSON
sshm -N -L 8080:127.0.0.1:80 -D 1080 prod         # Local port forwarding & SOCKS5 dynamic proxy
sshm db-server             # Multiple results show selection list
```

### CLI options

```bash
sshm --help                  # Help
sshm --version               # Version
sshm --config <path>         # Specify config file
sshm --list                  # List all nodes
sshm --list --format json    # List nodes in JSON format
sshm --validate              # Validate config file
sshm --import-ssh-config f   # Import Host entries from ~/.ssh/config
sshm --export-ssh-config     # Export to SSH config format
sshm -L [bind:]lp:h:hp host  # Local port forwarding (repeatable, IPv6 supported)
sshm -D [bind:]port host     # SOCKS5 dynamic proxy
sshm -N host                 # Connect only, keep tunnel without opening remote shell
sshm host --put f /remote/f     # Pure Rust SFTP upload (supports -r recursive & #tag/@group parallel distribution)
sshm host -r --get /rem/dir loc # Pure Rust SFTP recursive download to local dir (atomic write)
sshm host --sftp             # Start interactive SFTP command session (sftp>)
```

## Configuration

### Config path priority

1. `--config <path>` command-line argument
2. `SSH_MANAGER_CONFIG` environment variable
3. `~/.config/ssh-manager/config.yaml` (recommended)
4. `/etc/ssh-manager/config.yaml`
5. `./config.yaml`

### YAML format

```yaml
lang: zh-CN   # optional: UI language (en-US / zh-CN), default en-US
nodes:
  - name: bastion
    group: Infra
    host: bastion.example.com
    port: 22
    user: jumper
    type: key
    keypath: "~/.ssh/bastion_key"
    tags: "jump"
  - name: Production Server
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

### TUI advanced workbench features

- **Keepalive & auto-reconnect**: Per-node `keepalive` (or `SSHM_KEEPALIVE_SECS`) with one-click reconnect preserving history output (`Enter` / `r` / `Alt+R`). Exponential backoff auto-reconnect can be enabled in the command palette.
- **Embedded terminal enhancements**: Configurable scrollback lines (`SSHM_SCROLLBACK`, default `5000`), window resize auto reflow with CJK wide-character safety, remote mouse event forwarding (hold `Shift` to switch back to local selection copy), and safe Bracketed Paste filtering.
- **Complete port forwarding**: Supports `-L`/`-D`/`-R` arguments and node `forwards` persistent rules. Press `Alt+T` in TUI to open tunnel management panel to start/stop in real time and write back to config.
- **Dual-panel SFTP (Xftp-style)**: Press `F11`/`Alt+F` to connect directly reusing current session. Supports directory shortcuts (`Enter`/`l`, `Backspace`/`h` to go up and restore focus, `~`, `-` to toggle, `g` path jump, `Tab` completion / `↑↓` history, and mouse click/double-click/toolbar navigation), transfer queue with real-time speed/ETA, `R` resume, `S` incremental sync, `X` cancel task, and `e` to call `$VISUAL`/`$EDITOR` to edit remote files and auto-upload. CLI `--sftp` interactive mode also supports `cd -`/`lcd -`/`lcd ~` switching.

### SSH config import/export

```bash
# Import Host entries from ~/.ssh/config (supports Include, multiple Host aliases, and default HostName)
sshm --import-ssh-config ~/.ssh/config

# Export nodes to ~/.ssh/config format
sshm --export-ssh-config
```

### Shell completion

Installed automatically to system paths after installation:

| Shell | Path |
|-------|------|
| bash | `/usr/share/bash-completion/completions/sshm` |
| zsh  | `/usr/share/zsh/site-functions/_sshm` |
| fish | `/usr/share/fish/vendor_completions.d/sshm.fish` |

`sshm <Tab>` completes node names and options.

## Internationalization (i18n)

UI language can be set with priority: `--lang <locale>` CLI arg > `SSH_MANAGER_LANG` env var > `lang:` field in config file > default `en-US`.

```bash
sshm --lang zh-CN          # one-off override
SSH_MANAGER_LANG=zh-CN sshm  # session-level
```

Or persist in `~/.config/ssh-manager/config.yaml`:

```yaml
lang: zh-CN
nodes:
  ...
```

Supported locales: `en-US`, `zh-CN`.

## Development

```bash
cargo run                   # Run from source
cargo test                  # Run Rust unit + Mock SSH / TUI integration tests
./scripts/ci-check.sh       # Full CI check (fmt + clippy + test + bats)
```

## CI/CD

Every push triggers the `Tests` workflow:

- `lint-and-test`: `cargo fmt`, `cargo clippy`, `cargo test`, ShellCheck, and Bats CLI black-box tests (Ubuntu & macOS dual-platform).
- `package-verify`: deb/rpm/run/tarball/arch five package formats install → run → uninstall cycle.

Tag `v*` triggers Release to auto-build Linux (`x86_64`/`aarch64`) and macOS (`x86_64`/`aarch64`) full-format packages and publish to GitHub Releases.

## Security

- Config file permissions automatically set to `600`
- All modify operations auto-backup and keep recent 5 copies (`config.yaml.bak.<timestamp>`)
- Validates `known_hosts` host keys; connection aborted and exit code `5` returned on key change
- Supports `(env:VAR)` / `${VAR}` environment variable references, and `(cmd:...)` dynamic command secret retrieval to avoid plaintext at rest
- Recommended to use SSH key authentication or jump host configuration

### Password storage warning

This tool stores passwords in **plaintext** in `config.yaml`. Please ensure:

- Config file permissions are `600` (tool sets this automatically)
- Do not commit `config.yaml` to version control
- When exporting/sharing config, note that Base64-encoded content contains plaintext passwords
- Recommended to use SSH **key authentication** to avoid saving passwords in config

## Uninstall

```bash
sudo sshm-uninstall          # makeself / install.sh installation
sudo apt remove ssh-manager  # package manager installation
```

---

License: MIT