//! Test buffer allocation.
//!
//! [`allocate_memory`] returns an owning [`Allocation`] backed directly by the
//! OS page allocator (`mmap` / `VirtualAlloc`). Locking and hugepages are
//! best effort: when they are unavailable the allocation still succeeds and a
//! human-readable note is added to [`Allocation::warnings`].

use dimmscope_core::DimmScopeError;
use std::ptr::NonNull;

/// Base page size assumed for rounding (all supported platforms use 4 KiB
/// or a multiple that the OS rounds to itself).
const PAGE: usize = 4096;
/// Explicit hugepage size requested on Linux and Intel macOS.
#[cfg(any(target_os = "linux", all(target_os = "macos", target_arch = "x86_64")))]
const HUGE_PAGE: usize = 2 * 1024 * 1024;

/// Requested allocation behaviour.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllocOptions {
    /// Lock the buffer in RAM so it cannot be paged out.
    pub lock: bool,
    /// Prefer hugepages / large pages.
    pub hugepages: bool,
}

/// An owned, page-aligned, zero-initialised test buffer.
///
/// The memory is released (and unlocked) when the value is dropped.
#[derive(Debug)]
pub struct Allocation {
    ptr: NonNull<u8>,
    /// Bytes usable by the caller (multiple of 8).
    size: usize,
    /// Bytes actually mapped (rounded up to the page size used).
    mapped: usize,
    locked: bool,
    hugepages: bool,
    warnings: Vec<String>,
}

// SAFETY: `Allocation` uniquely owns its mapping; the raw pointer is never
// shared outside of borrows tied to `&self` / `&mut self`.
unsafe impl Send for Allocation {}
// SAFETY: shared access only hands out `&[u64]`, which is `Sync`.
unsafe impl Sync for Allocation {}

impl Allocation {
    /// Usable size in bytes.
    pub fn size(&self) -> usize {
        self.size
    }

    /// Whether the buffer is locked in physical memory.
    pub fn locked(&self) -> bool {
        self.locked
    }

    /// Whether hugepages / large pages back the buffer.
    pub fn hugepages(&self) -> bool {
        self.hugepages
    }

    /// Notes about requested features that could not be honoured.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The buffer as 64-bit words.
    pub fn as_u64_slice(&self) -> &[u64] {
        // SAFETY: the mapping is page aligned (so 8-byte aligned), at least
        // `size` bytes long, zero-initialised by the OS and owned by `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr() as *const u64, self.size / 8) }
    }

    /// The buffer as mutable 64-bit words.
    pub fn as_u64_slice_mut(&mut self) -> &mut [u64] {
        // SAFETY: as above, and `&mut self` guarantees exclusive access.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr() as *mut u64, self.size / 8) }
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: `ptr`/`mapped` describe a mapping created by `os::map` that
        // is still live; no borrows of it can outlive `self`.
        unsafe { os::unmap(self.ptr, self.mapped, self.locked) };
    }
}

fn round_up(v: usize, to: usize) -> Option<usize> {
    v.checked_add(to - 1).map(|x| x / to * to)
}

/// Allocate a test buffer of `size` bytes (rounded down to a multiple of 8).
pub fn allocate_memory(size: usize, opts: AllocOptions) -> Result<Allocation, DimmScopeError> {
    let size = size & !7;
    if size == 0 {
        return Err(DimmScopeError::AllocFailed(
            "requested size must be at least 8 bytes".into(),
        ));
    }
    let mut warnings = Vec::new();
    let (ptr, mapped, hugepages) = os::map(size, opts.hugepages, &mut warnings)?;
    let locked = if opts.lock {
        // SAFETY: `ptr..ptr+mapped` is a live mapping we own.
        match unsafe { os::lock(ptr, mapped) } {
            Ok(()) => true,
            Err(e) => {
                warnings.push(format!("memory not locked: {e}"));
                false
            }
        }
    } else {
        false
    };
    Ok(Allocation {
        ptr,
        size,
        mapped,
        locked,
        hugepages,
        warnings,
    })
}

// ---------------------------------------------------------------------------
// Unix (Linux, macOS, BSD)
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod os {
    #[cfg(any(target_os = "linux", all(target_os = "macos", target_arch = "x86_64")))]
    use super::HUGE_PAGE;
    use super::{round_up, PAGE};
    use dimmscope_core::DimmScopeError;
    use std::ptr::NonNull;

    fn last_error() -> std::io::Error {
        std::io::Error::last_os_error()
    }

    unsafe fn mmap_anon(len: usize, flags: libc::c_int, fd: libc::c_int) -> Option<NonNull<u8>> {
        let p = libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON | flags,
            fd,
            0,
        );
        if p == libc::MAP_FAILED {
            None
        } else {
            NonNull::new(p as *mut u8)
        }
    }

    #[cfg(target_os = "linux")]
    unsafe fn map_huge(size: usize) -> Option<(NonNull<u8>, usize)> {
        let len = round_up(size, HUGE_PAGE)?;
        mmap_anon(len, libc::MAP_HUGETLB, -1).map(|p| (p, len))
    }

    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    unsafe fn map_huge(size: usize) -> Option<(NonNull<u8>, usize)> {
        let len = round_up(size, HUGE_PAGE)?;
        // On macOS the superpage request is passed in the `fd` argument:
        // VM_FLAGS_SUPERPAGE_SIZE_2MB = SUPERPAGE_SIZE_2MB << VM_FLAGS_SUPERPAGE_SHIFT.
        const VM_FLAGS_SUPERPAGE_SIZE_2MB: libc::c_int = 2 << 16;
        mmap_anon(len, 0, VM_FLAGS_SUPERPAGE_SIZE_2MB).map(|p| (p, len))
    }

    #[cfg(not(any(target_os = "linux", all(target_os = "macos", target_arch = "x86_64"))))]
    unsafe fn map_huge(_size: usize) -> Option<(NonNull<u8>, usize)> {
        None
    }

    pub fn map(
        size: usize,
        hugepages: bool,
        warnings: &mut Vec<String>,
    ) -> Result<(NonNull<u8>, usize, bool), DimmScopeError> {
        if hugepages {
            // SAFETY: anonymous private mapping; no aliasing concerns.
            if let Some((p, len)) = unsafe { map_huge(size) } {
                return Ok((p, len, true));
            }
            warnings.push(
                "explicit hugepages unavailable (configure vm.nr_hugepages on Linux); \
                 using normal pages"
                    .into(),
            );
        }
        let len = round_up(size, PAGE)
            .ok_or_else(|| DimmScopeError::AllocFailed("size overflow".into()))?;
        // SAFETY: anonymous private mapping; no aliasing concerns.
        let p = unsafe { mmap_anon(len, 0, -1) }.ok_or_else(|| {
            DimmScopeError::AllocFailed(format!("mmap of {len} bytes failed: {}", last_error()))
        })?;
        #[cfg(target_os = "linux")]
        if hugepages {
            // Ask for transparent hugepages instead; failure is harmless.
            // SAFETY: advisory call on our own mapping.
            unsafe { libc::madvise(p.as_ptr().cast(), len, libc::MADV_HUGEPAGE) };
        }
        Ok((p, len, false))
    }

    pub unsafe fn lock(p: NonNull<u8>, len: usize) -> Result<(), String> {
        if libc::mlock(p.as_ptr().cast(), len) == 0 {
            Ok(())
        } else {
            Err(format!(
                "mlock failed: {} (raise `ulimit -l` or run with CAP_IPC_LOCK)",
                last_error()
            ))
        }
    }

    pub unsafe fn unmap(p: NonNull<u8>, len: usize, locked: bool) {
        if locked {
            libc::munlock(p.as_ptr().cast(), len);
        }
        libc::munmap(p.as_ptr().cast(), len);
    }
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod os {
    use super::{round_up, PAGE};
    use dimmscope_core::DimmScopeError;
    use std::ptr::NonNull;
    use windows_sys::Win32::System::Memory::{
        GetLargePageMinimum, VirtualAlloc, VirtualFree, VirtualLock, VirtualUnlock, MEM_COMMIT,
        MEM_LARGE_PAGES, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

    fn last_error() -> std::io::Error {
        std::io::Error::last_os_error()
    }

    pub fn map(
        size: usize,
        hugepages: bool,
        warnings: &mut Vec<String>,
    ) -> Result<(NonNull<u8>, usize, bool), DimmScopeError> {
        if hugepages {
            // SAFETY: plain query.
            let large = unsafe { GetLargePageMinimum() };
            if large > 0 {
                if let Some(len) = round_up(size, large) {
                    // SAFETY: fresh reservation owned by us.
                    let p = unsafe {
                        VirtualAlloc(
                            std::ptr::null(),
                            len,
                            MEM_COMMIT | MEM_RESERVE | MEM_LARGE_PAGES,
                            PAGE_READWRITE,
                        )
                    };
                    if let Some(p) = NonNull::new(p as *mut u8) {
                        return Ok((p, len, true));
                    }
                }
            }
            warnings.push(
                "large pages unavailable (needs the 'Lock pages in memory' privilege); \
                 using normal pages"
                    .into(),
            );
        }
        let len = round_up(size, PAGE)
            .ok_or_else(|| DimmScopeError::AllocFailed("size overflow".into()))?;
        // SAFETY: fresh reservation owned by us.
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                len,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        NonNull::new(p as *mut u8)
            .map(|p| (p, len, false))
            .ok_or_else(|| {
                DimmScopeError::AllocFailed(format!(
                    "VirtualAlloc of {len} bytes failed: {}",
                    last_error()
                ))
            })
    }

    pub unsafe fn lock(p: NonNull<u8>, len: usize) -> Result<(), String> {
        // VirtualLock is limited by the minimum working set; grow it first.
        let slack = 64 * 1024 * 1024;
        let min = len.saturating_add(slack);
        let max = min.saturating_add(slack);
        SetProcessWorkingSetSize(GetCurrentProcess(), min, max);
        if VirtualLock(p.as_ptr().cast(), len) != 0 {
            Ok(())
        } else {
            Err(format!("VirtualLock failed: {}", last_error()))
        }
    }

    pub unsafe fn unmap(p: NonNull<u8>, len: usize, locked: bool) {
        if locked {
            VirtualUnlock(p.as_ptr().cast(), len);
        }
        VirtualFree(p.as_ptr().cast(), 0, MEM_RELEASE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocate_is_zeroed_aligned_and_writable() {
        let mut a = allocate_memory(1_000_001, AllocOptions::default()).unwrap();
        assert_eq!(a.size(), 1_000_000);
        assert_eq!(a.as_u64_slice().as_ptr() as usize % PAGE, 0);
        assert!(a.as_u64_slice().iter().all(|&w| w == 0));
        for (i, w) in a.as_u64_slice_mut().iter_mut().enumerate() {
            *w = i as u64;
        }
        assert_eq!(a.as_u64_slice()[12345], 12345);
    }

    #[test]
    fn lock_is_best_effort() {
        let a = allocate_memory(
            64 * 1024,
            AllocOptions {
                lock: true,
                hugepages: false,
            },
        )
        .unwrap();
        assert!(a.locked() || !a.warnings().is_empty());
    }

    #[test]
    fn hugepages_fall_back() {
        let mut a = allocate_memory(
            4 * 1024 * 1024,
            AllocOptions {
                lock: false,
                hugepages: true,
            },
        )
        .unwrap();
        assert!(a.hugepages() || !a.warnings().is_empty());
        a.as_u64_slice_mut()[0] = 7;
        assert_eq!(a.as_u64_slice()[0], 7);
    }

    #[test]
    fn zero_size_is_rejected() {
        assert!(allocate_memory(7, AllocOptions::default()).is_err());
    }

    #[test]
    fn many_allocations_do_not_leak_or_crash() {
        for _ in 0..200 {
            let a = allocate_memory(
                256 * 1024,
                AllocOptions {
                    lock: true,
                    hugepages: false,
                },
            )
            .unwrap();
            drop(a);
        }
    }
}
