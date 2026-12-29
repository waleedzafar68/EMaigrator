//! Prints `openapi.json`. `scripts/openapi.sh` writes the file.

fn main() {
    println!("{}", emaigrator_server::openapi_json());
}
