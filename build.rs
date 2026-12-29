use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let folder = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=barlens.ico");
    // Loads DLLs only from System32, not from beside the program, where others might put them.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
        folder.join("app.manifest").display()
    );
    println!(
        "cargo:rustc-link-arg-bins={}",
        compile_resources(&folder).display()
    );
}

/// The icon with the identifier 1, and what Windows shows about the program.
fn compile_resources(folder: &Path) -> PathBuf {
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let numbers = format!("{},0", version.replace('.', ","));
    let script = format!(
        r#"1 ICON "barlens.ico"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040404B0"
    BEGIN
      VALUE "FileDescription", "BarLens"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "barlens"
      VALUE "OriginalFilename", "barlens.exe"
      VALUE "ProductName", "BarLens"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x404, 1200
  END
END
"#
    );
    let output = PathBuf::from(env::var("OUT_DIR").unwrap());
    let source = output.join("barlens.rc");
    let resources = output.join("barlens.res");
    std::fs::write(&source, script).unwrap();
    let status = Command::new(resource_compiler())
        .current_dir(folder)
        .args(["/nologo", "/fo"])
        .args([&resources, &source])
        .status()
        .expect("rc.exe should start");
    assert!(status.success(), "rc.exe failed: {status}");
    resources
}

/// The newest `rc.exe` of the Windows SDK, which the linker needs anyway.
fn resource_compiler() -> PathBuf {
    let program_files = env::var_os("ProgramFiles(x86)").unwrap_or_default();
    let versions = Path::new(&program_files).join(r"Windows Kits\10\bin");
    std::fs::read_dir(versions)
        .into_iter()
        .flatten()
        .filter_map(|version| Some(version.ok()?.path().join(r"x64\rc.exe")))
        .filter(|compiler| compiler.exists())
        .max()
        // For an SDK in another place, whose tools are in the path.
        .unwrap_or_else(|| "rc.exe".into())
}
