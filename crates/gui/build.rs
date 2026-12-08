//! Gives scantailor-gui.exe its icon and its version information, which Explorer, the Start menu
//! and the Task Manager show. The icon of the window is set at run time (see `main.rs`).
//!
//! The resource compiler is `rc.exe` of the Windows SDK with the MSVC toolchain, and `windres`
//! (on the PATH) with the GNU one.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows::embed_resources();
    }
}

#[cfg(windows)]
mod windows {
    use std::env;
    use std::fs;
    use std::path::{Path, PathBuf};

    pub fn embed_resources() {
        let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
        let icon = manifest_dir.join("../../packaging/icons/scantailor-rust.ico");
        assert!(icon.is_file(), "{} is missing", icon.display());
        println!("cargo:rerun-if-changed={}", icon.display());

        let rc = Path::new(&env::var_os("OUT_DIR").unwrap()).join("scantailor-gui.rc");
        fs::write(&rc, resource_script(&icon)).unwrap();
        embed_resource::compile(&rc, embed_resource::NONE)
            .manifest_required()
            .unwrap_or_else(|e| panic!("could not compile the resources of scantailor-gui: {e}"));
    }

    fn resource_script(icon: &Path) -> String {
        // Both resource compilers take forward slashes, which need no escaping.
        let icon = icon.display().to_string().replace('\\', "/");
        let version = env::var("CARGO_PKG_VERSION").unwrap();
        // The numbers of the version, without a pre-release suffix: 0,2,0,0 of 0.2.0-beta.1.
        let numbers = ["MAJOR", "MINOR", "PATCH"]
            .map(|part| env::var(format!("CARGO_PKG_VERSION_{part}")).unwrap())
            .join(",");
        // No #include: the constants of winver.h are spelled out (VOS_NT_WINDOWS32, VFT_APP,
        // English with Unicode strings).
        format!(
            r#"1 ICON "{icon}"

1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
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
            VALUE "CompanyName", "ScanTailor Rust contributors"
            VALUE "FileDescription", "ScanTailor Rust"
            VALUE "FileVersion", "{version}"
            VALUE "InternalName", "scantailor-gui"
            VALUE "LegalCopyright", "GPL-3.0-or-later"
            VALUE "OriginalFilename", "scantailor-gui.exe"
            VALUE "ProductName", "ScanTailor Rust"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
        )
    }
}
