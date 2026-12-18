//! Seasonal sidebar icon (official builds only).
//! When MEETILY_DOODLE_URL is set at compile time, the app requests a seasonal icon over HTTPS.
//! Forks and local builds without the variable make no request.

use chrono::NaiveDate;
use reqwest::{StatusCode, Url};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use tauri::Manager;
use tokio::fs;

const DOODLE_URL: Option<&str> = option_env!("MEETILY_DOODLE_URL");
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const MAX_BYTES: usize = 256 * 1024;
const MAX_PIXELS: u32 = 512;
const MAX_REDIRECTS: usize = 2;
const TIMEOUT: Duration = Duration::from_secs(10);
const ICON_FILE: &str = "doodle.png";
const TMP_FILE: &str = "doodle.png.tmp";
const LAST_CHECK_FILE: &str = "last-check";

fn configured_url(raw: Option<&'static str>) -> Option<&'static str> {
    raw.filter(|url| url.starts_with("https://"))
}

fn redirect_allowed(origin: &Url, next: &Url, previous: usize) -> bool {
    previous <= MAX_REDIRECTS
        && next.scheme() == origin.scheme()
        && next.host_str() == origin.host_str()
        && next.port_or_known_default() == origin.port_or_known_default()
        && next.path().starts_with("/doodle/")
}

fn build_client(origin: Url, https_only: bool) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .https_only(https_only)
        .timeout(TIMEOUT)
        .referer(false)
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if redirect_allowed(&origin, attempt.url(), attempt.previous().len()) {
                attempt.follow()
            } else {
                perf_debug!("doodle: redirect rejected by origin/path/hop policy");
                attempt.stop()
            }
        }))
        .build()
}

fn is_valid_png(bytes: &[u8]) -> bool {
    if bytes.len() < 24 || bytes[..8] != PNG_SIGNATURE || &bytes[12..16] != b"IHDR" {
        return false;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    (1..=MAX_PIXELS).contains(&width) && (1..=MAX_PIXELS).contains(&height)
}

async fn fetch(client: &reqwest::Client, url: &str) -> reqwest::Result<Option<Vec<u8>>> {
    let mut response = client.get(url).send().await?;
    if response.status() != StatusCode::OK {
        perf_debug!("doodle: no icon returned (HTTP {})", response.status());
        return Ok(None);
    }
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if buf.len() + chunk.len() > MAX_BYTES {
            perf_debug!("doodle: body exceeds {} bytes (received at least {})", MAX_BYTES, buf.len() + chunk.len());
            return Ok(None);
        }
        buf.extend_from_slice(&chunk);
    }
    let valid = is_valid_png(&buf);
    if !valid {
        perf_debug!("doodle: invalid PNG header or dimensions ({} bytes, maximum {} px)", buf.len(), MAX_PIXELS);
    }
    Ok(valid.then_some(buf))
}

fn sync_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn sync(
    client: &reqwest::Client,
    url: &str,
    dir: &Path,
    today: NaiveDate,
) -> Result<Option<PathBuf>, String> {
    let _guard = sync_lock().lock().await;
    let icon = dir.join(ICON_FILE);
    let last_check = dir.join(LAST_CHECK_FILE);
    let today = today.to_string();
    if let Ok(saved_date) = fs::read_to_string(&last_check).await {
        if saved_date.trim() == today {
            return Ok(fs::try_exists(&icon)
                .await
                .map_err(|e| e.to_string())?
                .then_some(icon));
        }
    }
    fs::create_dir_all(dir).await.map_err(|e| e.to_string())?;
    let temporary = dir.join(TMP_FILE);
    let outcome = fetch(client, url).await;
    let result: std::io::Result<Option<PathBuf>> = async {
        match outcome {
            Ok(Some(bytes)) => {
                fs::write(&temporary, bytes).await?;
                fs::rename(&temporary, &icon).await?;
                fs::write(&last_check, &today).await?;
                Ok(Some(icon))
            }
            response => {
                if let Err(e) = fs::remove_file(&icon).await {
                    if e.kind() != ErrorKind::NotFound {
                        return Err(e);
                    }
                }
                if let Err(e) = response {
                    log::warn!("doodle: request failed: {e}");
                } else {
                    fs::write(&last_check, &today).await?;
                }
                Ok(None)
            }
        }
    }
    .await;
    if matches!(&result, Ok(Some(_))) {
        log::info!("doodle: saved icon");
    } else {
        log::info!("doodle: no icon");
    }
    if result.is_err() {
        let _ = fs::remove_file(&temporary).await;
    }
    result.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn doodle_sync(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let Some(url) = configured_url(DOODLE_URL) else {
        return Ok(None);
    };
    let origin = Url::parse(url).map_err(|e| e.to_string())?;
    let client = build_client(origin, true).map_err(|e| e.to_string())?;
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("doodle");
    Ok(sync(&client, url, &dir, chrono::Utc::now().date_naive())
        .await?
        .map(|path| path.to_string_lossy().into_owned()))
}
