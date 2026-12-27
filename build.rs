use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        assert!(
            version_check::is_min_version("1.100.0") == Some(true),
            "Building ContainerViewer for Windows requires Rust 1.100 or newer"
        );
        windows_resources();
    }
    let config = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app.slint", config).unwrap();
}

fn windows_resources() {
    println!("cargo:rerun-if-changed=packaging/windows/app.rc");
    println!("cargo:rerun-if-changed=packaging/windows/app.manifest");
    println!("cargo:rerun-if-changed=packaging/windows/container-viewer.ico");
    println!("cargo:rerun-if-env-changed=WINDRES");

    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let input = out.join("app.rc");
    let numeric = concat!(
        env!("CARGO_PKG_VERSION_MAJOR"),
        ",",
        env!("CARGO_PKG_VERSION_MINOR"),
        ",",
        env!("CARGO_PKG_VERSION_PATCH"),
        ",0",
    );
    let resources = include_str!("packaging/windows/app.rc")
        .replace("@NUMERIC@", numeric)
        .replace("@VERSION@", env!("CARGO_PKG_VERSION"));
    fs::write(&input, resources).unwrap();

    let target = env::var("TARGET").unwrap();
    let msvc = target.ends_with("-msvc");
    let object = out.join(if msvc { "app.res" } else { "app.o" });
    let mut command = if msvc {
        let mut rc =
            find_msvc_tools::find(&target, "rc.exe").unwrap_or_else(|| Command::new("rc.exe"));
        rc.args(["/nologo", "/fo"]).arg(&object).arg(input);
        rc
    } else {
        let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
        let mut rc = Command::new(
            env::var_os("WINDRES").unwrap_or_else(|| format!("{arch}-w64-mingw32-windres").into()),
        );
        rc.args(["-O", "coff", "-i"])
            .arg(input)
            .arg("-o")
            .arg(&object);
        rc
    };
    let status = command
        .status()
        .unwrap_or_else(|e| panic!("Cannot run {command:?}: {e}"));
    assert!(status.success(), "Resource compiler failed: {command:?}");
    println!(
        "cargo:rustc-link-arg-bin=container-viewer={}",
        object.display()
    );
}
