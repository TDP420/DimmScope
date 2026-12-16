//! CPU topology and thread pinning.
//!
//! Pinning every worker to its own logical CPU keeps the load evenly spread
//! (the OS scheduler tends to bunch memory-bound threads) and lets the
//! runner move each buffer chunk to a different core every pass. On Windows
//! machines with more than 64 logical CPUs the CPUs are spread over
//! processor groups; indices here count across all groups.

/// Number of logical CPUs available to this process, across all groups.
pub fn logical_cpus() -> usize {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::GetActiveProcessorCount;
        const ALL_PROCESSOR_GROUPS: u16 = 0xFFFF;
        // SAFETY: no preconditions.
        let n = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
        if n > 0 {
            return n as usize;
        }
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// Whether thread pinning is implemented on this OS.
pub fn pinning_supported() -> bool {
    cfg!(any(windows, target_os = "linux", target_os = "android"))
}

/// Pin the calling thread to logical CPU `cpu` (counted across processor
/// groups). Returns `false` if pinning is unsupported or failed.
pub fn pin_current_thread(cpu: usize) -> bool {
    imp::pin(cpu)
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
    use windows_sys::Win32::System::Threading::{
        GetActiveProcessorCount, GetActiveProcessorGroupCount, GetCurrentThread,
        SetThreadGroupAffinity,
    };

    pub fn pin(cpu: usize) -> bool {
        // SAFETY: no preconditions.
        let groups = unsafe { GetActiveProcessorGroupCount() };
        let mut index = cpu;
        for group in 0..groups {
            // SAFETY: no preconditions.
            let in_group = unsafe { GetActiveProcessorCount(group) } as usize;
            if index < in_group {
                if index >= usize::BITS as usize {
                    return false;
                }
                let affinity = GROUP_AFFINITY {
                    Mask: 1usize << index,
                    Group: group,
                    Reserved: [0; 3],
                };
                // SAFETY: `GetCurrentThread` returns a pseudo-handle that is
                // always valid for the calling thread; `affinity` lives for
                // the duration of the call; the previous affinity is not
                // requested (null).
                return unsafe {
                    SetThreadGroupAffinity(GetCurrentThread(), &affinity, std::ptr::null_mut())
                } != 0;
            }
            index -= in_group;
        }
        false
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod imp {
    pub fn pin(cpu: usize) -> bool {
        // SAFETY: `cpu_set_t` is plain data; zeroed is a valid empty set.
        let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        if cpu >= 8 * std::mem::size_of::<libc::cpu_set_t>() {
            return false;
        }
        // SAFETY: `cpu` is within the set's capacity (checked above).
        unsafe { libc::CPU_SET(cpu, &mut set) };
        // SAFETY: pid 0 means the calling thread; `set` is a valid set of
        // the size passed.
        unsafe { libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) == 0 }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
mod imp {
    // macOS has no API to bind a thread to a specific CPU.
    pub fn pin(_cpu: usize) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_cpus() {
        assert!(logical_cpus() >= 1);
    }

    #[test]
    fn pins_where_supported() {
        let n = logical_cpus();
        let ok = std::thread::spawn(move || pin_current_thread(n - 1))
            .join()
            .unwrap();
        assert_eq!(ok, pinning_supported());
        assert!(!pin_current_thread(usize::MAX / 2));
    }
}
