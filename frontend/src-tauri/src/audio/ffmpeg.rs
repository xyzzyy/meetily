use ffmpeg_sidecar::{
    command::ffmpeg_is_installed,
    download::{check_latest_version, download_ffmpeg_package, ffmpeg_download_url, unpack_ffmpeg},
    paths::sidecar_dir,
    version::ffmpeg_version,
};
use log::{debug, error};
use once_cell::sync::Lazy;
use std::path::PathBuf;
use which::which;

#[cfg(not(windows))]
const EXECUTABLE_NAME: &str = "ffmpeg";

#[cfg(windows)]
const EXECUTABLE_NAME: &str = "ffmpeg.exe";

static FFMPEG_PATH: Lazy<Option<PathBuf>> = Lazy::new(find_ffmpeg_path_internal);

pub fn find_ffmpeg_path() -> Option<PathBuf> {
    FFMPEG_PATH.clone()
}

fn find_ffmpeg_path_internal() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok();
    let folder = executable.as_deref().and_then(std::path::Path::parent);
    if let Some(path) = folder.map(|dir| dir.join(EXECUTABLE_NAME)).filter(|p| p.is_file()) {
        return Some(path);
    }
    if let Ok(path) = which(EXECUTABLE_NAME) {
        return Some(path);
    }
    #[cfg(target_os = "macos")]
    if let Ok(home) = std::env::var("HOME") {
        let path = PathBuf::from(home).join(".local/bin").join(EXECUTABLE_NAME);
        if path.exists() {
            return Some(path);
        }
    }
    if let Ok(dir) = std::env::current_dir() {
        let path = dir.join(EXECUTABLE_NAME);
        if path.is_file() {
            return Some(path);
        }
    }

    #[cfg(target_os = "macos")]
    let resources = folder.map(|dir| dir.join("../Resources"));
    #[cfg(target_os = "linux")]
    let resources = folder.map(|dir| dir.join("lib"));
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if let Some(dir) = resources {
        let path = dir.join(EXECUTABLE_NAME);
        if path.exists() {
            return Some(path);
        }
    }

    if let Err(error) = handle_ffmpeg_installation() {
        error!("Failed to install FFmpeg: {error}");
        return None;
    }
    if let Ok(path) = which(EXECUTABLE_NAME) {
        return Some(path);
    }
    let dir = sidecar_dir().ok()?;
    let path = dir.join(EXECUTABLE_NAME);
    if path.is_file() {
        return Some(path);
    }

    // Windows archives can contain a versioned directory with a bin subdirectory.
    #[cfg(windows)]
    if let Ok(entries) = std::fs::read_dir(dir) {
        for child in entries.flatten().map(|entry| entry.path()).filter(|p| p.is_dir()) {
            for folder in [child.join("bin"), child] {
                let path = folder.join(EXECUTABLE_NAME);
                if path.exists() {
                    return Some(path);
                }
            }
        }
    }
    error!("FFmpeg not found after installation");
    None
}

fn handle_ffmpeg_installation() -> Result<(), anyhow::Error> {
    if ffmpeg_is_installed() {
        debug!("ffmpeg is already installed");
        return Ok(());
    }

    debug!("ffmpeg not found. installing...");
    match check_latest_version() {
        Ok(version) => debug!("latest version: {}", version),
        Err(e) => debug!("skipping version check due to error: {e}"),
    }

    let download_url = ffmpeg_download_url()?;
    let destination = get_ffmpeg_install_dir()?;

    debug!("downloading from: {:?}", download_url);
    let archive_path = download_ffmpeg_package(download_url, &destination)?;
    debug!("downloaded package: {:?}", archive_path);

    debug!("extracting...");
    unpack_ffmpeg(&archive_path, &destination)?;

    let version = ffmpeg_version()?;

    debug!("done! installed ffmpeg version {}", version);
    Ok(())
}

#[cfg(target_os = "macos")]
fn get_ffmpeg_install_dir() -> Result<PathBuf, anyhow::Error> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("couldn't find home directory"))?;

    let local_bin = home.join(".local").join("bin");

    // Create directory if it doesn't exist
    if !local_bin.exists() {
        debug!("creating .local/bin directory");
        std::fs::create_dir_all(&local_bin)?;

        // Check both .bashrc and .zshrc
        let shell_configs = vec![
            home.join(".bashrc"),
            home.join(".bash_profile"), // macOS often uses .bash_profile instead of .bashrc
            home.join(".zshrc"),
        ];

        for config in shell_configs {
            if config.exists() {
                let content = std::fs::read_to_string(&config)?;
                if !content.contains(".local/bin") {
                    debug!("adding .local/bin to PATH in {:?}", config);
                    std::fs::write(
                        config,
                        format!("{}\nexport PATH=\"$HOME/.local/bin:$PATH\"\n", content),
                    )?;
                }
            }
        }
    }

    Ok(local_bin)
}

// For other platforms, keep your existing installation directory logic
#[cfg(not(target_os = "macos"))]
fn get_ffmpeg_install_dir() -> Result<PathBuf, anyhow::Error> {
    // Your existing logic for other platforms
    sidecar_dir().map_err(|e| anyhow::anyhow!(e))
}
