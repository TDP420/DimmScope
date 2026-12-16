//! Installed DIMM information.
//!
//! Data comes from the firmware SMBIOS table (type 17 Memory Device), which
//! reports what the firmware read from each module's SPD at boot. Reading the
//! SPD EEPROM directly over SMBus needs a kernel driver and is not
//! implemented. macOS and other platforms return an empty list.

pub use dimmscope_core::smbios::DimmInfo;

/// Read information about all installed DIMMs. Empty if unavailable.
pub fn read_spd() -> Vec<DimmInfo> {
    read_smbios_table()
        .map(|t| crate::smbios::parse_memory_devices(&t))
        .unwrap_or_default()
}

/// Read the raw SMBIOS structure table, if the OS exposes it.
pub fn smbios_table() -> Option<Vec<u8>> {
    read_smbios_table()
}

#[cfg(windows)]
fn read_smbios_table() -> Option<Vec<u8>> {
    use windows_sys::Win32::System::SystemInformation::GetSystemFirmwareTable;
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    // SAFETY: a null buffer with size 0 only queries the required size.
    let needed = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    if needed == 0 {
        return None;
    }
    let mut buf = vec![0u8; needed as usize];
    // SAFETY: `buf` is writable for `needed` bytes.
    let got = unsafe { GetSystemFirmwareTable(RSMB, 0, buf.as_mut_ptr().cast(), needed) };
    if got == 0 || got > needed {
        return None;
    }
    // RawSMBIOSData header: 4 bytes of version info + u32 table length.
    let len = u32::from_le_bytes(buf.get(4..8)?.try_into().ok()?) as usize;
    buf.get(8..8 + len).map(<[u8]>::to_vec)
}

#[cfg(target_os = "linux")]
fn read_smbios_table() -> Option<Vec<u8>> {
    // Usually root-only; returns None (and an empty DIMM list) otherwise.
    std::fs::read("/sys/firmware/dmi/tables/DMI").ok()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn read_smbios_table() -> Option<Vec<u8>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimm_info_serialization() {
        let info = DimmInfo {
            size_bytes: 8 << 30,
            manufacturer: "Test".into(),
            ..DimmInfo::default()
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("\"size_bytes\""));
        let back: DimmInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back, info);
    }

    #[test]
    fn read_spd_does_not_panic() {
        let _ = read_spd();
    }
}
