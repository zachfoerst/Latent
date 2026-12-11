//! Build script: locate Little CMS 2 and compile the narrow C shim over it.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=cpp/latent_cms_shim.c");
    // Without the `lcms` feature (the iOS build) there is nothing native to compile.
    if std::env::var_os("CARGO_FEATURE_LCMS").is_none() {
        return;
    }

    let probed = latent_build::probe("lcms2", "little-cms2", "2.12", "LCMS2");
    println!(
        "cargo:warning=latent-color: linking Little CMS {} (pkg-config name `lcms2`)",
        probed.version
    );

    let mut build = cc::Build::new();
    build.file("cpp/latent_cms_shim.c");
    build.flag_if_supported("-std=c11");
    build.flag_if_supported("-Wall");
    build.flag_if_supported("-Wextra");
    build.flag_if_supported("-Wno-unused-parameter");
    build.opt_level(2);
    probed.add_include_to(&mut build);
    build.compile("latent_cms_shim");
}
