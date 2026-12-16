//! 配布スクリプトと同じ方法で、ビルドした EXE のバージョンを検証する。
#![cfg(windows)]

use std::{os::windows::process::CommandExt, process::Command};

#[test]
fn exe_versions_match_workspace_version() -> std::io::Result<()> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .env("EAP_TEST_EXE", env!("CARGO_BIN_EXE_event-autopin-desktop"))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$v = (Get-Item -LiteralPath $env:EAP_TEST_EXE).VersionInfo; $v.ProductVersion; $v.FileVersion",
        ])
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .collect::<Vec<_>>(),
        [version, version]
    );
    Ok(())
}
