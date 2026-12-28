use const_gen::{const_declaration, CompileConst};
use std::{env, fs, io::Read, path::Path};
use xz2::read::XzEncoder;

const VIAL_KEYBOARD_ID: [u8; 8] = [0xB9, 0xBC, 0x09, 0xB2, 0x9D, 0x37, 0x4C, 0xEA];

fn main() {
    for path in ["memory.x", "vial.json", "keyboard.toml", "dongle.key"] {
        println!("cargo:rerun-if-changed={path}");
    }
    assert!(
        Path::new("dongle.key").exists(),
        "dongle.key is missing, `cargo make dongle-key` creates it"
    );

    let out_dir = env::var_os("OUT_DIR").expect("OUT_DIR is not set");
    let out_dir = Path::new(&out_dir);
    fs::write(out_dir.join("memory.x"), include_bytes!("memory.x"))
        .expect("failed to write memory.x");
    generate_vial_config(out_dir);

    println!("cargo:rustc-link-search={}", out_dir.display());
    println!("cargo:rustc-link-arg=--nmagic");
    println!("cargo:rustc-link-arg=-Tlink.x");
    println!("cargo:rustc-link-arg=-Tdefmt.x");
    println!("cargo:rustc-linker=flip-link");
}

fn generate_vial_config(out_dir: &Path) {
    let source = fs::read_to_string("vial.json").expect("failed to read vial.json");
    let json = json::stringify(json::parse(&source).expect("invalid vial.json"));
    let mut compressed = Vec::new();
    XzEncoder::new(json.as_bytes(), 6)
        .read_to_end(&mut compressed)
        .expect("failed to compress vial.json");
    let keyboard_id = VIAL_KEYBOARD_ID.to_vec();

    let declarations = [
        const_declaration!(pub VIAL_KEYBOARD_DEF = compressed),
        const_declaration!(pub VIAL_KEYBOARD_ID = keyboard_id),
    ]
    .join("\n");

    fs::write(out_dir.join("config_generated.rs"), declarations)
        .expect("failed to write Vial config");
}
