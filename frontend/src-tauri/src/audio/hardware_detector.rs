#[cfg(any(target_os = "windows", test))]
use std::path::Path;
use std::sync::OnceLock;
use log::info;

/// Hardware capabilities for audio processing optimization
#[derive(Debug, Clone, PartialEq)]
pub struct HardwareProfile {
    pub cpu_cores: u8,
    pub has_gpu_acceleration: bool,
    pub gpu_type: GpuType,
    pub memory_gb: u8,
    pub performance_tier: PerformanceTier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuType {
    None,
    Metal,      // Apple Silicon
    Cuda,       // NVIDIA
    Vulkan,     // AMD/Intel
    OpenCL,     // Generic GPU compute
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerformanceTier {
    Low,      // CPU-only, limited resources
    Medium,   // CPU-only but powerful, or basic GPU
    High,     // Dedicated GPU with good compute
    Ultra,    // High-end hardware with fast GPU
}

/// Adaptive Whisper configuration based on hardware
#[derive(Debug, Clone)]
pub struct AdaptiveWhisperConfig {
    pub beam_size: usize,
    pub temperature: f32,
    pub max_threads: Option<usize>,
}

static HARDWARE_PROFILE: OnceLock<HardwareProfile> = OnceLock::new();

impl HardwareProfile {
    /// Get the detected hardware profile (cached after first call)
    pub fn detect() -> &'static HardwareProfile {
        HARDWARE_PROFILE.get_or_init(|| {
            let profile = Self::detect_hardware();
            info!("Detected hardware profile: {:?}", profile);
            profile
        })
    }

    /// Perform hardware detection
    fn detect_hardware() -> HardwareProfile {
        let cpu_cores = Self::detect_cpu_cores();
        let (has_gpu_acceleration, gpu_type) = Self::detect_gpu();
        let memory_gb = Self::detect_memory_gb();
        let performance_tier = Self::calculate_performance_tier(cpu_cores, &gpu_type, memory_gb);

        HardwareProfile {
            cpu_cores,
            has_gpu_acceleration,
            gpu_type,
            memory_gb,
            performance_tier,
        }
    }

    /// Detect number of CPU cores
    fn detect_cpu_cores() -> u8 {
        std::thread::available_parallelism()
            .map(|n| n.get().min(255) as u8)
            .unwrap_or(4) // Default to 4 cores
    }

    /// Detect GPU acceleration capabilities
    fn detect_gpu() -> (bool, GpuType) {
        // Check for Metal (Apple Silicon)
        #[cfg(target_os = "macos")]
        {
            if Self::has_metal_support() {
                return (true, GpuType::Metal);
            }
        }

        // Check for CUDA (NVIDIA)
        if Self::has_cuda_support() {
            return (true, GpuType::Cuda);
        }

        // Check for Vulkan (AMD/Intel/others)
        if Self::has_vulkan_support() {
            return (true, GpuType::Vulkan);
        }

        // Fallback to CPU-only
        (false, GpuType::None)
    }

    /// Detect total RAM in GiB, preserving the existing MEMORY_GB override.
    fn detect_memory_gb() -> u8 {
        match std::env::var("MEMORY_GB") {
            Ok(value) => value.parse().unwrap_or(8),
            Err(_) => {
                let mut system = sysinfo::System::new();
                system.refresh_memory();
                Self::memory_gb_from_bytes(system.total_memory())
            }
        }
    }

    fn memory_gb_from_bytes(total_bytes: u64) -> u8 {
        if total_bytes == 0 { return 8; }
        (total_bytes / (1024 * 1024 * 1024)).min(u8::MAX as u64) as u8
    }

    /// Calculate performance tier based on hardware
    fn calculate_performance_tier(cpu_cores: u8, gpu_type: &GpuType, memory_gb: u8) -> PerformanceTier {
        use PerformanceTier::*;
        // Firmware and the kernel reserve part of the RAM, so a 16 GB machine can
        // report just under 16 GiB. The limits are one lower for that reason.
        let powerful = memory_gb >= 15 && cpu_cores >= 8;
        match gpu_type {
            GpuType::Metal | GpuType::Cuda if powerful => Ultra,
            GpuType::Metal | GpuType::Cuda => High,
            GpuType::Vulkan | GpuType::OpenCL if memory_gb >= 11 && cpu_cores >= 6 => High,
            GpuType::Vulkan | GpuType::OpenCL => Medium,
            GpuType::None if powerful => Medium,
            GpuType::None => Low,
        }
    }

    #[cfg(target_os = "macos")]
    fn has_metal_support() -> bool {
        // Simple check for Apple Silicon (Metal is available on Intel Macs too, but less optimal for ML)
        std::env::consts::ARCH == "aarch64"
    }

    fn has_cuda_support() -> bool {
        // Check for CUDA environment or libraries
        std::env::var("CUDA_PATH").is_ok() ||
        std::env::var("CUDA_HOME").is_ok() ||
        std::path::Path::new("/usr/local/cuda").exists()
    }

    fn has_vulkan_support() -> bool {
        if std::env::var("VULKAN_SDK").is_ok() ||
            std::path::Path::new("/usr/lib/x86_64-linux-gnu/libvulkan.so").exists() ||
            std::path::Path::new("/usr/lib/libvulkan.so").exists()
        {
            return true;
        }

        #[cfg(target_os = "windows")]
        {
            return Self::has_windows_vulkan_runtime();
        }

        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    }

    #[cfg(target_os = "windows")]
    fn has_windows_vulkan_runtime() -> bool {
        for env_var in ["SystemRoot", "WINDIR"] {
            if let Ok(system_root) = std::env::var(env_var) {
                if Self::has_windows_vulkan_loader(Path::new(&system_root)) {
                    return true;
                }
            }
        }

        Self::has_windows_vulkan_loader(Path::new(r"C:\Windows"))
    }

    #[cfg(any(target_os = "windows", test))]
    fn has_windows_vulkan_loader(system_root: &Path) -> bool {
        system_root.join("System32").join("vulkan-1.dll").is_file()
    }

    /// Generate adaptive Whisper configuration based on hardware
    pub fn get_whisper_config(&self) -> AdaptiveWhisperConfig {
        // Windows uses a fixed beam size for stability.
        #[cfg(target_os = "windows")]
        let (beam_size, temperature, threads) = (2, 0.2, self.cpu_cores.min(8));
        #[cfg(not(target_os = "windows"))]
        let (beam_size, temperature, threads) = match self.performance_tier {
            PerformanceTier::Ultra => (5, 0.1, self.cpu_cores.min(8)),
            PerformanceTier::High => (3, 0.2, self.cpu_cores.min(6)),
            PerformanceTier::Medium => (2, 0.3, self.cpu_cores.min(4)),
            PerformanceTier::Low => (1, 0.4, 2),
        };
        AdaptiveWhisperConfig {
            beam_size,
            temperature,
            max_threads: Some(threads as usize),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hardware_detection() {
        let profile = HardwareProfile::detect();
        assert!(profile.cpu_cores > 0);
        // Performance optimization: remove println! from tests
        log::debug!("Detected profile: {:?}", profile);
    }

    #[test]
    fn measured_ram_reaches_the_existing_hardware_tiers() {
        let gib = 1024u64 * 1024 * 1024;
        let memory = HardwareProfile::memory_gb_from_bytes(16 * gib);
        assert_eq!(memory, 16);
        assert_eq!(HardwareProfile::calculate_performance_tier(8, &GpuType::Metal, memory), PerformanceTier::Ultra);
        assert_eq!(HardwareProfile::calculate_performance_tier(8, &GpuType::None, memory), PerformanceTier::Medium);
        assert_eq!(HardwareProfile::memory_gb_from_bytes(4 * gib), 4);
    }

    #[test]
    fn ram_conversion_does_not_overstate_capacity_or_overflow() {
        let gib = 1024u64 * 1024 * 1024;
        assert_eq!(HardwareProfile::memory_gb_from_bytes(16 * gib - 1), 15);
        assert_eq!(HardwareProfile::memory_gb_from_bytes(512 * gib), 255);
        assert_eq!(HardwareProfile::memory_gb_from_bytes(u64::MAX), 255);
        assert_eq!(HardwareProfile::memory_gb_from_bytes(0), 8);
    }

    #[test]
    fn test_whisper_config_generation() {
        let profile = HardwareProfile::detect();
        let config = profile.get_whisper_config();

        assert!(config.beam_size >= 1 && config.beam_size <= 5);
        assert!(config.temperature >= 0.0 && config.temperature <= 1.0);

        // Performance optimization: remove println! from tests
        log::debug!("Generated config: {:?}", config);
    }

    #[test]
    fn test_performance_tier_logic() {
        // Test different hardware combinations
        let low_tier = HardwareProfile::calculate_performance_tier(2, &GpuType::None, 4);
        assert_eq!(low_tier, PerformanceTier::Low);

        let high_tier = HardwareProfile::calculate_performance_tier(8, &GpuType::Metal, 16);
        assert_eq!(high_tier, PerformanceTier::Ultra);

        // A 16 GB or 12 GB machine reports a little less than that.
        let tier = |gpu, memory| HardwareProfile::calculate_performance_tier(8, &gpu, memory);
        assert_eq!(tier(GpuType::None, 15), PerformanceTier::Medium);
        assert_eq!(tier(GpuType::None, 14), PerformanceTier::Low);
        assert_eq!(tier(GpuType::Vulkan, 11), PerformanceTier::High);
    }

    #[test]
    fn hardware_detector_finds_windows_vulkan_loader_in_system32() {
        let temp_dir = tempfile::tempdir().unwrap();
        let system32 = temp_dir.path().join("System32");
        std::fs::create_dir(&system32).unwrap();
        std::fs::write(system32.join("vulkan-1.dll"), []).unwrap();

        assert!(HardwareProfile::has_windows_vulkan_loader(temp_dir.path()));
    }

    #[test]
    fn hardware_detector_rejects_missing_windows_vulkan_loader() {
        let temp_dir = tempfile::tempdir().unwrap();

        assert!(!HardwareProfile::has_windows_vulkan_loader(temp_dir.path()));
    }
}
