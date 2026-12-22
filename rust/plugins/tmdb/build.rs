fn main() {
    println!("cargo:rerun-if-changed=../wit/mediatree-scraper.wit");
    println!("cargo:rerun-if-changed=build.rs");
}
