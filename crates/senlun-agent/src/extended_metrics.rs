//! Optional collectors run once per host sample on a blocking worker.
//! GPU capabilities are detected once; Linux counters use bounded streaming reads.

#[cfg(any(target_os = "linux", test))]
use std::io::Read;
use std::time::Duration;
#[cfg(any(target_os = "linux", test))]
use std::time::Instant;
#[cfg(any(target_os = "linux", test))]
use std::{fs, path::Path};

use senlun_protocol::{GpuSnapshot, MAX_GPU_DEVICES};

use crate::system_command::{self, SystemCommand};

#[cfg(any(target_os = "linux", test))]
const MAX_PROC_BYTES: usize = 8 * 1024 * 1024;
#[cfg(any(target_os = "linux", test))]
const MAX_PROCESS_ENTRIES: usize = 131_072;
#[cfg(target_os = "linux")]
const MAX_SMALL_FILE_BYTES: u64 = 4096;
#[cfg(any(target_os = "linux", test))]
const COUNTER_BUDGET: Duration = Duration::from_millis(250);

#[derive(Clone, Default)]
pub struct ExtendedSnapshot {
    pub process_count: Option<u64>,
    pub tcp_connection_count: Option<u64>,
    pub udp_connection_count: Option<u64>,
    pub gpus: Option<Vec<GpuSnapshot>>,
}

#[derive(Clone, Copy)]
pub struct ExtendedCollector {
    enabled: bool,
    amd_enabled: bool,
    nvidia_enabled: bool,
}

impl ExtendedCollector {
    pub fn new(enabled: bool, gpu_enabled: bool) -> Self {
        let (amd_enabled, nvidia_enabled) = if enabled && gpu_enabled {
            gpu_capabilities()
        } else {
            (false, false)
        };
        Self {
            enabled,
            amd_enabled,
            nvidia_enabled,
        }
    }

    pub fn collect_local_sync(self) -> ExtendedSnapshot {
        if !self.enabled {
            return ExtendedSnapshot::default();
        }
        collect_local(self.amd_enabled)
    }

    pub async fn attach_nvidia(self, snapshot: &mut senlun_protocol::SystemSnapshot) {
        if self.enabled
            && self.nvidia_enabled
            && let Ok(body) =
                system_command::run(SystemCommand::NvidiaMetrics, Duration::from_secs(2)).await
            && let Some(mut nvidia) = parse_nvidia_metrics(&body)
        {
            let devices = snapshot.gpus.get_or_insert_with(Vec::new);
            nvidia.truncate(MAX_GPU_DEVICES.saturating_sub(devices.len()));
            devices.extend(nvidia);
        }
    }
}

#[cfg(target_os = "linux")]
fn gpu_capabilities() -> (bool, bool) {
    use std::os::unix::fs::PermissionsExt;

    let amd = fs::read_dir("/sys/class/drm").is_ok_and(|entries| {
        entries.take(128).filter_map(Result::ok).any(|entry| {
            let name = entry.file_name();
            let card = name.to_str().and_then(|name| name.strip_prefix("card"));
            let is_card = card.is_some_and(|index| {
                !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
            });
            is_card && small_file(entry.path().join("device/vendor")).as_deref() == Some("0x1002")
        })
    });
    let nvidia_device = fs::read_dir("/proc/driver/nvidia/gpus")
        .is_ok_and(|entries| entries.take(MAX_GPU_DEVICES).any(|entry| entry.is_ok()));
    let nvidia_tool = fs::metadata("/usr/bin/nvidia-smi")
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0);
    (amd, nvidia_device && nvidia_tool)
}

#[cfg(not(target_os = "linux"))]
fn gpu_capabilities() -> (bool, bool) {
    (false, false)
}

#[cfg(target_os = "linux")]
fn collect_local(gpu_enabled: bool) -> ExtendedSnapshot {
    let started = Instant::now();
    ExtendedSnapshot {
        process_count: count_processes(Path::new("/proc"), started),
        tcp_connection_count: count_sockets("/proc/net/tcp", "/proc/net/tcp6", started),
        udp_connection_count: count_sockets("/proc/net/udp", "/proc/net/udp6", started),
        gpus: gpu_enabled.then(collect_amd_gpus).flatten(),
    }
}

#[cfg(not(target_os = "linux"))]
fn collect_local(_gpu_enabled: bool) -> ExtendedSnapshot {
    ExtendedSnapshot::default()
}

#[cfg(any(target_os = "linux", test))]
fn count_processes(root: &Path, started: Instant) -> Option<u64> {
    let mut count = 0_u64;
    for (index, entry) in fs::read_dir(root).ok()?.enumerate() {
        if index >= MAX_PROCESS_ENTRIES || started.elapsed() > COUNTER_BUDGET {
            return None;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        if !name.is_empty()
            && name.as_encoded_bytes().iter().all(u8::is_ascii_digit)
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            count += 1;
        }
    }
    Some(count)
}

#[cfg(target_os = "linux")]
fn count_sockets(ipv4: &str, ipv6: &str, started: Instant) -> Option<u64> {
    let v4 = count_socket_table(fs::File::open(ipv4).ok()?, started)?;
    let v6 = match fs::File::open(ipv6) {
        Ok(file) => count_socket_table(file, started)?,
        // A kernel built without IPv6 legitimately has no IPv6 socket table.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(_) => return None,
    };
    v4.checked_add(v6)
}

#[cfg(any(target_os = "linux", test))]
// Each scan is bounded to an 8 KiB buffer; a SIMD counting dependency is unnecessary.
#[allow(clippy::naive_bytecount)]
fn count_socket_table(mut reader: impl Read, started: Instant) -> Option<u64> {
    let mut buffer = [0_u8; 8192];
    let mut bytes = 0_usize;
    let mut lines = 0_u64;
    let mut last_byte = None;
    loop {
        if started.elapsed() > COUNTER_BUDGET {
            return None;
        }
        let read = reader.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        bytes = bytes.checked_add(read)?;
        if bytes > MAX_PROC_BYTES {
            return None;
        }
        lines += buffer[..read].iter().filter(|byte| **byte == b'\n').count() as u64;
        last_byte = buffer.get(read - 1).copied();
    }
    if last_byte.is_some_and(|byte| byte != b'\n') {
        lines += 1;
    }
    // Every proc socket table includes its column header. An empty or unreadable
    // table is an unavailable capability, not a confirmed zero-socket sample.
    lines.checked_sub(1)
}

#[cfg(target_os = "linux")]
fn small_file(path: impl AsRef<Path>) -> Option<String> {
    let mut body = String::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_SMALL_FILE_BYTES + 1)
        .read_to_string(&mut body)
        .ok()?;
    if body.len() as u64 > MAX_SMALL_FILE_BYTES {
        return None;
    }
    Some(body.trim().to_owned())
}

/// Read the distribution's exact advertised version, including point releases.
/// Unsupported os-release escaping falls back to sysinfo rather than displaying it literally.
pub fn operating_system() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        small_file("/etc/os-release")
            .and_then(|body| parse_pretty_name(&body))
            .or_else(|| small_file("/usr/lib/os-release").and_then(|body| parse_pretty_name(&body)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_pretty_name(body: &str) -> Option<String> {
    let raw = body
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))?;
    let value = if let Some(quoted) = raw
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    {
        quoted
    } else if raw.contains(char::is_whitespace) || raw.contains('"') {
        return None;
    } else {
        raw
    };
    if value.is_empty()
        || value.len() > 128
        || value.contains('\\')
        || value.chars().any(char::is_control)
    {
        return None;
    }
    Some(value.to_owned())
}

fn finite_range(value: &str, minimum: f32, maximum: f32) -> Option<f32> {
    value
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|number| number.is_finite() && (minimum..=maximum).contains(number))
}

fn clamp_gpu_memory(total: Option<u64>, used: Option<u64>) -> (Option<u64>, Option<u64>) {
    let clamped_used = match (total, used) {
        (Some(total), Some(used)) => Some(used.min(total)),
        (_, used) => used,
    };
    (total, clamped_used)
}

#[cfg(target_os = "linux")]
fn collect_amd_gpus() -> Option<Vec<GpuSnapshot>> {
    let mut devices = Vec::new();
    for entry in fs::read_dir("/sys/class/drm").ok()?.take(128) {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        let Some(index) = name.to_str().and_then(|name| name.strip_prefix("card")) else {
            continue;
        };
        if index.is_empty() || !index.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let path = entry.path().join("device");
        if small_file(path.join("vendor")).as_deref() != Some("0x1002") {
            continue;
        }
        let usage_percent = small_file(path.join("gpu_busy_percent"))
            .and_then(|value| finite_range(&value, 0.0, 100.0));
        let (memory_total_bytes, memory_used_bytes) = clamp_gpu_memory(
            small_file(path.join("mem_info_vram_total")).and_then(|value| value.parse().ok()),
            small_file(path.join("mem_info_vram_used")).and_then(|value| value.parse().ok()),
        );
        let temperature_celsius = fs::read_dir(path.join("hwmon")).ok().and_then(|sensors| {
            sensors.take(16).find_map(|sensor| {
                small_file(sensor.ok()?.path().join("temp1_input"))
                    .and_then(|value| finite_range(&value, -100_000.0, 200_000.0))
                    .map(|value| value / 1000.0)
            })
        });
        if usage_percent.is_none()
            && memory_total_bytes.is_none()
            && memory_used_bytes.is_none()
            && temperature_celsius.is_none()
        {
            continue;
        }
        devices.push(GpuSnapshot {
            name: format!("AMD GPU {index}"),
            usage_percent,
            memory_total_bytes,
            memory_used_bytes,
            temperature_celsius,
        });
        if devices.len() == MAX_GPU_DEVICES {
            break;
        }
    }
    (!devices.is_empty()).then_some(devices)
}

fn parse_nvidia_metrics(body: &[u8]) -> Option<Vec<GpuSnapshot>> {
    let text = std::str::from_utf8(body).ok()?;
    let mut devices = Vec::new();
    for row in text.lines().take(MAX_GPU_DEVICES) {
        let fields: Vec<_> = row.split(',').map(str::trim).take(6).collect();
        if fields.len() != 5
            || fields[0].is_empty()
            || fields[0].len() > 128
            || fields[0].chars().any(char::is_control)
        {
            return None;
        }
        let memory = |value: &str| value.parse::<u64>().ok()?.checked_mul(1024 * 1024);
        let (memory_total_bytes, memory_used_bytes) =
            clamp_gpu_memory(memory(fields[2]), memory(fields[3]));
        devices.push(GpuSnapshot {
            name: fields[0].to_owned(),
            usage_percent: finite_range(fields[1], 0.0, 100.0),
            memory_total_bytes,
            memory_used_bytes,
            temperature_celsius: finite_range(fields[4], -100.0, 200.0),
        });
    }
    (!devices.is_empty()).then_some(devices)
}

/// Prefer systemd's established detector, then bounded Linux metadata reads.
/// Empty means unknown. We never label an unrecognized machine as bare metal.
pub async fn detect_virtualization() -> Option<String> {
    if let Ok(body) = system_command::run(SystemCommand::DetectVirt, Duration::from_secs(2)).await
        && let Some(value) = parse_detect_virt(&body)
    {
        return Some(value);
    }
    detect_virtualization_from_metadata()
}

fn parse_detect_virt(body: &[u8]) -> Option<String> {
    let value = std::str::from_utf8(body).ok()?.trim();
    if value.is_empty()
        || value == "none"
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return None;
    }
    Some(value.to_owned())
}

fn detect_virtualization_from_metadata() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        for (path, label) in [("/.dockerenv", "docker"), ("/run/.containerenv", "podman")] {
            if Path::new(path).is_file() {
                return Some(label.to_owned());
            }
        }
        if let Some(container) = small_file("/run/systemd/container")
            && matches!(
                container.as_str(),
                "docker" | "podman" | "lxc" | "lxc-libvirt" | "systemd-nspawn" | "openvz"
            )
        {
            return Some(container);
        }
        let product = small_file("/sys/class/dmi/id/product_name").unwrap_or_default();
        let vendor = small_file("/sys/class/dmi/id/sys_vendor").unwrap_or_default();
        let hypervisor = small_file("/sys/hypervisor/type").unwrap_or_default();
        let release = small_file("/proc/sys/kernel/osrelease").unwrap_or_default();
        virtualization_from_metadata(&format!("{product} {vendor} {hypervisor} {release}"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn virtualization_from_metadata(metadata: &str) -> Option<String> {
    let metadata = metadata.to_ascii_lowercase();
    for (pattern, label) in [
        ("microsoft-standard", "wsl"),
        ("vmware", "vmware"),
        ("virtualbox", "virtualbox"),
        ("innotek", "virtualbox"),
        ("kvm", "kvm"),
        ("qemu", "qemu"),
        ("xen", "xen"),
        ("amazon ec2", "amazon-ec2"),
        ("google compute engine", "google-compute"),
        ("parallels", "parallels"),
    ] {
        if metadata.contains(pattern) {
            return Some(label.to_owned());
        }
    }
    if metadata.contains("microsoft corporation") && metadata.contains("virtual machine") {
        return Some("hyper-v".to_owned());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_socket_rows_and_distinguishes_missing_data() {
        assert_eq!(
            count_socket_table(&b"header\nrow1\nrow2\n"[..], Instant::now()),
            Some(2)
        );
        assert_eq!(
            count_socket_table(&b"header\n"[..], Instant::now()),
            Some(0)
        );
        assert_eq!(count_socket_table(&b""[..], Instant::now()), None);
        assert_eq!(
            count_socket_table(
                std::io::repeat(b'x').take((MAX_PROC_BYTES + 1) as u64),
                Instant::now()
            ),
            None
        );
    }

    #[test]
    fn unsupported_gpu_values_remain_null() {
        let devices = parse_nvidia_metrics(
            b"NVIDIA Example, 13, 8192, 1024, 55\nNVIDIA Other, [N/A], [N/A], [N/A], [N/A]\n",
        )
        .unwrap();
        assert_eq!(devices[0].memory_total_bytes, Some(8192 * 1024 * 1024));
        assert_eq!(devices[0].temperature_celsius, Some(55.0));
        assert_eq!(devices[1].usage_percent, None);
        assert_eq!(devices[1].memory_used_bytes, None);
        assert_eq!(devices[1].temperature_celsius, None);
        assert!(parse_nvidia_metrics(b"bad row").is_none());
        assert_eq!(finite_range("NaN", 0.0, 100.0), None);
    }

    #[test]
    fn gpu_memory_used_is_clamped_to_total() {
        let devices = parse_nvidia_metrics(b"NVIDIA Example, 10, 4096, 5000, 50\n").unwrap();
        assert_eq!(devices[0].memory_total_bytes, Some(4096 * 1024 * 1024));
        assert_eq!(devices[0].memory_used_bytes, Some(4096 * 1024 * 1024));
        assert_eq!(
            clamp_gpu_memory(Some(100), Some(150)),
            (Some(100), Some(100))
        );
        assert_eq!(clamp_gpu_memory(None, Some(150)), (None, Some(150)));
        assert_eq!(clamp_gpu_memory(Some(100), None), (Some(100), None));
    }

    #[test]
    fn virtualization_detection_does_not_guess_bare_metal() {
        assert_eq!(virtualization_from_metadata("Dell PowerEdge"), None);
        assert_eq!(
            virtualization_from_metadata("KVM QEMU"),
            Some("kvm".to_owned())
        );
        assert_eq!(
            virtualization_from_metadata("Virtual Machine Microsoft Corporation"),
            Some("hyper-v".to_owned())
        );
    }

    #[test]
    fn fixed_virtualization_detector_output_is_validated() {
        assert_eq!(parse_detect_virt(b"kvm\n"), Some("kvm".to_owned()));
        assert_eq!(parse_detect_virt(b"none\n"), None);
        assert_eq!(parse_detect_virt(b"kvm; command\n"), None);
        assert_eq!(parse_detect_virt(b"\xff"), None);
    }

    #[test]
    fn os_release_uses_exact_pretty_name_without_interpreting_shell_content() {
        assert_eq!(
            parse_pretty_name("NAME=Ubuntu\nPRETTY_NAME=\"Ubuntu 24.04.4 LTS\"\n"),
            Some("Ubuntu 24.04.4 LTS".to_owned())
        );
        assert_eq!(parse_pretty_name("PRETTY_NAME=\"bad\\x20value\""), None);
        assert_eq!(parse_pretty_name("PRETTY_NAME=\"bad\nline\""), None);
    }

    #[test]
    fn disabled_collector_needs_no_runtime_or_gpu_detection() {
        let collector = ExtendedCollector::new(false, false);
        assert!(!collector.enabled);
        assert!(!collector.amd_enabled);
        assert!(!collector.nvidia_enabled);
    }

    #[test]
    fn count_processes_skips_non_pid_files_and_detects_missing_root() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("1")).unwrap();
        fs::create_dir(root.path().join("42")).unwrap();
        fs::create_dir(root.path().join("self")).unwrap();
        fs::write(root.path().join("99"), b"not a directory").unwrap();

        assert_eq!(count_processes(root.path(), Instant::now()), Some(2));
        assert_eq!(
            count_processes(&root.path().join("missing"), Instant::now()),
            None
        );
    }
}
