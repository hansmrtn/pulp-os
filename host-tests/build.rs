#[allow(dead_code)]
#[path = "../build.rs"]
mod root_build;

fn main() {
    root_build::generate_bitmap_fonts();
}
