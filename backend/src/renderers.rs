use crate::{ApiResult, Error};
use serde_json::Value;
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
};
static WORKERS: Semaphore = Semaphore::const_new(2);

pub(crate) async fn render(
    script: &str,
    format: Option<&str>,
    snapshot: &Value,
    max: usize,
) -> ApiResult<Vec<u8>> {
    let failure = || Error::unavailable("Не удалось сформировать документ. Повторите попытку.");
    let dir = std::env::var_os("MAGNAT_RENDERER_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("scripts"));
    let python = std::env::var_os("FINANCE_REPORT_PYTHON").unwrap_or_else(|| "python3".into());
    let permit = tokio::time::timeout(Duration::from_secs(10), WORKERS.acquire())
        .await
        .map_err(|_| failure())?
        .map_err(|_| failure())?;
    let mut command = Command::new(python);
    command
        .arg(dir.join(script))
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
        )
        .env("PYTHONIOENCODING", "utf-8")
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(fonts) = std::env::var_os("REPORT_FONT_DIR") {
        command.env("REPORT_FONT_DIR", fonts);
    }
    if let Some(format) = format {
        command.arg(format);
    }
    let mut child = command.spawn().map_err(|_| failure())?;
    let mut input = child.stdin.take().ok_or_else(failure)?;
    let stdout = child.stdout.take().ok_or_else(failure)?;
    let data = serde_json::to_vec(snapshot).map_err(|_| failure())?;
    let work = async {
        let write = async move {
            input.write_all(&data).await?;
            input.shutdown().await?;
            drop(input);
            Ok::<_, std::io::Error>(())
        };
        let read = async {
            let mut result = Vec::new();
            stdout.take(max as u64 + 1).read_to_end(&mut result).await?;
            Ok::<_, std::io::Error>(result)
        };
        let (_, output) = tokio::try_join!(write, read).map_err(|_| failure())?;
        if output.is_empty() || output.len() > max {
            return Err(failure());
        }
        let status = child.wait().await.map_err(|_| failure())?;
        let signature = if format.is_none() || format == Some("pdf") {
            b"%PDF-".as_slice()
        } else {
            b"PK\x03\x04".as_slice()
        };
        if !status.success() || !output.starts_with(signature) {
            return Err(failure());
        }
        Ok(output)
    };
    let result = tokio::time::timeout(Duration::from_secs(60), work)
        .await
        .map_err(|_| failure())?;
    drop(permit);
    result
}
