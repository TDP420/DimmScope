//! SMBIOS parsing for installed memory modules (`no_std`).
//!
//! The firmware's SMBIOS table describes every populated DIMM slot (type 17,
//! Memory Device) and, on many systems, which physical address range each
//! module serves (type 20, Memory Device Mapped Address). The OS front ends
//! read the table through the OS; the UEFI application reads it straight
//! from the firmware configuration table and uses the address ranges to name
//! the module behind a failing physical address.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

/// Information about one installed memory module.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DimmInfo {
    /// Slot label, e.g. `DIMM_A1`.
    pub locator: String,
    /// Bank label, e.g. `P0 CHANNEL A` (often empty).
    #[serde(default)]
    pub bank_locator: String,
    /// Module size in bytes.
    pub size_bytes: u64,
    /// Memory type, e.g. `DDR4`.
    pub memory_type: String,
    /// Maximum rated speed in MT/s (0 if unknown).
    pub speed_mts: u32,
    /// Currently configured speed in MT/s (0 if unknown).
    pub configured_speed_mts: u32,
    /// Manufacturer name.
    pub manufacturer: String,
    /// Part number.
    pub part_number: String,
    /// Serial number (often empty or a placeholder).
    #[serde(default)]
    pub serial_number: String,
    /// Data width in bits.
    pub data_width: u32,
    /// Rank count (0 if unknown).
    pub rank_count: u8,
    /// Configured voltage in millivolts (0 if unknown).
    #[serde(default)]
    pub configured_voltage_mv: u16,
    /// SMBIOS handle of the structure (links type 20 ranges to modules).
    #[serde(skip)]
    pub handle: u16,
}

impl core::fmt::Display for DimmInfo {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let size = if self.size_bytes >= 1 << 30 {
            alloc::format!("{:.0} GiB", self.size_bytes as f64 / (1u64 << 30) as f64)
        } else {
            alloc::format!("{} MiB", self.size_bytes >> 20)
        };
        write!(
            f,
            "{}: {size} {} {} {}",
            if self.locator.is_empty() {
                "?"
            } else {
                &self.locator
            },
            self.memory_type,
            self.manufacturer,
            self.part_number
        )?;
        let running = if self.configured_speed_mts > 0 {
            self.configured_speed_mts
        } else {
            self.speed_mts
        };
        if running > 0 {
            write!(f, " @ {running} MT/s")?;
            if self.speed_mts > 0 && self.speed_mts != running {
                write!(f, " (rated {} MT/s)", self.speed_mts)?;
            }
        }
        if self.rank_count > 0 {
            write!(f, ", {} rank(s)", self.rank_count)?;
        }
        if self.configured_voltage_mv > 0 {
            write!(
                f,
                ", {}.{:03} V",
                self.configured_voltage_mv / 1000,
                self.configured_voltage_mv % 1000
            )?;
        }
        Ok(())
    }
}

/// Physical address range served by one memory device (SMBIOS type 20).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappedRange {
    /// First byte address.
    pub start: u64,
    /// Last byte address (inclusive).
    pub end: u64,
    /// Handle of the type 17 device.
    pub device_handle: u16,
    /// Position in the interleave (0 = not interleaved / unknown).
    pub interleave_position: u8,
    /// Number of consecutive rows accessed per interleave (0 = unknown).
    pub interleaved_depth: u8,
}

/// Memory information found in an SMBIOS table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SmbiosMemory {
    /// Populated memory devices.
    pub dimms: Vec<DimmInfo>,
    /// Address ranges per device (empty when the firmware omits type 20).
    pub ranges: Vec<MappedRange>,
}

/// Which module(s) a physical address belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DimmAttribution {
    /// Exactly one module serves the address.
    Single(String),
    /// Several modules serve overlapping ranges (channel interleaving): the
    /// error is on one of them, the firmware data cannot say which.
    Interleaved(Vec<String>),
    /// The firmware does not describe the address.
    Unknown,
}

impl SmbiosMemory {
    /// Attribute a physical byte address to module(s).
    pub fn attribute(&self, phys: u64) -> DimmAttribution {
        let mut names: Vec<String> = Vec::new();
        for r in self
            .ranges
            .iter()
            .filter(|r| r.start <= phys && phys <= r.end)
        {
            let name = self
                .dimms
                .iter()
                .find(|d| d.handle == r.device_handle)
                .map(|d| d.locator.clone())
                .unwrap_or_else(|| alloc::format!("handle {:#06x}", r.device_handle));
            if !names.contains(&name) {
                names.push(name);
            }
        }
        match names.len() {
            0 => DimmAttribution::Unknown,
            1 => DimmAttribution::Single(names.remove(0)),
            _ => DimmAttribution::Interleaved(names),
        }
    }
}

/// Locate the structure table from an SMBIOS entry point structure
/// (`_SM3_` for 3.x, `_SM_` for 2.x). Returns `(physical address, length)`.
pub fn table_location(entry: &[u8]) -> Option<(u64, usize)> {
    if entry.starts_with(b"_SM3_") {
        let len = u32_at(entry, 0x0C)? as usize;
        let addr = u64::from_le_bytes(entry.get(0x10..0x18)?.try_into().ok()?);
        Some((addr, len))
    } else if entry.starts_with(b"_SM_") && entry.get(0x10..0x15) == Some(b"_DMI_") {
        let len = usize::from(u16_at(entry, 0x16)?);
        let addr = u64::from(u32_at(entry, 0x18)?);
        Some((addr, len))
    } else {
        None
    }
}

/// Parse the structure table and return one [`DimmInfo`] per populated slot.
pub fn parse_memory_devices(table: &[u8]) -> Vec<DimmInfo> {
    parse_memory(table).dimms
}

/// Parse memory devices (type 17) and their address ranges (type 20).
pub fn parse_memory(table: &[u8]) -> SmbiosMemory {
    let mut out = SmbiosMemory::default();
    let mut off = 0usize;
    while off + 4 <= table.len() {
        let ty = table[off];
        let len = table[off + 1] as usize;
        if len < 4 || off + len > table.len() {
            break;
        }
        let formatted = &table[off..off + len];
        // Strings follow the formatted area and end with a double NUL.
        let mut end = off + len;
        while end + 1 < table.len() && !(table[end] == 0 && table[end + 1] == 0) {
            end += 1;
        }
        let strings = &table[off + len..end.min(table.len())];
        match ty {
            17 => {
                if let Some(d) = parse_type17(formatted, strings) {
                    out.dimms.push(d);
                }
            }
            20 => {
                if let Some(r) = parse_type20(formatted) {
                    out.ranges.push(r);
                }
            }
            127 => break, // end-of-table marker
            _ => {}
        }
        off = end + 2;
    }
    // Ranges of empty slots are meaningless.
    let handles: Vec<u16> = out.dimms.iter().map(|d| d.handle).collect();
    out.ranges.retain(|r| handles.contains(&r.device_handle));
    out
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(o)?, *b.get(o + 1)?]))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *b.get(o)?,
        *b.get(o + 1)?,
        *b.get(o + 2)?,
        *b.get(o + 3)?,
    ]))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

fn string(strings: &[u8], index: Option<&u8>) -> String {
    let idx = match index {
        Some(&i) if i > 0 => i as usize,
        _ => return String::new(),
    };
    strings
        .split(|&c| c == 0)
        .nth(idx - 1)
        .map(|s| String::from_utf8_lossy(s).trim().to_string())
        .unwrap_or_default()
}

fn memory_type_name(code: u8) -> &'static str {
    match code {
        0x12 => "DDR",
        0x13 => "DDR2",
        0x18 => "DDR3",
        0x1A => "DDR4",
        0x1B => "LPDDR",
        0x1C => "LPDDR2",
        0x1D => "LPDDR3",
        0x1E => "LPDDR4",
        0x22 => "DDR5",
        0x23 => "LPDDR5",
        _ => "Unknown",
    }
}

fn parse_type17(f: &[u8], strings: &[u8]) -> Option<DimmInfo> {
    let raw_size = u16_at(f, 0x0C)?;
    let size_bytes: u64 = match raw_size {
        0 | 0xFFFF => return None, // empty slot / unknown
        0x7FFF => u64::from(u32_at(f, 0x1C)? & 0x7FFF_FFFF) * 1024 * 1024,
        s if s & 0x8000 != 0 => u64::from(s & 0x7FFF) * 1024,
        s => u64::from(s) * 1024 * 1024,
    };
    let data_width = u16_at(f, 0x0A).filter(|&w| w != 0xFFFF).unwrap_or(0);
    let serial = string(strings, f.get(0x18));
    let placeholder = serial.is_empty()
        || serial.chars().all(|c| c == '0' || c == 'F' || c == ' ')
        || serial.eq_ignore_ascii_case("unknown");
    Some(DimmInfo {
        locator: string(strings, f.get(0x10)),
        bank_locator: string(strings, f.get(0x11)),
        size_bytes,
        memory_type: memory_type_name(*f.get(0x12).unwrap_or(&0)).to_string(),
        speed_mts: u32::from(u16_at(f, 0x15).unwrap_or(0)),
        configured_speed_mts: u32::from(u16_at(f, 0x20).unwrap_or(0)),
        manufacturer: string(strings, f.get(0x17)),
        part_number: string(strings, f.get(0x1A)),
        serial_number: if placeholder { String::new() } else { serial },
        data_width: u32::from(data_width),
        rank_count: f.get(0x1B).map(|a| a & 0x0F).unwrap_or(0),
        configured_voltage_mv: u16_at(f, 0x26).unwrap_or(0),
        handle: u16_at(f, 0x02).unwrap_or(0),
    })
}

fn parse_type20(f: &[u8]) -> Option<MappedRange> {
    let start_kb = u32_at(f, 0x04)?;
    let end_kb = u32_at(f, 0x08)?;
    let (start, end) = if start_kb == 0xFFFF_FFFF {
        (u64_at(f, 0x13)?, u64_at(f, 0x1B)?)
    } else {
        (u64::from(start_kb) * 1024, u64::from(end_kb) * 1024 + 1023)
    };
    if end < start {
        return None;
    }
    Some(MappedRange {
        start,
        end,
        device_handle: u16_at(f, 0x0C)?,
        interleave_position: *f.get(0x0F).unwrap_or(&0),
        interleaved_depth: *f.get(0x10).unwrap_or(&0),
    })
}

#[cfg(test)]
pub mod tests {
    //! Helpers for building synthetic SMBIOS tables.
    use super::*;
    use alloc::vec;

    /// Build a synthetic SMBIOS 3.x type 17 structure.
    pub fn type17(handle: u16, size_mb: u16, speed: u16, strings: &[&str]) -> Vec<u8> {
        let mut f = vec![0u8; 0x28];
        f[0] = 17;
        f[1] = 0x28;
        f[2..4].copy_from_slice(&handle.to_le_bytes());
        f[0x0A..0x0C].copy_from_slice(&64u16.to_le_bytes());
        f[0x0C..0x0E].copy_from_slice(&size_mb.to_le_bytes());
        f[0x10] = 1; // device locator
        f[0x12] = 0x1A; // DDR4
        f[0x15..0x17].copy_from_slice(&speed.to_le_bytes());
        f[0x17] = 2; // manufacturer
        f[0x18] = 4; // serial number
        f[0x1A] = 3; // part number
        f[0x1B] = 2; // 2 ranks
        f[0x20..0x22].copy_from_slice(&3200u16.to_le_bytes());
        f[0x26..0x28].copy_from_slice(&1350u16.to_le_bytes());
        for s in strings {
            f.extend_from_slice(s.as_bytes());
            f.push(0);
        }
        f.push(0);
        f
    }

    fn type20(device: u16, start_kb: u32, end_kb: u32) -> Vec<u8> {
        let mut f = vec![0u8; 0x23];
        f[0] = 20;
        f[1] = 0x23;
        f[4..8].copy_from_slice(&start_kb.to_le_bytes());
        f[8..12].copy_from_slice(&end_kb.to_le_bytes());
        f[0x0C..0x0E].copy_from_slice(&device.to_le_bytes());
        f.extend([0, 0]);
        f
    }

    #[test]
    fn parses_populated_and_skips_empty_slots() {
        let mut t = type17(
            0x40,
            16384,
            3600,
            &["DIMM_A1", "Acme", "ACME-16G ", "1234ABCD"],
        );
        t.extend(type17(0x41, 0, 0, &[]));
        t.extend([127, 4, 0, 0, 0, 0]);
        let d = parse_memory_devices(&t);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].locator, "DIMM_A1");
        assert_eq!(d[0].manufacturer, "Acme");
        assert_eq!(d[0].part_number, "ACME-16G");
        assert_eq!(d[0].serial_number, "1234ABCD");
        assert_eq!(d[0].size_bytes, 16 * 1024 * 1024 * 1024);
        assert_eq!(d[0].speed_mts, 3600);
        assert_eq!(d[0].configured_speed_mts, 3200);
        assert_eq!(d[0].configured_voltage_mv, 1350);
        assert_eq!(d[0].memory_type, "DDR4");
        assert_eq!(d[0].rank_count, 2);
        assert_eq!(d[0].handle, 0x40);
        assert!(alloc::format!("{}", d[0]).contains("1.350 V"));
    }

    #[test]
    fn attributes_addresses_to_modules() {
        let mut t = type17(1, 8192, 3200, &["A1", "X", "Y", "0"]);
        t.extend(type17(2, 8192, 3200, &["B1", "X", "Y", "0"]));
        // A1: 0-8 GiB alone; then A1 and B1 interleaved over 8-16 GiB.
        t.extend(type20(1, 0, 8 * 1024 * 1024 - 1));
        t.extend(type20(1, 8 * 1024 * 1024, 16 * 1024 * 1024 - 1));
        t.extend(type20(2, 8 * 1024 * 1024, 16 * 1024 * 1024 - 1));
        t.extend([127, 4, 0, 0, 0, 0]);
        let m = parse_memory(&t);
        assert_eq!(m.ranges.len(), 3);
        assert_eq!(m.dimms[0].serial_number, "");
        assert_eq!(m.attribute(4 << 30), DimmAttribution::Single("A1".into()));
        assert_eq!(
            m.attribute(9 << 30),
            DimmAttribution::Interleaved(vec!["A1".into(), "B1".into()])
        );
        assert_eq!(m.attribute(20 << 30), DimmAttribution::Unknown);
    }

    #[test]
    fn entry_points() {
        let mut e3 = vec![0u8; 0x18];
        e3[..5].copy_from_slice(b"_SM3_");
        e3[0x0C..0x10].copy_from_slice(&0x1234u32.to_le_bytes());
        e3[0x10..0x18].copy_from_slice(&0xABCD_0000u64.to_le_bytes());
        assert_eq!(table_location(&e3), Some((0xABCD_0000, 0x1234)));
        let mut e2 = vec![0u8; 0x1F];
        e2[..4].copy_from_slice(b"_SM_");
        e2[0x10..0x15].copy_from_slice(b"_DMI_");
        e2[0x16..0x18].copy_from_slice(&0x500u16.to_le_bytes());
        e2[0x18..0x1C].copy_from_slice(&0xF0000u32.to_le_bytes());
        assert_eq!(table_location(&e2), Some((0xF0000, 0x500)));
        assert_eq!(table_location(b"garbage"), None);
    }

    #[test]
    fn truncated_tables_do_not_panic() {
        let mut t = type17(1, 8192, 3200, &["A", "B", "C", "D"]);
        t.extend(type20(1, 0, 100));
        for n in 0..t.len() {
            let _ = parse_memory(&t[..n]);
        }
    }

    #[cfg(feature = "std")]
    proptest::proptest! {
        #[test]
        fn arbitrary_bytes_never_panic(data in proptest::collection::vec(proptest::num::u8::ANY, 0..512)) {
            let _ = table_location(&data);
            let mem = parse_memory(&data);
            for r in &mem.ranges {
                let _ = mem.attribute(r.start);
            }
        }
    }
}
