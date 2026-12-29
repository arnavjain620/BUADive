use std::path::PathBuf;

fn main() {
    let source = "../../assets/logo.png";
    println!("cargo:rerun-if-changed={source}");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let logo = image::open(source).unwrap().thumbnail(256, 256).into_rgba8();
    std::fs::write(out.join("logo.rgba"), logo.as_raw()).unwrap();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        build_panel(&out);
    }
    #[cfg(windows)]
    windows_resources(&logo, &out);
}

#[cfg(windows)]
fn windows_resources(logo: &image::RgbaImage, out: &std::path::Path) {
    let ico = out.join("buadive.ico");
    logo.save(&ico).unwrap();
    winresource::WindowsResource::new()
        .set_icon(ico.to_str().unwrap())
        .set("ProductName", "BUA Dive")
        .set("FileDescription", "BUA Dive")
        .compile().unwrap();
}

fn build_panel(out: &std::path::Path) {
    use std::process::Command;
    println!("cargo:rerun-if-changed=src/notch/panel.m");
    println!("cargo:rerun-if-changed=src/notch/placement.h");
    let arch = if std::env::var("CARGO_CFG_TARGET_ARCH").unwrap() == "aarch64" {
        "arm64"
    } else { "x86_64" };
    let object = out.join("personal_notch.o");
    assert!(Command::new("xcrun")
        .args(["clang", "-arch", arch, "-fobjc-arc", "-mmacosx-version-min=14.0",
               "-c", "src/notch/panel.m", "-o"])
        .arg(&object).status().expect("Install Xcode command line tools").success());
    println!("cargo:rustc-link-arg={}", object.display());
    println!("cargo:rustc-link-lib=framework=AppKit");
    println!("cargo:rustc-link-lib=framework=QuartzCore");
}
