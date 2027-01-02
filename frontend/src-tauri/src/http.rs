use once_cell::sync::Lazy;
use std::time::Duration;

const USER_AGENT: &str = concat!("Meetily/", env!("CARGO_PKG_VERSION"));

static API_CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .tcp_nodelay(true)
        .pool_max_idle_per_host(8)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()
        .expect("failed to build shared API HTTP client")
});

static DOWNLOAD_CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .tcp_nodelay(true)
        .pool_max_idle_per_host(8)
        .connect_timeout(Duration::from_secs(30))
        .build()
        .expect("failed to build shared download HTTP client")
});

static LOOPBACK_CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .no_proxy()
        .tcp_nodelay(true)
        .pool_max_idle_per_host(4)
        .connect_timeout(Duration::from_secs(10))
        .build()
        .expect("failed to build shared loopback HTTP client")
});

/// Shared pooled client for cloud/provider API calls.
pub fn api_client() -> &'static reqwest::Client {
    &API_CLIENT
}

/// Shared pooled client for large model downloads (no total request timeout).
pub fn download_client() -> &'static reqwest::Client {
    &DOWNLOAD_CLIENT
}

/// Shared pooled client for local loopback sidecars (`no_proxy`).
pub fn loopback_client() -> &'static reqwest::Client {
    &LOOPBACK_CLIENT
}

/// Default buffered write capacity for model downloads (4 MiB).
pub const DOWNLOAD_WRITE_BUFFER: usize = 4 * 1024 * 1024;

/// Pinned downloadable artifact with expected byte length and SHA-256 digest.
pub(crate) struct Artifact {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

pub(crate) fn partial(dest: &std::path::Path) -> std::path::PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

/// Download an artifact with HTTP Range resume, 4 MiB buffered async disk writes,
/// off-executor resume hashing, inline streaming SHA-256, stall timeout, and cancellation.
///
/// With `total_deadline`, that deadline alone bounds the wait for the response
/// headers, and also a slow stream that never stalls. Without it, the headers
/// must arrive within the stall timeout.
pub(crate) async fn fetch_verified_artifact<F>(
    url: &str,
    dest: &std::path::Path,
    artifact: &Artifact,
    cancel: &std::sync::atomic::AtomicBool,
    total_deadline: Option<Duration>,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(u64),
{
    use futures_util::StreamExt;
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    let check_cancelled = || {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            Err("Download cancelled.".to_string())
        } else {
            Ok(())
        }
    };
    check_cancelled()?;
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| e.to_string())?;
    }
    let stall_timeout = Duration::from_secs(30);
    let Artifact {
        name,
        size: expected_size,
        sha256: expected_sha256,
    } = *artifact;
    let part = partial(dest);
    let mut have = tokio::fs::metadata(&part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    if have > expected_size {
        let _ = tokio::fs::remove_file(&part).await;
        have = 0;
    }

    let mut hash = if have > 0 {
        check_cancelled()?;
        let part_clone = part.clone();
        tokio::task::spawn_blocking(move || -> Result<Sha256, String> {
            use std::io::Read;
            let mut file = std::fs::File::open(&part_clone).map_err(|e| e.to_string())?;
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; 1024 * 1024];
            loop {
                let n = file.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            Ok(hasher)
        })
        .await
        .map_err(|e| e.to_string())??
    } else {
        Sha256::new()
    };

    if have < expected_size {
        let client = download_client();
        let mut request = client.get(url);
        if have > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let response = match total_deadline {
            Some(deadline) => request.timeout(deadline).send().await,
            None => tokio::time::timeout(stall_timeout, request.send())
                .await
                .map_err(|_| "The download server stopped responding.".to_string())?,
        };
        let response = response
            .and_then(|response| response.error_for_status())
            .map_err(|e| e.to_string())?;
        if have > 0 && response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            have = 0;
            hash = Sha256::new();
        }
        let raw_file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(have > 0)
            .truncate(have == 0)
            .open(&part)
            .await
            .map_err(|e| e.to_string())?;
        let mut writer = tokio::io::BufWriter::with_capacity(DOWNLOAD_WRITE_BUFFER, raw_file);
        let mut stream = response.bytes_stream();
        loop {
            check_cancelled()?;
            let chunk = match tokio::time::timeout(stall_timeout, stream.next()).await {
                Err(_) => return Err("The download stalled. Try again to resume it.".into()),
                Ok(None) => break,
                Ok(Some(chunk)) => chunk.map_err(|e| e.to_string())?,
            };
            have += chunk.len() as u64;
            if have > expected_size {
                drop(writer);
                let _ = tokio::fs::remove_file(&part).await;
                return Err(format!("{name} is larger than expected."));
            }
            writer
                .write_all(&chunk)
                .await
                .map_err(|e| e.to_string())?;
            hash.update(&chunk);
            on_progress(have);
        }
        writer.flush().await.map_err(|e| e.to_string())?;
    }

    if have != expected_size {
        return Err("The download ended early. Try again to resume it.".into());
    }
    if format!("{:x}", hash.finalize()) != expected_sha256 {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(format!("{name} failed verification. Try the download again."));
    }
    tokio::fs::rename(&part, dest)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[tokio::test]
    async fn total_deadline_bounds_the_wait_for_response_headers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            // Hold the connection without sending response headers.
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        let dir = tempfile::tempdir().unwrap();
        let artifact = Artifact { name: "Test model", size: 1, sha256: "00" };
        let start = std::time::Instant::now();
        let error = fetch_verified_artifact(
            &format!("http://{endpoint}/model"),
            &dir.path().join("model.bin"),
            &artifact,
            &AtomicBool::new(false),
            Some(Duration::from_millis(50)),
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(2), "error: {error}");
        assert!(!error.is_empty());
        server.abort();
    }
}
