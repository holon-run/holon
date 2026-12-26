#[path = "../../build.rs"]
#[allow(dead_code)]
mod application_build;

fn main() {
    println!("cargo:rerun-if-changed=../../build.rs");
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    let manifest: toml::Table =
        toml::from_str(include_str!("../../Cargo.toml")).expect("valid application Cargo.toml");
    let manifest_version = manifest["package"]["version"]
        .as_str()
        .expect("application package version");
    let version = application_build::resolve_product_version(manifest_version);
    println!("cargo:rustc-env=HOLON_PRODUCT_VERSION={version}");
}
