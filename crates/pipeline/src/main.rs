use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use eap_pipeline::queue::{Queue, run_job};
use std::{
    io::{self, Write},
    path::PathBuf,
};

#[derive(Parser)]
struct Args {
    #[arg(long)]
    db: PathBuf,
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    Enqueue {
        file: PathBuf,
        #[arg(long, default_value_t = 2)]
        attempts: u8,
    },
    Drain {
        #[arg(long, default_value_t = 2)]
        workers: usize,
        #[arg(long, default_value = "python")]
        python: PathBuf,
    },
    History,
    Logs {
        #[arg(long)]
        job_id: Option<i64>,
    },
    Jobs,
    Cancel {
        id: i64,
    },
}
fn main() -> Result<()> {
    let args = Args::parse();
    let queue = Queue::open(&args.db)?;
    let mut out = io::stdout();
    match args.action {
        Action::Enqueue { file, attempts } => {
            let job = serde_json::from_slice(&std::fs::read(file)?)?;
            writeln!(out, "{}", queue.enqueue(&job, attempts)?)?;
        }
        Action::History => serde_json::to_writer(&mut out, &queue.history()?)?,
        Action::Logs { job_id } => serde_json::to_writer(&mut out, &queue.logs(job_id)?)?,
        Action::Jobs => serde_json::to_writer(&mut out, &queue.jobs()?)?,
        Action::Cancel { id } => serde_json::to_writer(&mut out, &queue.cancel(id)?)?,
        Action::Drain { workers, python } => {
            let root = std::env::current_dir()?;
            let before = queue.history()?.len();
            queue.drain(workers, |_, job| {
                run_job(job, &root, &python, None).map(drop)
            })?;
            let history = queue.history()?;
            serde_json::to_writer(&mut out, &history[before..])?;
            ensure!(
                !history[before..].iter().any(|row| row.2 == "failed"),
                "失敗したジョブがあります"
            );
        }
    }
    Ok(())
}
