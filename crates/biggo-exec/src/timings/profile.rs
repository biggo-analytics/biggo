//! Process counters sampled at the boundaries of work. A missing reading stays missing,
//! so that a failed read cannot look like zero work or a sudden jump in a counter.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use super::{Step, grouped, millis};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Usage {
    cpu_ns: Option<u64>,
    rss_kib: Option<u64>,
    read: Option<u64>,
    written: Option<u64>,
}

#[cfg(target_os = "linux")]
fn counter(text: &str, field: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        line.strip_prefix(field)?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    })
}

impl Usage {
    #[cfg(target_os = "linux")]
    pub(super) fn read() -> Self {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: the timespec is writable and the clock ID counts all threads of this process.
        let ok = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut time) } == 0;
        let cpu_ns = ok.then(|| time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64);
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let io = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
        Self {
            cpu_ns,
            rss_kib: counter(&status, "VmRSS:"),
            read: counter(&io, "read_bytes:"),
            written: counter(&io, "write_bytes:"),
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn read() -> Self {
        // A Mach time unit need not be a nanosecond. Use getrusage's seconds
        // and microseconds for CPU time, and libproc for current RSS and I/O.
        fn nanos(t: libc::timeval) -> u64 {
            t.tv_sec as u64 * 1_000_000_000 + t.tv_usec as u64 * 1_000
        }
        let mut result = Self::default();
        // SAFETY: These integer-only C records admit zero initialization.
        // libproc's opaque destination points to storage for the requested
        // v2 record. Neither call retains the pointer.
        unsafe {
            let mut cpu: libc::rusage = std::mem::zeroed();
            if libc::getrusage(libc::RUSAGE_SELF, &mut cpu) == 0 {
                result.cpu_ns = Some(nanos(cpu.ru_utime) + nanos(cpu.ru_stime));
            }
            let mut io: libc::rusage_info_v2 = std::mem::zeroed();
            if libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, (&raw mut io).cast())
                == 0
            {
                result.rss_kib = Some(io.ri_resident_size / 1024);
                result.read = Some(io.ri_diskio_bytesread);
                result.written = Some(io.ri_diskio_byteswritten);
            }
        }
        result
    }

    #[cfg(windows)]
    pub(super) fn read() -> Self {
        use windows_sys::Win32::{
            Foundation::FILETIME,
            System::{
                ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
                Threading::{
                    GetCurrentProcess, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS,
                },
            },
        };
        fn ticks(t: FILETIME) -> u64 {
            (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
        }
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut memory = PROCESS_MEMORY_COUNTERS {
            cb: size,
            ..Default::default()
        };
        let mut io = IO_COUNTERS::default();
        let mut result = Self::default();
        // SAFETY: The current process pseudo-handle needs no close. Each
        // destination is a separate, initialized record of the required size.
        unsafe {
            let process = GetCurrentProcess();
            if GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) != 0 {
                // FILETIME counts 100 ns units.
                result.cpu_ns = ticks(kernel)
                    .checked_add(ticks(user))
                    .and_then(|n| n.checked_mul(100));
            }
            if GetProcessMemoryInfo(process, &mut memory, size) != 0 {
                result.rss_kib = Some(memory.WorkingSetSize as u64 / 1024);
            }
            if GetProcessIoCounters(process, &mut io) != 0 {
                result.read = Some(io.ReadTransferCount);
                result.written = Some(io.WriteTransferCount);
            }
        }
        result
    }

    pub(super) const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos", windows));

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    pub(super) fn read() -> Self {
        Self::default()
    }

    /// Add time intervals or remove a child interval. RSS is a process gauge, so keep the
    /// largest sample regardless of whether this adds a slice or removes a child.
    fn combine(self, other: Self, op: fn(u64, u64) -> u64) -> Self {
        let apply = |left: Option<u64>, right: Option<u64>| Some(op(left?, right?));
        Self {
            cpu_ns: apply(self.cpu_ns, other.cpu_ns),
            rss_kib: self.rss_kib.max(other.rss_kib),
            read: apply(self.read, other.read),
            written: apply(self.written, other.written),
        }
    }

    fn minus(self, other: Self) -> Self {
        self.combine(other, u64::saturating_sub)
    }

    pub(super) fn label(self) -> String {
        let amount = |number: Option<u64>, unit| {
            number.map_or_else(|| "n/a".to_string(), |n| format!("{} {unit}", grouped(n)))
        };
        let cpu = self
            .cpu_ns
            .map_or_else(|| "n/a".to_string(), |ns| millis(Duration::from_nanos(ns)));
        format!(
            "CPU {cpu} | RSS {} | read {} | write {}",
            amount(self.rss_kib, "KiB"),
            amount(self.read, "B"),
            amount(self.written, "B")
        )
    }
}

pub(super) struct Profile {
    pub(super) began: Usage,
    usage: Vec<Mutex<Usage>>,
}

impl Profile {
    pub(super) fn new(steps: usize) -> Self {
        let zero = Usage {
            cpu_ns: Some(0),
            rss_kib: None,
            read: Some(0),
            written: Some(0),
        };
        let usage = (0..steps).map(|_| Mutex::new(zero)).collect();
        Self {
            began: Usage::read(),
            usage,
        }
    }

    pub(super) fn add(&self, place: usize, before: Usage) {
        let interval = Usage::read().minus(before);
        let mut value = self.usage[place]
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *value = value.combine(interval, u64::saturating_add);
    }

    /// The first line is Output. Each step is measured with its input steps, so take
    /// those out once. Descendant RSS samples have to reach the output too.
    pub(super) fn lines(&self, steps: &[Step], end: Usage) -> Vec<Usage> {
        let mut all = vec![end.minus(self.began)];
        all.extend(
            self.usage
                .iter()
                .map(|v| *v.lock().unwrap_or_else(PoisonError::into_inner)),
        );
        let mut own = all.clone();
        for (place, step) in steps.iter().enumerate().rev() {
            for &input in &step.inputs {
                own[place + 1] = own[place + 1].minus(all[input + 1]);
            }
            all[place + 1].rss_kib = own[place + 1].rss_kib;
        }
        own[0] = all[0].minus(all[1]);
        own
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_counters_are_removed_but_its_resident_memory_is_included() {
        let usage = Usage {
            cpu_ns: Some(100),
            rss_kib: Some(64),
            read: Some(16),
            written: None,
        };
        let child = Usage {
            cpu_ns: Some(60),
            rss_kib: Some(128),
            read: None,
            written: Some(0),
        };
        let own = usage.minus(child);
        assert_eq!(own.cpu_ns, Some(40));
        assert_eq!(own.rss_kib, Some(128));
        assert_eq!((own.read, own.written), (None, None));
        assert!(own.label().contains("read n/a | write n/a"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn storage_bytes_exclude_logical_io_and_cancelled_writes() {
        let io = "rchar: 255\ncancelled_write_bytes: 18\nwrite_bytes: 12\nread_bytes: 0\n";
        assert_eq!(counter(io, "write_bytes:"), Some(12));
        assert_eq!(counter(io, "read_bytes:"), Some(0));
        assert_eq!(counter("VmRSS:\t123 kB\n", "VmRSS:"), Some(123));
        assert_eq!(counter("", "VmRSS:"), None);
    }
}
