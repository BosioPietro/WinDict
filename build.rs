use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    for file in [
        "windict.ico",
        "windict.manifest",
        "windict-uiaccess.manifest",
        "windict-setup.manifest",
    ] {
        println!("cargo:rerun-if-changed=assets/{file}");
    }
    println!("cargo:rerun-if-env-changed=WINDICT_SETUP");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // The DLLs the executables are linked against are looked for in
    // System32 only, not beside them first: the setup and the portable
    // copy are run from the Downloads folder, where anything may have
    // left a DLL of the same name.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    // Shadow stacks (Intel CET), for the x64 executables: ARM64 has no CET
    // and its linker refuses the flag.
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64") {
        println!("cargo:rustc-link-arg-bins=/CETCOMPAT");
    }
    // Embeds the icon, the manifest and the version shown in Explorer's
    // Details tab. The `uiaccess` build asks Windows for UI access, which
    // lets the card appear above Start and Search; it only starts once
    // installed by the setup and signed by installer/uiaccess.ps1.
    // `wd` never asks for it.
    let windict = if env::var_os("CARGO_FEATURE_UIACCESS").is_some() {
        "windict-uiaccess.manifest"
    } else {
        "windict.manifest"
    };
    embed("windict", "WinDict", windict);
    embed("wd", "WinDict on the command line", "windict.manifest");
    // The setup asks for administrator rights before its window opens.
    if env::var_os("CARGO_FEATURE_SETUP").is_some() {
        embed("windict-setup", "WinDict Setup", "windict-setup.manifest");
    }
}

/// Writes `bin`'s resource script, with `manifest` from assets/ carrying
/// the crate's version, into OUT_DIR and links it into `bin` alone.
fn embed(bin: &str, description: &str, manifest: &str) {
    let assets = Path::new(&env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("assets");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let number = |name| env::var(name).unwrap().parse::<u16>().unwrap();
    let (major, minor, patch) = (
        number("CARGO_PKG_VERSION_MAJOR"),
        number("CARGO_PKG_VERSION_MINOR"),
        number("CARGO_PKG_VERSION_PATCH"),
    );
    let version = format!("{major}.{minor}.{patch}.0");

    let template = fs::read_to_string(assets.join(manifest)).unwrap();
    assert!(
        template.contains("@VERSION@"),
        "{manifest} has no @VERSION@"
    );
    let manifest_path = out.join(format!("{bin}.manifest"));
    fs::write(&manifest_path, template.replace("@VERSION@", &version)).unwrap();

    // Paths in a resource script are C strings.
    let quoted = |path: &Path| path.display().to_string().replace('\\', "\\\\");
    let commas = format!("{major},{minor},{patch},0");
    let rc = format!(
        r#"#pragma code_page(65001)
#define RT_MANIFEST 24
1 ICON "{icon}"
1 RT_MANIFEST "{manifest}"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEFLAGSMASK 0x3F
FILEFLAGS 0x0
FILEOS 0x40004
FILETYPE 0x1
FILESUBTYPE 0x0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Bosio Pietro"
      VALUE "FileDescription", "{description}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "{bin}"
      VALUE "LegalCopyright", "Copyright (c) 2026 Bosio Pietro. MIT License."
      VALUE "OriginalFilename", "{bin}.exe"
      VALUE "ProductName", "WinDict"
      VALUE "ProductVersion", "{pkg}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        icon = quoted(&assets.join("windict.ico")),
        manifest = quoted(&manifest_path),
        pkg = env::var("CARGO_PKG_VERSION").unwrap(),
    );
    let rc_path = out.join(format!("{bin}.rc"));
    fs::write(&rc_path, rc).unwrap();
    embed_resource::compile_for(&rc_path, [bin], embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
