//! CPU identification, a TSC-based clock, and machine-check (MCA) banks.
//!
//! UEFI applications run in ring 0, so model-specific registers can be read
//! directly. Only architectural registers are touched: `IA32_MCG_CAP` and
//! the `IA32_MCi_STATUS` / `IA32_MCi_ADDR` banks it announces (Intel and AMD
//! both implement these), and only after CPUID confirms MCA support.

// `__cpuid` is unsafe before Rust 1.94 (the MSRV is older) and safe after.
#![allow(unused_unsafe)]

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::x86_64::{__cpuid, _rdtsc};

/// CPU brand string, e.g. "AMD Ryzen 9 5950X 16-Core Processor".
pub fn brand() -> String {
    // SAFETY: CPUID is always available on x86_64.
    let max_ext = unsafe { __cpuid(0x8000_0000) }.eax;
    if max_ext < 0x8000_0004 {
        return String::from("unknown x86_64 CPU");
    }
    let mut bytes = Vec::with_capacity(48);
    for leaf in 0x8000_0002u32..=0x8000_0004 {
        // SAFETY: the leaf is within the supported extended range.
        let r = unsafe { __cpuid(leaf) };
        for reg in [r.eax, r.ebx, r.ecx, r.edx] {
            bytes.extend_from_slice(&reg.to_le_bytes());
        }
    }
    let s = String::from_utf8_lossy(&bytes);
    String::from(s.trim_matches(char::from(0)).trim())
}

/// Monotonic clock from the time-stamp counter, calibrated against the
/// firmware's `Stall` service.
#[derive(Clone, Copy)]
pub struct Clock {
    ticks_per_ms: u64,
    start: u64,
}

impl Clock {
    /// Calibrate (takes ~50 ms). `stall_us` must busy-wait for the given
    /// number of microseconds.
    pub fn calibrate(stall_us: impl Fn(usize)) -> Self {
        // SAFETY: RDTSC has no preconditions on x86_64.
        let a = unsafe { _rdtsc() };
        stall_us(50_000);
        // SAFETY: as above.
        let b = unsafe { _rdtsc() };
        Self {
            ticks_per_ms: ((b - a) / 50).max(1),
            start: b,
        }
    }

    /// Milliseconds since calibration.
    pub fn now_ms(&self) -> u64 {
        // SAFETY: as above.
        (unsafe { _rdtsc() } - self.start) / self.ticks_per_ms
    }
}

/// Read a model-specific register.
///
/// # Safety
/// `msr` must be an MSR that exists on this CPU, or the CPU raises #GP.
unsafe fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    core::arch::asm!(
        "rdmsr",
        in("ecx") msr,
        out("eax") lo,
        out("edx") hi,
        options(nomem, nostack, preserves_flags)
    );
    (u64::from(hi) << 32) | u64::from(lo)
}

const IA32_MCG_CAP: u32 = 0x179;
const IA32_MC0_STATUS: u32 = 0x401;
const IA32_MC0_ADDR: u32 = 0x402;

/// Whether the machine-check architecture is available (CPUID.1:EDX MCE+MCA).
pub fn mca_supported() -> bool {
    // SAFETY: CPUID leaf 1 always exists on x86_64.
    let edx = unsafe { __cpuid(1) }.edx;
    edx & (1 << 7) != 0 && edx & (1 << 14) != 0
}

/// A valid error logged in one machine-check bank.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct McaError {
    /// Bank number.
    pub bank: u32,
    /// Raw `IA32_MCi_STATUS`.
    pub status: u64,
    /// Physical address, when the bank reported one.
    pub address: Option<u64>,
}

impl McaError {
    /// The hardware could not correct the error.
    pub fn uncorrected(&self) -> bool {
        self.status & (1 << 61) != 0
    }

    /// What kind of unit reported it, from the architectural error code.
    pub fn kind(&self) -> &'static str {
        let code = (self.status & 0xFFFF) as u16;
        if code & 0xFF80 == 0x0080 {
            "memory controller"
        } else if code & 0xFF00 == 0x0100 {
            "cache hierarchy"
        } else if code & 0xFFF0 == 0x0010 {
            "TLB"
        } else if code & 0xF800 == 0x0800 {
            "bus / interconnect"
        } else {
            "other"
        }
    }
}

/// Read every machine-check bank that holds a valid error (bootstrap
/// processor only; the banks of other cores may differ).
pub fn mca_snapshot() -> Vec<McaError> {
    let mut out = Vec::new();
    if !mca_supported() {
        return out;
    }
    // SAFETY: IA32_MCG_CAP exists whenever CPUID reports MCA.
    let banks = (unsafe { rdmsr(IA32_MCG_CAP) } & 0xFF) as u32;
    for bank in 0..banks.min(32) {
        // SAFETY: banks below MCG_CAP.Count exist.
        let status = unsafe { rdmsr(IA32_MC0_STATUS + 4 * bank) };
        if status & (1 << 63) == 0 {
            continue; // VAL clear: no error logged
        }
        let address = if status & (1 << 58) != 0 {
            // SAFETY: MCi_ADDR is valid when ADDRV (bit 58) is set.
            Some(unsafe { rdmsr(IA32_MC0_ADDR + 4 * bank) })
        } else {
            None
        };
        out.push(McaError {
            bank,
            status,
            address,
        });
    }
    out
}
