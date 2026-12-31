//! Tells the program which commit it was built from, and gives the Windows one its icon and description.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.png");
    // Source unpacked inside some other repository isn't from that repository's commit.
    if git(&["ls-files", "build.rs"]).is_some() {
        name_commit();
    }
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        describe_program();
    }
}

fn name_commit() {
    let format = ["--abbrev=7", "--date=short", "--format=%h %cd"];
    if let Some(commit) = git(&[&["show", "-s"], &format[..], &["HEAD"]].concat()) {
        println!("cargo:rustc-env=QUAYLOAD_COMMIT={commit}");
    }
    // Changes with every commit and checkout.
    let log = git(&["rev-parse", "--git-path", "logs/HEAD"]);
    if let Some(log) = log.filter(|log| Path::new(log).exists()) {
        println!("cargo:rerun-if-changed={log}");
    }
}

/// `None` without git, or outside a repository.
fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

#[cfg(windows)]
fn describe_program() {
    use image::codecs::ico::{IcoEncoder, IcoFrame};
    use image::imageops::{FilterType, resize};
    let variable = |name: &str| std::env::var(name).unwrap();
    let out = std::path::PathBuf::from(variable("OUT_DIR"));

    let picture = image::open("assets/icon.png").unwrap().into_rgba8();
    let frames = [16, 20, 24, 32, 40, 48, 64, 256].map(|size| {
        let small = resize(&picture, size, size, FilterType::Lanczos3);
        IcoFrame::as_png(&small, size, size, image::ExtendedColorType::Rgba8).unwrap()
    });
    let file = std::fs::File::create(out.join("icon.ico")).unwrap();
    IcoEncoder::new(file).encode_images(&frames).unwrap();

    let version = variable("CARGO_PKG_VERSION");
    let numbers = ["MAJOR", "MINOR", "PATCH"].map(|n| variable(&format!("CARGO_PKG_VERSION_{n}")));
    let numbers = numbers.join(",");
    // gpui uses icon 1 for its windows.
    let resources = format!(
        r#"1 ICON "icon.ico"
1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
FILEOS 0x40004
FILETYPE 1
{{
    BLOCK "StringFileInfo"
    {{
        BLOCK "040904b0"
        {{
            VALUE "FileDescription", "QuayLoad"
            VALUE "ProductName", "QuayLoad"
            VALUE "OriginalFilename", "QuayLoad.exe"
            VALUE "LegalCopyright", "GPL-3.0-or-later"
            VALUE "FileVersion", "{version}"
            VALUE "ProductVersion", "{version}"
        }}
    }}
    BLOCK "VarFileInfo"
    {{
        VALUE "Translation", 0x409, 1200
    }}
}}
"#
    );
    let file = out.join("quayload.rc");
    std::fs::write(&file, resources).unwrap();
    embed_resource::compile(&file, embed_resource::ParamsIncludeDirs([&out]))
        .manifest_required()
        .unwrap();
}
