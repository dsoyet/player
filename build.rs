use std::{env, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    // build.sh compiles the C bridge before Cargo. Relink even when no Rust changed.
    println!("cargo:rerun-if-changed=../libmedia.a");
    for folder in [
        "..",
        "../ff/lib",
        "../../m11/stage/usr/lib",
        "../../m8/sdk/usr/lib",
    ] {
        println!(
            "cargo:rustc-link-search=native={}",
            root.join(folder).display()
        );
    }
    for lib in ["media", "avformat", "avcodec", "swresample", "avutil"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    for lib in ["va-drm", "va", "asound", "m"] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
