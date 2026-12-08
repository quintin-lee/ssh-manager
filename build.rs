fn main() {
    println!("cargo:rerun-if-changed=VERSION");
    let version = std::fs::read_to_string("VERSION")
        .expect("VERSION file must exist at crate root")
        .trim()
        .to_string();
    assert!(!version.is_empty(), "VERSION file must not be empty");
    println!("cargo:rustc-env=SSHM_VERSION={version}");
}
