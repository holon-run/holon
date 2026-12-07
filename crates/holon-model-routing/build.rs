fn main() {
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    let manifest: toml::Table =
        toml::from_str(include_str!("../../Cargo.toml")).expect("valid application Cargo.toml");
    let version = manifest["package"]["version"]
        .as_str()
        .expect("application package version");
    println!("cargo:rustc-env=HOLON_PRODUCT_VERSION={version}");
}
