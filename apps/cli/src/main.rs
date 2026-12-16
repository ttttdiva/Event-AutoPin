use clap::{Parser, Subcommand};
use eap_store::{
    DataRoot, StoreError, StoreResult,
    audit::audit,
    data_backup::{create_data_backup, restore_data_backup, verify_backup},
};
use std::{path::PathBuf, process::ExitCode};

#[derive(Parser)]
#[command(version, about = "Event AutoPin のデータ保全と照合")]
struct Cli {
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    /// 再変換を検査し、比較先があれば件数と内容を照合
    Audit {
        root: PathBuf,
        other: Option<PathBuf>,
    },
    /// 設定とデータを退避し、標準カットのハッシュを記録
    Backup { root: PathBuf, destination: PathBuf },
    /// バックアップのサイズとハッシュを検証
    Verify { backup: PathBuf },
    /// 復元予定を確認。--apply を付けた場合のみ書き込む
    Restore {
        backup: PathBuf,
        root: PathBuf,
        #[arg(long)]
        apply: bool,
    },
}

#[allow(clippy::print_stdout)]
fn run(action: Action) -> StoreResult<()> {
    match action {
        Action::Audit { root, other } => {
            let before = audit(&DataRoot::new(root))?;
            println!("元データ {:?}", before.counts);
            if let Some(path) = other {
                let after = audit(&DataRoot::new(path))?;
                println!("比較先 {:?}", after.counts);
                let diff = before.differences(&after);
                if !diff.is_empty() || before.counts != after.counts {
                    return Err(StoreError::Invalid(format!(
                        "照合不一致 {} 件 {:?}",
                        diff.len(),
                        diff
                    )));
                }
                println!("照合一致");
            }
        }
        Action::Backup { root, destination } => {
            let result = create_data_backup(&DataRoot::new(root), &destination, true)?;
            println!(
                "検証済み {} ファイル、標準カット {} 件 {}",
                result.files,
                result.references,
                result.dir.display()
            );
        }
        Action::Verify { backup } => {
            println!("検証済み {} ファイル", verify_backup(&backup)?.files.len())
        }
        Action::Restore {
            backup,
            root,
            apply,
        } => {
            if !root.is_dir() {
                return Err(StoreError::NotFound(root));
            }
            let result = restore_data_backup(&backup, &DataRoot::new(root), !apply)?;
            println!(
                "{} {:?}",
                if apply {
                    "復元結果"
                } else {
                    "復元予定"
                },
                result
            );
            if !result.changed_references.is_empty() {
                return Err(StoreError::Invalid(
                    "標準カットに差異があります。画像は別途確認してください".into(),
                ));
            }
        }
    }
    Ok(())
}
#[allow(clippy::print_stderr)]
fn main() -> ExitCode {
    match run(Cli::parse().action) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            match error {
                StoreError::Yaml(_) => eprintln!("設定の YAML を処理できません"),
                _ => eprintln!("{error}"),
            }
            ExitCode::FAILURE
        }
    }
}
