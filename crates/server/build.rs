//! The web app goes into the program at compile time, so its folder must exist, if only empty.

// shortcut: Cargo compares times only, so after copying a dist with old times run "touch web/dist".
const FOLDER: &str = "../../web/dist";

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed={FOLDER}");
    std::fs::create_dir_all(FOLDER)
}
