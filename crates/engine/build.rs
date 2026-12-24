fn main() {
    // `sqlx::migrate!()` reads the folder, which rustc does not watch.
    println!("cargo:rerun-if-changed=migrations");
}
