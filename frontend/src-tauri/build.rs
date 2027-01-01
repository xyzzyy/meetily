#[path = "build/ffmpeg.rs"]
mod ffmpeg;
#[path = "build/onnxruntime.rs"]
mod onnxruntime;

fn main() {
    // Use Cargo's exact target, including architecture and ABI, for sidecar names.
    println!("cargo:rustc-env=MEETILY_TARGET_TRIPLE={}", std::env::var("TARGET").unwrap());

    #[cfg(target_os = "macos")]
    {
        println!("cargo:rustc-link-lib=framework=AVFoundation");
        println!("cargo:rustc-link-lib=framework=Cocoa");
        println!("cargo:rustc-link-lib=framework=Foundation");
    }

    // Download and bundle FFmpeg binary at build-time to eliminate runtime download delays
    ffmpeg::ensure_ffmpeg_binary();
    onnxruntime::ensure_onnxruntime_runtime();

    // tauri-build always watches `capabilities/`. Our capabilities are in
    // tauri.conf.json, but the folder must exist: Cargo reruns a build script
    // on every build while a watched path is missing.
    tauri_build::build()
}
