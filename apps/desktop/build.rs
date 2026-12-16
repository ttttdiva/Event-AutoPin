use std::{env, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if env::var("CARGO_CFG_TARGET_OS")? != "windows" {
        return Ok(());
    }
    // リリース処理が更新する workspace.package.version をそのまま使う。
    let version = env!("CARGO_PKG_VERSION");
    let numbers = format!(
        "{},{},{},0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH")
    );
    let rc = PathBuf::from(env::var("OUT_DIR")?).join("version.rc");
    fs::write(
        &rc,
        format!(
            r#"1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILETYPE 1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "Event AutoPin\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "OriginalFilename", "EventAutoPin.exe\0"
            VALUE "ProductName", "Event AutoPin\0"
            VALUE "ProductVersion", "{version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
        ),
    )?;
    embed_resource::compile(rc, embed_resource::NONE)
        .manifest_required()
        .map_err(|err| format!("Windows バージョン情報を埋め込めません: {err:?}"))?;
    Ok(())
}
