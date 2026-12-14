//! Pinned Cohere Transcribe 2 models and CrispASR runtime archives.
//! Sizes are bytes; digests are SHA-256.

/// One downloaded file.
pub struct Artifact {
    pub name: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// A Cohere Transcribe 2 GGUF model the user can choose.
pub struct ModelSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub memory: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    pub file: Artifact,
}

/// Platform-specific CrispASR runtime package.
pub struct RuntimeSpec {
    pub version: &'static str,
    pub url: &'static str,
    /// Folder name inside the downloaded archive.
    pub dir: &'static str,
    /// Executable name inside `dir`.
    pub binary: &'static str,
    pub archive: Artifact,
}

pub const RUNTIME_VERSION: &str = "0.8.59";

/// Pinned Apache-2.0 GGUF conversions of CohereLabs/cohere-transcribe-2.0(-nano) for CrispASR.
pub const MODELS: &[ModelSpec] = &[
    ModelSpec {
        id: "cohere-transcribe-2-nano-q8_0",
        display_name: "Cohere Transcribe 2 Nano · Q8_0",
        memory: "~1 GB memory · Fast (450M)",
        repo: "cstr/cohere-transcribe-2.0-nano-GGUF",
        revision: "e6ea048e799a67d0d41085ccb48d72f34a6aaecb",
        file: Artifact {
            name: "cohere-transcribe-2-nano-q8_0.gguf",
            size: 504_498_240,
            sha256: "190d17c4cc5eb57cea55d4b8dae41ec1c033c6f7e8a7bd1efcd526d0cc4e9037",
        },
    },
    ModelSpec {
        id: "cohere-transcribe-2-q5_k",
        display_name: "Cohere Transcribe 2 · Q5_K",
        memory: "~2 GB memory · Balanced (2B)",
        repo: "cstr/cohere-transcribe-2.0-GGUF",
        revision: "22225efed010d41d55c7b6e188111088fab07be4",
        file: Artifact {
            name: "cohere-transcribe-2-q5_k.gguf",
            size: 1_517_371_360,
            sha256: "f13ebce25f139a2cff7055b185a54238bc63f47f849ca41cedc5592a9761bb41",
        },
    },
    ModelSpec {
        id: "cohere-transcribe-2-q8_0",
        display_name: "Cohere Transcribe 2 · Q8_0",
        memory: "~3 GB memory · Highest accuracy (2B)",
        repo: "cstr/cohere-transcribe-2.0-GGUF",
        revision: "22225efed010d41d55c7b6e188111088fab07be4",
        file: Artifact {
            name: "cohere-transcribe-2-q8_0.gguf",
            size: 2_313_732_064,
            sha256: "4f9e7fa9b5af1f4f993d6984f2218ffa38502a8578dc821f99aecefbea561820",
        },
    },
];

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const CURRENT_RUNTIME: Option<RuntimeSpec> = Some(RuntimeSpec {
    version: RUNTIME_VERSION,
    url: "https://github.com/CrispStrobe/CrispASR/releases/download/v0.8.59/crispasr-macos-arm64.tar.gz",
    dir: "crispasr-macos-arm64",
    binary: "crispasr",
    archive: Artifact {
        name: "crispasr-macos-arm64.tar.gz",
        size: 19_361_740,
        sha256: "ca9f6356d01b288672d8ab2c7ecedbd8b7e87f2ed03ea31ed1aed735652dba08",
    },
});

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const CURRENT_RUNTIME: Option<RuntimeSpec> = Some(RuntimeSpec {
    version: RUNTIME_VERSION,
    url: "https://github.com/CrispStrobe/CrispASR/releases/download/v0.8.59/crispasr-macos-x86_64.tar.gz",
    dir: "crispasr-macos-x86_64",
    binary: "crispasr",
    archive: Artifact {
        name: "crispasr-macos-x86_64.tar.gz",
        size: 19_949_933,
        sha256: "f3ff75a56541c6eb52e3d388eb2149d4f30bdc60cb8005d50beec6fe37e932fe",
    },
});

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const CURRENT_RUNTIME: Option<RuntimeSpec> = Some(RuntimeSpec {
    version: RUNTIME_VERSION,
    url: "https://github.com/CrispStrobe/CrispASR/releases/download/v0.8.59/crispasr-linux-x86_64.tar.gz",
    dir: "crispasr-linux-x86_64",
    binary: "crispasr",
    archive: Artifact {
        name: "crispasr-linux-x86_64.tar.gz",
        size: 45_854_143,
        sha256: "14c0c17a2a67f2048b03f049451908dc4badc47ba4871dfa41b0c8ac91177900",
    },
});

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const CURRENT_RUNTIME: Option<RuntimeSpec> = Some(RuntimeSpec {
    version: RUNTIME_VERSION,
    url: "https://github.com/CrispStrobe/CrispASR/releases/download/v0.8.59/crispasr-linux-arm64.tar.gz",
    dir: "crispasr-linux-arm64",
    binary: "crispasr",
    archive: Artifact {
        name: "crispasr-linux-arm64.tar.gz",
        size: 30_821_648,
        sha256: "8574d95e7123f062202012d44203a26bac887f4a75d8a2bf856526a24a8c77b5",
    },
});

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const CURRENT_RUNTIME: Option<RuntimeSpec> = Some(RuntimeSpec {
    version: RUNTIME_VERSION,
    url: "https://github.com/CrispStrobe/CrispASR/releases/download/v0.8.59/crispasr-windows-x86_64-cpu.zip",
    dir: "crispasr-windows-x86_64-cpu",
    binary: "crispasr.exe",
    archive: Artifact {
        name: "crispasr-windows-x86_64-cpu.zip",
        size: 9_998_643,
        sha256: "e1e5ecb3e3bf11abedc8480a55238b98b39b2b9cf9cc60916dd550e4108a27dd",
    },
});

#[cfg(not(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "macos", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "aarch64"),
    all(target_os = "windows", target_arch = "x86_64"),
)))]
const CURRENT_RUNTIME: Option<RuntimeSpec> = None;

pub fn current_runtime() -> Option<&'static RuntimeSpec> {
    CURRENT_RUNTIME.as_ref()
}
