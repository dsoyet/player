fn main() {
    println!("cargo:rerun-if-changed=media.c");
    cc::Build::new()
        .file("media.c")
        .opt_level(2)
        .pic(true)
        .compile("media");

    for lib in ["avformat", "avcodec", "swresample", "avutil"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    for lib in ["va-drm", "va", "asound", "m"] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
