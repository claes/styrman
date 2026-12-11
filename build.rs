use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn sources(path: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(path).expect("read sources") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            sources(&path, files);
        } else if path.extension().is_some_and(|s| s == "rs") {
            files.push(path);
        }
    }
}
fn main() {
    let mut files = vec![
        PathBuf::from("Cargo.toml"),
        PathBuf::from("Cargo.lock"),
        PathBuf::from("build.rs"),
    ];
    sources(Path::new("src"), &mut files);
    files.sort();
    let mut hash = Sha256::new();
    for key in ["TARGET", "PROFILE"] {
        hash.update(std::env::var(key).unwrap_or_default());
        hash.update([0]);
    }
    let compiler = std::process::Command::new(std::env::var_os("RUSTC").expect("Rust compiler"))
        .arg("--version")
        .output()
        .expect("compiler version");
    hash.update(&compiler.stdout);
    hash.update([0]);
    for path in files {
        println!("cargo:rerun-if-changed={}", path.display());
        hash.update(path.to_string_lossy().as_bytes());
        hash.update([0]);
        hash.update(fs::read(&path).expect("read build input"));
        hash.update([0]);
    }
    println!("cargo:rerun-if-changed=src");
    let fingerprint = format!("{:x}", hash.finalize());
    println!("cargo:rustc-env=WATERROWER_BUILD_ID={}", &fingerprint[..12]);
    println!("cargo:rustc-env=WATERROWER_SOURCE_SHA256={fingerprint}");
}
