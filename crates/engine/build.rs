fn main() {
    // `sqlx::migrate!()` reads the folder, which rustc does not watch.
    println!("cargo:rerun-if-changed=migrations");
    // `query_file!` does not tell Cargo about every file it reads (sqlx 0.9.1).
    println!("cargo:rerun-if-changed=src/sql");
}
