//! SQLite は遷移と履歴を同時に確定する。実行中の排他はプロセス終了で解放する。
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, named_params, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Ping,
    ValidateCrawl,
    RunMainPipeline,
    ExtractTwitterCatalogs,
    ParseSitePreview,
    ReparseWithFeedback,
    ReprocessCircleFromPost,
    ReprocessCircleFromImage,
    /// マップ画像の OCR からサークルのピンを自動配置する（結果の差分を `event.json` へ適用する）。
    AutoPlaceMapPins,
    /// Unlimited OCR の専用環境の診断（読み取りのみ）。
    UnlimitedOcrDoctor,
    CreateMobileZip,
    CreateMobileFullSyncZip,
    Thumbnail,
}

const REPROCESS_POST: &str = "reprocess_circle_from_post";
const REPROCESS_IMAGE: &str = "reprocess_circle_from_image";
const REPROCESS_TASK: &str =
    "CASE WHEN json_valid(task) THEN json_extract(task, '$.kind') END IN (:post, :image)";

#[derive(Serialize, Deserialize)]
pub struct Job {
    pub kind: Kind,
    pub payload: Value,
}
#[derive(Clone)]
pub struct Queue(PathBuf);
pub type JobRow = (i64, String, String, u32, u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobDetail {
    pub id: i64,
    pub kind: String,
    pub resource: String,
    pub state: String,
    pub attempt: u32,
    pub max_attempts: u32,
}

impl JobDetail {
    /// 実行を開始した再処理は、保存済みジョブを再送せず入力から予約し直す。
    pub fn requires_new_input(&self) -> bool {
        self.attempt > 0 && matches!(self.kind.as_str(), REPROCESS_POST | REPROCESS_IMAGE)
    }
}

fn sensitive(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.iter().any(|(k, v)| {
            let key = k.to_ascii_lowercase().replace(['_', '-'], "");
            ([
                "password",
                "apikey",
                "secret",
                "token",
                "authorization",
                "cookie",
                "cookies",
            ]
            .iter()
            .any(|word| key.ends_with(word))
                && !v.is_null())
                || sensitive(v)
        }),
        Value::Array(a) => a.iter().any(sensitive),
        _ => false,
    }
}
/// 同時に実行しない単位。同じ資源のジョブは一つずつ流れ、別の資源は並列に流れる。
/// X おしながき収集は結果を別フォルダへ出すが、`event.json` を更新するため、
/// 同じイベントフォルダへの巡回と同じ資源にする。
pub fn resource_of(job: &Job) -> String {
    let p = &job.payload;
    match job.kind {
        // イベントのフォルダを書き換えない読み取り系は、他のジョブを待たせない。
        Kind::Ping
        | Kind::UnlimitedOcrDoctor
        | Kind::ParseSitePreview
        | Kind::ReparseWithFeedback => uuid::Uuid::new_v4().to_string(),
        Kind::Thumbnail => p["destination"].as_str().unwrap_or_default().to_owned(),
        Kind::AutoPlaceMapPins => p["event_json"]
            .as_str()
            .and_then(|file| Path::new(file).parent())
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_else(|| p["event_dir"].as_str().unwrap_or_default().to_owned()),
        Kind::ExtractTwitterCatalogs => p["event_file"]
            .as_str()
            .and_then(|file| Path::new(file).parent())
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_else(|| p["output_dir"].as_str().unwrap_or_default().to_owned()),
        _ => p["output_dir"].as_str().unwrap_or_default().to_owned(),
    }
    .replace('\\', "/")
    .trim_end_matches('/')
    .to_lowercase()
}

impl Queue {
    /// ジョブの実行ログへ 1 行足す。結果の本文や認証情報は渡さないこと。
    pub fn log(&self, job_id: i64, level: &str, message: &str) -> Result<()> {
        let message: String = message.chars().take(500).collect();
        self.connect()?.execute(
            "INSERT INTO logs(job_id,at,level,message) VALUES(?,unixepoch(),?,?)",
            params![job_id, level, message],
        )?;
        Ok(())
    }
    pub fn open(path: &Path) -> Result<Self> {
        let q = Self(path.into());
        q.connect()?.execute_batch("
 PRAGMA journal_mode = WAL;
 CREATE TABLE IF NOT EXISTS jobs(
 id INTEGER PRIMARY KEY, task TEXT NOT NULL, resource TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'queued',
 attempt INTEGER NOT NULL DEFAULT 0, max_attempts INTEGER NOT NULL, due INTEGER NOT NULL DEFAULT 0);
 CREATE TABLE IF NOT EXISTS history(id INTEGER, at INTEGER,state TEXT,attempt INTEGER);
 CREATE TABLE IF NOT EXISTS logs(id INTEGER PRIMARY KEY, job_id INTEGER NOT NULL, at INTEGER NOT NULL, level TEXT NOT NULL, message TEXT NOT NULL);
 CREATE TRIGGER IF NOT EXISTS transitions AFTER UPDATE OF state ON jobs BEGIN
 INSERT INTO history VALUES(new.id,unixepoch(),new.state,new.attempt); END;
 CREATE TRIGGER IF NOT EXISTS submitted AFTER INSERT ON jobs BEGIN
 INSERT INTO history VALUES(new.id,unixepoch(),new.state,0); END;")?;
        Ok(Self(path.canonicalize()?))
    }
    fn connect(&self) -> Result<Connection> {
        let c = Connection::open(&self.0)?;
        c.busy_timeout(Duration::from_secs(10))?;
        Ok(c)
    }
    pub fn enqueue(&self, job: &Job, attempts: u8) -> Result<i64> {
        ensure!(
            attempts > 0 && job.payload.is_object() && !sensitive(&job.payload),
            "入力形式または認証情報を確認してください"
        );
        let resource = resource_of(job);
        let attempts = if matches!(
            job.kind,
            Kind::ReprocessCircleFromPost | Kind::ReprocessCircleFromImage
        ) {
            1
        } else {
            attempts
        };
        let c = self.connect()?;
        c.execute(
            "INSERT INTO jobs(task,resource,max_attempts) VALUES(?,?,?)",
            params![serde_json::to_string(job)?, resource, attempts],
        )?;
        Ok(c.last_insert_rowid())
    }
    pub fn history(&self) -> Result<Vec<(i64, i64, String, u32)>> {
        let c = self.connect()?;
        let mut stmt = c.prepare("SELECT id,at,state,attempt FROM history ORDER BY rowid")?;
        Ok(stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub fn logs(&self, job_id: Option<i64>) -> Result<Vec<(i64, i64, String, String)>> {
        let c = self.connect()?;
        if let Some(id) = job_id {
            let mut stmt =
                c.prepare("SELECT job_id,at,level,message FROM logs WHERE job_id=? ORDER BY id")?;
            let rows = stmt
                .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            return Ok(rows);
        }
        let mut stmt = c.prepare("SELECT job_id,at,level,message FROM logs ORDER BY id")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
    pub fn jobs(&self) -> Result<Vec<JobRow>> {
        let c = self.connect()?;
        let mut stmt =
            c.prepare("SELECT id,resource,state,attempt,max_attempts FROM jobs ORDER BY id")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
    pub fn job_details(&self) -> Result<Vec<JobDetail>> {
        let c = self.connect()?;
        let mut stmt = c.prepare(
            "SELECT id,task,resource,state,attempt,max_attempts FROM jobs ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let task_json: String = r.get(1)?;
                let kind = serde_json::from_str::<Value>(&task_json)
                    .ok()
                    .and_then(|v| v.get("kind").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| "unknown".into());
                Ok(JobDetail {
                    id: r.get(0)?,
                    kind,
                    resource: r.get(2)?,
                    state: r.get(3)?,
                    attempt: r.get(4)?,
                    max_attempts: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
    pub fn retry(&self, id: i64) -> Result<bool> {
        let c = self.connect()?;
        let updated = c.execute(
            &format!(
                "UPDATE jobs SET state='retry', due=0,
                    max_attempts=CASE WHEN attempt>=max_attempts THEN attempt+1 ELSE max_attempts END
                 WHERE id=:id AND state IN ('failed','cancelled')
                 AND NOT (attempt>0 AND ({REPROCESS_TASK}))"
            ),
            named_params! {":id": id, ":post": REPROCESS_POST, ":image": REPROCESS_IMAGE},
        )?;
        if updated > 0 {
            let _ = c.execute(
                "INSERT INTO logs(job_id,at,level,message) VALUES(?,unixepoch(),'info','再試行を予約しました')",
                [id],
            );
        }
        Ok(updated > 0)
    }
    pub fn cancel(&self, id: i64) -> Result<bool> {
        let c = self.connect()?;
        let updated = c.execute(
            "UPDATE jobs SET state='cancelled' WHERE id=? AND state IN ('queued','retry')",
            [id],
        )?;
        if updated > 0 {
            let _ = c.execute(
                "INSERT INTO logs(job_id,at,level,message) VALUES(?,unixepoch(),'info','キャンセルされました')",
                [id],
            );
        }
        Ok(updated > 0)
    }
    /// 結果の本文はコールバック内で消費する。ログには保存しない。
    pub fn drain(&self, workers: usize, run: impl Fn(i64, Job) -> Result<()> + Sync) -> Result<()> {
        ensure!((1..=32).contains(&workers));
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(format!("{}.lock", self.0.display()))?;
        lock.try_lock()?;
        let mut connection = self.connect()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 旧キューの試行上限や再試行待ちを移行する。実行開始後の再処理は外部で完了した可能性がある。
        let started =
            format!("state IN ('running','retry','queued') AND attempt>0 AND ({REPROCESS_TASK})");
        let reprocess_params = named_params! {":post": REPROCESS_POST, ":image": REPROCESS_IMAGE};
        tx.execute(
            &format!(
                "INSERT INTO logs(job_id,at,level,message)
                 SELECT id,unixepoch(),'warn','再処理の実行結果を確認できません。再送信していません'
                 FROM jobs WHERE {started}"
            ),
            reprocess_params,
        )?;
        tx.execute(
            &format!("UPDATE jobs SET state='failed', max_attempts=attempt WHERE {started}"),
            reprocess_params,
        )?;
        tx.execute(
            &format!(
                "UPDATE jobs SET max_attempts=1
                 WHERE state IN ('queued','retry') AND attempt=0 AND max_attempts<>1
                   AND ({REPROCESS_TASK})"
            ),
            reprocess_params,
        )?;
        tx.execute(
            "UPDATE jobs SET state=CASE WHEN attempt>=max_attempts THEN 'failed' ELSE 'retry' END
             WHERE state='running'",
            [],
        )?;
        tx.commit()?;
        thread::scope(|s| {
            let handles: Vec<_> = (0..workers)
                .map(|_| s.spawn(|| self.worker(&run)))
                .collect();
            for h in handles {
                h.join()
                    .map_err(|_| anyhow::anyhow!("ワーカー異常終了"))??;
            }
            Ok(())
        })
    }
    fn worker(&self, run: &impl Fn(i64, Job) -> Result<()>) -> Result<()> {
        let c = self.connect()?;
        loop {
            let claim = c
                .query_row(
                    "UPDATE jobs SET state='running', attempt=attempt+1 WHERE id=(
 SELECT id FROM jobs j WHERE state IN ('queued','retry') AND due<=unixepoch()
 AND NOT EXISTS(SELECT 1 FROM jobs busy WHERE busy.resource=j.resource AND busy.state='running')
 ORDER BY id LIMIT 1) RETURNING id,task",
                    [],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;
            let Some((id, task)) = claim else {
                if !c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM jobs WHERE state IN ('queued','retry'))",
                    [],
                    |r| r.get::<_, bool>(0),
                )? {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(150));
                continue;
            };
            let _ = c.execute(
                "INSERT INTO logs(job_id,at,level,message) VALUES(?,unixepoch(),'info','開始')",
                [id],
            );
            let outcome = run(id, serde_json::from_str(&task)?);
            let ok = outcome.is_ok();
            if let Err(ref err) = outcome {
                let msg: String = err.to_string().chars().take(500).collect();
                let _ = c.execute(
                    "INSERT INTO logs(job_id,at,level,message) VALUES(?,unixepoch(),'error',?)",
                    params![id, msg],
                );
            } else {
                let _ = c.execute(
                    "INSERT INTO logs(job_id,at,level,message) VALUES(?,unixepoch(),'info','完了')",
                    [id],
                );
            }
            c.execute("UPDATE jobs SET state=CASE WHEN ? THEN 'done' WHEN attempt>=max_attempts THEN 'failed' ELSE 'retry' END,
 due=unixepoch()+(1 << min(attempt-1,6)) WHERE id=?",params![ok,id])?;
        }
    }
}

pub fn execute(job: Job, root: &Path, python: &Path, timeout: Option<Duration>) -> Result<Value> {
    execute_inner(job, root, python, timeout, &mut None)
}

fn execute_inner(
    mut job: Job,
    root: &Path,
    python: &Path,
    timeout: Option<Duration>,
    pending_cut: &mut Option<Job>,
) -> Result<Value> {
    let started = std::time::Instant::now();
    match job.kind {
        Kind::Thumbnail => {
            #[derive(Deserialize)]
            struct Thumbnail {
                source: PathBuf,
                destination: PathBuf,
                edge: u32,
            }
            let t: Thumbnail = serde_json::from_value(job.payload)?;
            crate::imaging::thumbnail(&t.source, &t.destination, t.edge)?;
            return Ok(serde_json::json!({"status": "ok"}));
        }
        Kind::CreateMobileZip => {
            let params: crate::export::MobileZipParams = serde_json::from_value(job.payload)?;
            let report = crate::export::create_mobile_zip(&params)?;
            return Ok(serde_json::to_value(report)?);
        }
        Kind::CreateMobileFullSyncZip => {
            let params: crate::export::FullSyncZipParams = serde_json::from_value(job.payload)?;
            let report = crate::export::create_mobile_full_sync_zip(&params)?;
            return Ok(serde_json::to_value(report)?);
        }
        Kind::ExtractTwitterCatalogs => {
            return crate::extract_catalogs::execute(&job.payload, root, python, timeout);
        }
        Kind::ValidateCrawl => {
            if let Some(result) = crate::validate_crawl::validate(&job.payload)? {
                return Ok(result);
            }
        }
        Kind::RunMainPipeline => crate::main_pipeline::prepare(&mut job.payload)?,
        Kind::ParseSitePreview | Kind::ReparseWithFeedback => {
            crate::preview_bridge::prepare(job.kind, &mut job.payload)?;
        }
        Kind::ReprocessCircleFromPost | Kind::ReprocessCircleFromImage => {
            crate::reprocess::prepare(job.kind, &mut job.payload, root)?;
        }
        Kind::UnlimitedOcrDoctor => {
            if let Some(result) = crate::ocr_doctor::diagnose(&job.payload, root, timeout)? {
                return Ok(result);
            }
        }
        Kind::Ping | Kind::AutoPlaceMapPins => {}
    }
    let kind = serde_json::to_value(job.kind)?;
    // 投稿の期限は Python 内の処理だけでなく、Rust に移した前後処理にも適用する。
    let limit = if job.kind == Kind::ReprocessCircleFromPost {
        let ms = &job.payload["reprocess_deadline_ms"];
        let ms = ms
            .as_f64()
            .or_else(|| ms.as_str()?.trim().parse().ok())
            .unwrap_or(600_000.);
        ensure!(
            ms.is_finite() && ms >= 0.,
            "reprocess_deadline_ms が不正です"
        );
        let budget = Duration::from_secs_f64(ms.min(600_000.) / 1000.);
        Some(timeout.map_or(budget, |t| t.min(budget)))
    } else {
        timeout
    };
    let remaining = if job.kind == Kind::ReprocessCircleFromPost {
        limit.map(|t| t.saturating_sub(started.elapsed()))
    } else {
        timeout
    };
    ensure!(
        remaining != Some(Duration::ZERO),
        "ジョブの実行期限を過ぎました"
    );
    let mut result = invoke_bridge(
        kind.as_str().unwrap_or_default(),
        &job.payload,
        root,
        python,
        remaining,
        Some(job.kind),
    )?;
    if result["status"] != "ok" {
        anyhow::bail!("{}", crate::crawl::failure_reason(&result));
    }
    match job.kind {
        Kind::RunMainPipeline => crate::main_pipeline::finish(result),
        Kind::ParseSitePreview | Kind::ReparseWithFeedback => {
            crate::preview_bridge::finish(job.kind, result)
        }
        Kind::ReprocessCircleFromPost | Kind::ReprocessCircleFromImage => {
            let register = crate::reprocess::finish(job.kind, &job.payload, &mut result, root)?;
            ensure!(
                limit.is_none_or(|t| started.elapsed() < t),
                "再処理の実行期限を過ぎました"
            );
            if register {
                *pending_cut = Some(job);
            }
            Ok(result)
        }
        _ => Ok(result),
    }
}

/// `src.commands.desktop_bridge` を 1 回呼び、最後の JSON 行を返す（再試行はしない）。
/// `timeout` を渡すと、その時間で子プロセスを止める。終了コードが 0 でない時は、JSON が
/// 返っていても `status` を確認する呼び出し側へ返さず失敗にする。
pub fn call_bridge(
    job_name: &str,
    payload: &Value,
    root: &Path,
    python: &Path,
    timeout: Option<Duration>,
) -> Result<Value> {
    invoke_bridge(job_name, payload, root, python, timeout, None)
}

fn invoke_bridge(
    job_name: &str,
    payload: &Value,
    root: &Path,
    python: &Path,
    timeout: Option<Duration>,
    prepared: Option<Kind>,
) -> Result<Value> {
    let mut cmd = Command::new(python);
    let mut payload_file = tempfile::NamedTempFile::new()?;
    // 保存済みの入力や親の環境変数だけでブリッジの検証を省略させない。
    cmd.env_remove("EAP_NATIVE_REPROCESS")
        .env_remove("EAP_NATIVE_CRAWL");
    match prepared {
        Some(Kind::ReprocessCircleFromPost | Kind::ReprocessCircleFromImage)
            if payload.get("_native_reprocess").is_some() =>
        {
            cmd.env("EAP_NATIVE_REPROCESS", "1");
            // イベントの照合・保存用スナップショットは Rust 内に保持する。
            let request = crate::reprocess::bridge_request(
                payload,
                prepared == Some(Kind::ReprocessCircleFromPost),
            );
            serde_json::to_writer(&mut payload_file, &request)?;
        }
        Some(Kind::RunMainPipeline) if payload["_native_normalized"] == true => {
            cmd.env("EAP_NATIVE_CRAWL", "1");
            serde_json::to_writer(&mut payload_file, payload)?;
        }
        _ => serde_json::to_writer(&mut payload_file, payload)?,
    }
    cmd.current_dir(root)
        .args([
            "-B",
            "-m",
            "src.commands.desktop_bridge",
            "--job",
            job_name,
            "--payload",
        ])
        .arg(payload_file.path());
    let (status, stdout, stderr) = run_python(cmd, timeout)?;
    let last_line = stdout
        .split(|b| *b == b'\n')
        .rev()
        .find(|l| !l.iter().all(u8::is_ascii_whitespace))
        .unwrap_or_default();
    let Ok(result) = serde_json::from_slice::<Value>(last_line) else {
        // ブリッジが JSON を返す前に落ちた（依存不足・構文エラーなど）。最後の 1 行だけ理由として残す。
        let stderr = String::from_utf8_lossy(&stderr);
        let reason: String = stderr
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        anyhow::bail!(
            "Pythonジョブが結果を返しませんでした（終了コード {:?}）: {reason}",
            status.code()
        );
    };
    ensure!(
        status.success(),
        "{}",
        crate::crawl::failure_reason(&result)
    );
    Ok(result)
}

/// ブリッジと単体の抽出コマンドで、非表示起動と子孫を含めた期限管理を共有する。
pub(crate) fn run_python(
    mut cmd: Command,
    timeout: Option<Duration>,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    use std::io::Read;
    use std::process::Stdio;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let (status, stdout, stderr) = match timeout {
        None => {
            let output = cmd.output()?;
            (output.status, output.stdout, output.stderr)
        }
        Some(limit) => {
            let mut child = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            let drain = |stream: Option<Box<dyn Read + Send>>| {
                thread::spawn(move || {
                    let mut bytes = Vec::new();
                    if let Some(mut stream) = stream {
                        let _ = stream.read_to_end(&mut bytes);
                    }
                    bytes
                })
            };
            let out = drain(
                child
                    .stdout
                    .take()
                    .map(|s| Box::new(s) as Box<dyn Read + Send>),
            );
            let err = drain(
                child
                    .stderr
                    .take()
                    .map(|s| Box::new(s) as Box<dyn Read + Send>),
            );
            let started = std::time::Instant::now();
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if started.elapsed() >= limit {
                    // 巡回ブリッジから起動した main.py も停止し、終了後の書込みを防ぐ。
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        if let Some(windows) = std::env::var_os("SystemRoot") {
                            let _ =
                                Command::new(PathBuf::from(windows).join("System32/taskkill.exe"))
                                    .args(["/T", "/F", "/PID", &child.id().to_string()])
                                    .creation_flags(0x08000000)
                                    .output();
                        }
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!(
                        "Pythonジョブが{}秒以内に応答しませんでした（中断しました）",
                        limit.as_secs()
                    );
                }
                thread::sleep(Duration::from_millis(25));
            };
            (
                status,
                out.join().unwrap_or_default(),
                err.join().unwrap_or_default(),
            )
        }
    };
    Ok((status, stdout, stderr))
}

/// 再解析中に対象サークルが編集された場合は適用しない。他サークルの変更は取り込む。
pub fn apply_patch(path: &Path, response: &Value, backups: &Path) -> Result<()> {
    use anyhow::Context;
    use eap_core::{EventDocument, fingerprint::ExpectedBase, identity::sha256_hex};
    use eap_store::{
        crawl_lock::CrawlLock,
        events::{SaveOptions, save_event},
        generations::GenerationPolicy,
    };
    ensure!(response["status"] == "ok" && path.file_name().is_some_and(|n| n == "event.json"));
    let _guard = CrawlLock::acquire(path.parent().context("イベントのパス")?)?;
    let raw = std::fs::read(path)?;
    let mut event = EventDocument::parse(&raw)?;
    let index = usize::try_from(response["circle_index"].as_u64().context("対象の番号")?)?;
    let circle = event
        .circles_mut()
        .get_mut(index)
        .context("対象がありません")?;
    ensure!(
        circle.to_value() == response["base_circle"],
        "解析中に対象が変更されました"
    );
    for (field, value) in response["circle_patch"]
        .as_object()
        .context("差分がありません")?
    {
        circle.set(field, value.clone());
    }
    save_event(
        path,
        &event,
        &SaveOptions {
            expected: ExpectedBase {
                sha256: Some(sha256_hex(&raw)),
                ..Default::default()
            },
            backup: Some(GenerationPolicy::new(backups, 5)),
            style: None,
        },
    )?;
    Ok(())
}

/// 自動ピン配置の適用結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PinPatchReport {
    /// ピンを書き込んだサークル数。
    pub applied: usize,
    /// 解析中に編集されたため書き込まなかったサークル数。
    pub skipped_changed: usize,
}

/// 自動ピン配置の結果（`circle_patches`）を `event.json` へ適用する。サークルごとに、解析時の
/// 内容（`base_circle`）と今の内容が同じときだけ `changes` を書く。解析中に編集されたサークルは
/// 触らない（他のサークルの変更は取り込む）。1 件も書かないときは保存しない。
pub fn apply_pin_patches(path: &Path, response: &Value, backups: &Path) -> Result<PinPatchReport> {
    use anyhow::Context;
    use eap_core::{EventDocument, fingerprint::ExpectedBase, identity::sha256_hex};
    use eap_store::{
        crawl_lock::CrawlLock,
        events::{SaveOptions, save_event},
        generations::GenerationPolicy,
    };
    ensure!(response["status"] == "ok" && path.file_name().is_some_and(|n| n == "event.json"));
    let patches = response["circle_patches"]
        .as_array()
        .context("ピンの差分がありません")?;
    let _guard = CrawlLock::acquire(path.parent().context("イベントのパス")?)?;
    let raw = std::fs::read(path)?;
    let mut event = EventDocument::parse(&raw)?;
    let mut report = PinPatchReport::default();
    for patch in patches {
        let index = usize::try_from(patch["circle_index"].as_u64().context("対象の番号")?)?;
        let circle = event
            .circles_mut()
            .get_mut(index)
            .context("対象がありません")?;
        if circle.to_value() != patch["base_circle"] {
            report.skipped_changed += 1;
            continue;
        }
        for (field, value) in patch["changes"].as_object().context("差分がありません")? {
            circle.set(field, value.clone());
        }
        report.applied += 1;
    }
    if report.applied > 0 {
        save_event(
            path,
            &event,
            &SaveOptions {
                expected: ExpectedBase {
                    sha256: Some(sha256_hex(&raw)),
                    ..Default::default()
                },
                backup: Some(GenerationPolicy::new(backups, 5)),
                style: None,
            },
        )?;
    }
    Ok(report)
}

pub fn run_job(job: Job, root: &Path, python: &Path, timeout: Option<Duration>) -> Result<Value> {
    use anyhow::Context;
    if job.kind == Kind::AutoPlaceMapPins {
        let event = job.payload["event_json"]
            .as_str()
            .map(|file| root.join(file))
            .context("event.json が必要です")?;
        let mut response = execute(job, root, python, timeout)?;
        let report = apply_pin_patches(
            &event,
            &response,
            &eap_store::DataRoot::new(root).generation_backups_dir(),
        )?;
        response["applied_count"] = report.applied.into();
        response["skipped_changed_count"] = report.skipped_changed.into();
        return Ok(response);
    }
    let path = if matches!(
        job.kind,
        Kind::ReprocessCircleFromPost | Kind::ReprocessCircleFromImage
    ) {
        let Some(event) = job.payload["event_json"].as_str() else {
            anyhow::bail!("event.json が必要です")
        };
        Some(root.join(event))
    } else {
        None
    };
    let mut pending_cut = None;
    let response =
        execute_inner(job, root, python, timeout, &mut pending_cut).map_err(|error| {
            if path.is_some() {
                anyhow::anyhow!("外部再処理の結果を確認できません。再送信していません: {error}")
            } else {
                error
            }
        })?;
    if let Some(path) = path {
        apply_patch(
            &path,
            &response,
            &eap_store::DataRoot::new(root).generation_backups_dir(),
        )
        .map_err(|error| {
            anyhow::anyhow!("解析結果の取得後にイベントへの反映が失敗しました: {error}")
        })?;
        if let Some(job) = pending_cut {
            crate::reprocess::register_cut(job.kind, &job.payload, &response, root);
        }
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn old_and_new_queues_do_not_resend_started_circle_reprocess_jobs() -> Result<()> {
        let root = tempfile::tempdir()?;
        let queue = Queue::open(&root.path().join("jobs.sqlite"))?;
        let connection = queue.connect()?;
        let prior = |kind, state, attempt| -> Result<i64> {
            let task = Job {
                kind,
                payload: serde_json::json!({}),
            };
            connection.execute(
                "INSERT INTO jobs(task,resource,state,attempt,max_attempts) VALUES(?,'fixture',?,?,2)",
                params![serde_json::to_string(&task)?, state, attempt],
            )?;
            Ok(connection.last_insert_rowid())
        };
        let interrupted = prior(Kind::ReprocessCircleFromPost, "running", 1)?;
        let old_retry = prior(Kind::ReprocessCircleFromImage, "retry", 1)?;
        let never_run = prior(Kind::ReprocessCircleFromPost, "cancelled", 0)?;
        let local = prior(Kind::Thumbnail, "running", 1)?;
        let fresh = queue.enqueue(
            &Job {
                kind: Kind::ReprocessCircleFromImage,
                payload: serde_json::json!({}),
            },
            3,
        )?;
        assert!(queue.retry(never_run)?);

        let executed = Mutex::new(Vec::new());
        queue.drain(2, |id, job| {
            executed
                .lock()
                .map_err(|_| anyhow::anyhow!("実行記録を取得できません"))?
                .push(id);
            ensure!(job.kind == Kind::Thumbnail, "外部処理の結果不明");
            Ok(())
        })?;
        let mut executed = executed
            .into_inner()
            .map_err(|_| anyhow::anyhow!("実行記録を取得できません"))?;
        executed.sort_unstable();
        assert_eq!(executed, [never_run, local, fresh]);
        for job in queue.job_details()? {
            if job.id == local {
                assert_eq!(job.state, "done");
                assert_eq!(job.attempt, 2);
            } else {
                assert_eq!(job.state, "failed");
                assert_eq!((job.attempt, job.max_attempts), (1, 1));
                assert!(job.requires_new_input());
                assert!(!queue.retry(job.id)?);
            }
        }
        for id in [interrupted, old_retry] {
            assert!(queue.logs(Some(id))?.iter().any(|(_, _, level, message)| {
                level == "warn" && message.contains("再送信していません")
            }));
        }
        Ok(())
    }
}
