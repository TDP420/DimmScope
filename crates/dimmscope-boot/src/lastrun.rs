//! A small record of the previous run, kept in a UEFI variable (NVRAM), so
//! the next boot can show what changed, e.g. after adjusting memory timings.
//!
//! One 48-byte variable is written once per finished test: negligible
//! flash wear.

use dimmscope_core::Verdict;
use uefi::table::runtime::{RuntimeServices, VariableAttributes, VariableVendor};
use uefi::{cstr16, guid, CStr16};

const NAME: &CStr16 = cstr16!("DimmScopeLastRun");
const VENDOR: VariableVendor = VariableVendor(guid!("3c1f6a52-8f0b-4d7e-9a61-5b2e7d4c9a10"));
const MAGIC: u32 = 0x524C_464D; // "MFLR"
const VERSION: u8 = 1;
const SIZE: usize = 48;

/// Summary of one finished run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastRun {
    /// Overall verdict.
    pub verdict: Verdict,
    /// Errors found by the patterns.
    pub errors: u64,
    /// Bytes tested.
    pub bytes: u64,
    /// Passes completed.
    pub passes: u32,
    /// New corrected machine-check errors.
    pub mca_corrected: u32,
    /// New uncorrected machine-check errors.
    pub mca_uncorrected: u32,
    /// Firmware clock: year, month, day, hour, minute.
    pub when: (u16, u8, u8, u8, u8),
    /// Test mode (menu key).
    pub mode: u8,
}

fn verdict_code(v: Verdict) -> u8 {
    match v {
        Verdict::Pass => 0,
        Verdict::Fail => 1,
        Verdict::Unstable => 2,
        Verdict::Incomplete => 3,
    }
}

fn verdict_from(code: u8) -> Option<Verdict> {
    Some(match code {
        0 => Verdict::Pass,
        1 => Verdict::Fail,
        2 => Verdict::Unstable,
        3 => Verdict::Incomplete,
        _ => return None,
    })
}

impl LastRun {
    fn encode(&self) -> [u8; SIZE] {
        let mut b = [0u8; SIZE];
        b[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        b[4] = VERSION;
        b[5] = verdict_code(self.verdict);
        b[6] = self.mode;
        b[8..16].copy_from_slice(&self.errors.to_le_bytes());
        b[16..24].copy_from_slice(&self.bytes.to_le_bytes());
        b[24..28].copy_from_slice(&self.passes.to_le_bytes());
        b[28..32].copy_from_slice(&self.mca_corrected.to_le_bytes());
        b[32..36].copy_from_slice(&self.mca_uncorrected.to_le_bytes());
        b[36..38].copy_from_slice(&self.when.0.to_le_bytes());
        b[38] = self.when.1;
        b[39] = self.when.2;
        b[40] = self.when.3;
        b[41] = self.when.4;
        b
    }

    fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < SIZE || b[0..4] != MAGIC.to_le_bytes() || b[4] != VERSION {
            return None;
        }
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default());
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default());
        Some(Self {
            verdict: verdict_from(b[5])?,
            mode: b[6],
            errors: u64_at(8),
            bytes: u64_at(16),
            passes: u32_at(24),
            mca_corrected: u32_at(28),
            mca_uncorrected: u32_at(32),
            when: (
                u16::from_le_bytes([b[36], b[37]]),
                b[38],
                b[39],
                b[40],
                b[41],
            ),
        })
    }
}

/// Read the previous run, if one was stored.
pub fn load(rt: &RuntimeServices) -> Option<LastRun> {
    let mut buf = [0u8; SIZE];
    let (data, _) = rt.get_variable(NAME, &VENDOR, &mut buf).ok()?;
    LastRun::decode(data)
}

/// Store this run. Failure (e.g. read-only NVRAM) is not an error.
pub fn store(rt: &RuntimeServices, run: &LastRun) -> bool {
    rt.set_variable(
        NAME,
        &VENDOR,
        VariableAttributes::NON_VOLATILE
            | VariableAttributes::BOOTSERVICE_ACCESS
            | VariableAttributes::RUNTIME_ACCESS,
        &run.encode(),
    )
    .is_ok()
}

/// Remove the stored record.
pub fn clear(rt: &RuntimeServices) -> bool {
    rt.delete_variable(NAME, &VENDOR).is_ok()
}
