use std::path::Path;
use std::{env, fs};

fn main() {
    println!("cargo:rerun-if-changed=../dongle.key");
    assert!(
        Path::new("../dongle.key").exists(),
        "dongle.key is missing, `cargo make dongle-key` creates it"
    );

    // The dongle has the same chip and bootloader as the keyboard.
    println!("cargo:rerun-if-changed=../memory.x");
    let out_dir = env::var_os("OUT_DIR").expect("OUT_DIR is not set");
    fs::copy("../memory.x", Path::new(&out_dir).join("memory.x")).expect("failed to copy memory.x");

    println!("cargo:rustc-link-search={}", Path::new(&out_dir).display());
    println!("cargo:rustc-link-arg=--nmagic");
    println!("cargo:rustc-link-arg=-Tlink.x");
}
