#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ProcessMemoryKib {
    pub(crate) peak_rss_kib: Option<u64>,
    pub(crate) current_rss_kib: Option<u64>,
}

pub(crate) fn current_process_memory_kib() -> ProcessMemoryKib {
    #[cfg(windows)]
    {
        read_windows_memory_kib(std::process::id())
    }
    #[cfg(not(windows))]
    {
        read_proc_self_status_kib()
    }
}

#[cfg(any(not(windows), test))]
fn parse_proc_field_kib(status: &str, prefix: &str) -> Option<u64> {
    status.lines().find_map(|line| {
        line.strip_prefix(prefix)?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
    })
}

#[cfg(any(not(windows), test))]
fn parse_proc_status_kib(status: &str) -> ProcessMemoryKib {
    ProcessMemoryKib {
        peak_rss_kib: parse_proc_field_kib(status, "VmHWM:"),
        current_rss_kib: parse_proc_field_kib(status, "VmRSS:"),
    }
}

#[cfg(not(windows))]
fn read_proc_self_status_kib() -> ProcessMemoryKib {
    std::fs::read_to_string("/proc/self/status")
        .map(|status| parse_proc_status_kib(&status))
        .unwrap_or_default()
}

#[cfg(any(windows, test))]
fn parse_windows_memory_bytes(output: &str) -> ProcessMemoryKib {
    let mut parts = output.split_whitespace();
    let peak_rss_kib = parts
        .next()
        .and_then(|value| value.parse::<u64>().ok())
        .map(|bytes| bytes / 1024);
    let current_rss_kib = parts
        .next()
        .and_then(|value| value.parse::<u64>().ok())
        .map(|bytes| bytes / 1024);
    ProcessMemoryKib {
        peak_rss_kib,
        current_rss_kib,
    }
}

#[cfg(windows)]
fn read_windows_memory_kib(pid: u32) -> ProcessMemoryKib {
    let script = format!(
        "$p = Get-Process -Id {pid} -ErrorAction Stop; \"$($p.PeakWorkingSet64) $($p.WorkingSet64)\""
    );
    let Ok(output) = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
    else {
        return ProcessMemoryKib::default();
    };
    if !output.status.success() {
        return ProcessMemoryKib::default();
    }
    String::from_utf8(output.stdout)
        .map(|text| parse_windows_memory_bytes(&text))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_status_parser_extracts_peak_and_current_kib() {
        let status = "Name:\txtask\nVmHWM:\t    9168 kB\nVmRSS:\t    8784 kB\n";
        assert_eq!(
            parse_proc_status_kib(status),
            ProcessMemoryKib {
                peak_rss_kib: Some(9168),
                current_rss_kib: Some(8784),
            }
        );
        assert_eq!(
            parse_proc_status_kib("Name:\txtask\nVmHWM:\tinvalid\n"),
            ProcessMemoryKib::default()
        );
    }

    #[test]
    fn windows_memory_parser_converts_bytes_to_kib_and_handles_invalid_output() {
        assert_eq!(
            parse_windows_memory_bytes("16777216 12582912\r\n"),
            ProcessMemoryKib {
                peak_rss_kib: Some(16_384),
                current_rss_kib: Some(12_288),
            }
        );
        assert_eq!(
            parse_windows_memory_bytes("8192\n"),
            ProcessMemoryKib {
                peak_rss_kib: Some(8),
                current_rss_kib: None,
            }
        );
        assert_eq!(
            parse_windows_memory_bytes("not-a-number 4096"),
            ProcessMemoryKib {
                peak_rss_kib: None,
                current_rss_kib: Some(4),
            }
        );
        assert_eq!(parse_windows_memory_bytes(""), ProcessMemoryKib::default());
    }

    #[cfg(any(windows, target_os = "linux", target_os = "android"))]
    #[test]
    fn current_process_memory_reports_non_zero_peak_at_least_current() {
        let memory = current_process_memory_kib();
        assert!(matches!(
            (memory.peak_rss_kib, memory.current_rss_kib),
            (Some(peak), Some(current)) if current > 0 && peak >= current
        ));
    }
}
