# Maintainer: quintin <quintin@example.com>
pkgname="ssh-manager"
pkgver="$(cat VERSION 2>/dev/null || echo "1.2.0")"
pkgrel=1
pkgdesc="Interactive SSH connection manager with pure-Rust SSH, jump hosts, and TCP probing"
arch=("x86_64" "aarch64")
license=("MIT")
depends=()
makedepends=("cargo")

backup=('etc/ssh-manager/config.yaml')

source=()
sha512sums=()

prepare() {
    if [[ ! -f "${startdir}/Cargo.toml" ]]; then
        echo "错误：找不到 ${startdir}/Cargo.toml"
        return 1
    fi
    if [[ ! -f "${startdir}/conf/config.yaml" ]]; then
        echo "错误：找不到默认配置文件 ${startdir}/conf/config.yaml"
        return 1
    fi
}

build() {
    if [[ -n "${SSHM_BIN:-}" && -x "${SSHM_BIN}" ]]; then
        return 0
    fi
    cd "${startdir}" || return 1
    cargo build --release --locked
}

package() {
    local bin_src="${SSHM_BIN:-${startdir}/target/release/sshm}"
    install -Dm755 "${bin_src}" "${pkgdir}/usr/bin/sshm"
    install -Dm644 "${startdir}/VERSION" "${pkgdir}/usr/share/ssh-manager/VERSION"

    install -Dm644 "${startdir}/completions/sshm.bash" "${pkgdir}/usr/share/bash-completion/completions/sshm"
    install -Dm644 "${startdir}/completions/_sshm" "${pkgdir}/usr/share/zsh/site-functions/_sshm"
    install -Dm644 "${startdir}/completions/sshm.fish" "${pkgdir}/usr/share/fish/vendor_completions.d/sshm.fish"
    install -Dm644 "${startdir}/doc/sshm.1" "${pkgdir}/usr/share/man/man1/sshm.1"

    install -Dm644 "${startdir}/conf/config.yaml" "${pkgdir}/etc/ssh-manager/config.yaml"
    install -Dm644 "${startdir}/conf/config.yaml" "${pkgdir}/etc/ssh-manager/config.yaml.default"

    if [[ -f "${startdir}/README.md" ]]; then
        install -Dm644 "${startdir}/README.md" "${pkgdir}/usr/share/doc/ssh-manager/README.md"
    fi
    if [[ -f "${startdir}/LICENSE" ]]; then
        install -Dm644 "${startdir}/LICENSE" "${pkgdir}/usr/share/licenses/ssh-manager/LICENSE"
    fi
}

pkgver() {
    echo "${pkgver}"
}
