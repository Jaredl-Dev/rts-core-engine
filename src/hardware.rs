//! What the machine is made of, for `--bench`'s report: the GPU the game
//! would draw with, and the memory's type and speed. Results on one machine
//! only compare with another's when these are known too.
//!
//! - **GPU**: the adapter wgpu picks, as the renderer asks for it
//!   (`render::state`), without a window. Every platform.
//! - **Memory**: the firmware's SMBIOS memory-device records on Windows and
//!   Linux (Linux lets only root read them), `system_profiler` on macOS
//!   (Apple silicon gives the type but no speed). Whatever can't be read is
//!   left out.
//!
//! Each lookup takes tens to hundreds of milliseconds (a graphics instance, a
//! firmware table, a child process): call them once, outside anything timed.

/// The memory modules' type ("DDR4", "LPDDR5") and the speed they run at
/// (MHz), each as far as the machine tells.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ram {
    pub kind: Option<String>,
    pub mhz: Option<u32>,
}

/// The name of the GPU the game would use (the high-performance one), or
/// `None` without a usable graphics adapter.
pub fn gpu() -> Option<String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))
    .ok()?;
    let name = adapter.get_info().name.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// The memory's type and speed.
pub fn ram() -> Ram {
    platform_ram().unwrap_or_default()
}

#[cfg(windows)]
fn platform_ram() -> Option<Ram> {
    use windows_sys::Win32::System::SystemInformation::GetSystemFirmwareTable;
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    // SAFETY: a null buffer of size 0 asks for the size needed.
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    let mut raw = vec![0u8; size as usize];
    // SAFETY: `raw` is `size` bytes long.
    let got = unsafe { GetSystemFirmwareTable(RSMB, 0, raw.as_mut_ptr(), size) };
    if got == 0 || got > size {
        return None;
    }
    // `RawSMBIOSData`: four version bytes and a u32 length, then the table.
    Some(ram_from_smbios(raw.get(8..got as usize)?))
}

#[cfg(target_os = "linux")]
fn platform_ram() -> Option<Ram> {
    std::fs::read("/sys/firmware/dmi/tables/DMI").ok().map(|table| ram_from_smbios(&table))
}

#[cfg(target_os = "macos")]
fn platform_ram() -> Option<Ram> {
    let out = std::process::Command::new("/usr/sbin/system_profiler").args(["SPMemoryDataType", "-json"]).output().ok()?;
    Some(ram_from_profiler(&serde_json::from_slice(&out.stdout).ok()?))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn platform_ram() -> Option<Ram> {
    None
}

/// The type and speed of the fitted modules in an SMBIOS structure table
/// (the memory-device records, type 17). With modules at different speeds,
/// the slowest: the one the rest are held to.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn ram_from_smbios(table: &[u8]) -> Ram {
    const MEMORY_DEVICE: u8 = 17;
    const END_OF_TABLE: u8 = 127;
    let u16_at = |s: &[u8], at: usize| s.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let mut ram = Ram::default();
    let mut rest = table;
    // Each structure: type, length, handle (u16), the fields up to `length`,
    // then its strings, ending with two NULs.
    while let [kind, len, ..] = *rest {
        let len = len as usize;
        if len < 4 || len > rest.len() || kind == END_OF_TABLE {
            break;
        }
        let fields = &rest[..len];
        // Size (0x0C): 0 is an empty slot.
        if kind == MEMORY_DEVICE && u16_at(fields, 0x0C).is_some_and(|size| size != 0) {
            if ram.kind.is_none() {
                ram.kind = fields.get(0x12).and_then(|t| memory_type(*t)).map(str::to_string);
            }
            // The speed it's configured to run at (0x20, SMBIOS 2.7), else
            // the most it can (0x15); 0 is unknown, 0xFFFF "see elsewhere".
            let known = |mhz: u16| mhz != 0 && mhz != 0xFFFF;
            if let Some(mhz) = u16_at(fields, 0x20).filter(|m| known(*m)).or_else(|| u16_at(fields, 0x15).filter(|m| known(*m))) {
                ram.mhz = Some(ram.mhz.map_or(u32::from(mhz), |slowest| slowest.min(u32::from(mhz))));
            }
        }
        let strings = &rest[len..];
        let Some(end) = strings.windows(2).position(|w| w == [0, 0]) else { break };
        rest = &strings[end + 2..];
    }
    ram
}

/// SMBIOS's memory-device type codes, for the kinds a machine that runs the
/// game could have.
fn memory_type(code: u8) -> Option<&'static str> {
    Some(match code {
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
        _ => return None,
    })
}

/// The type and speed in `system_profiler SPMemoryDataType -json`'s output:
/// the first `dimm_type` and the slowest `dimm_speed` ("2667 MHz") found at
/// any depth (Intel Macs list each module under its slot; Apple silicon has
/// one entry and no speed).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn ram_from_profiler(json: &serde_json::Value) -> Ram {
    fn walk(v: &serde_json::Value, ram: &mut Ram) {
        match v {
            serde_json::Value::Array(items) => items.iter().for_each(|i| walk(i, ram)),
            serde_json::Value::Object(fields) => {
                for (key, value) in fields {
                    match (key.as_str(), value.as_str()) {
                        // An empty slot's type reads "empty".
                        ("dimm_type", Some(kind)) if ram.kind.is_none() && kind.contains("DDR") => ram.kind = Some(kind.trim().to_string()),
                        ("dimm_speed", Some(speed)) => {
                            if let Some(mhz) = speed.split_whitespace().next().and_then(|n| n.parse::<u32>().ok()).filter(|m| *m > 0) {
                                ram.mhz = Some(ram.mhz.map_or(mhz, |slowest| slowest.min(mhz)));
                            }
                        }
                        _ => walk(value, ram),
                    }
                }
            }
            _ => {}
        }
    }
    let mut ram = Ram::default();
    walk(json, &mut ram);
    ram
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A memory-device record of `len` bytes: `size` (MB), a type code, the
    /// most it can run at and the speed it's configured for.
    fn device(len: usize, size: u16, kind: u8, speed: u16, configured: u16) -> Vec<u8> {
        let mut s = vec![0u8; len];
        s[0] = 17;
        s[1] = len as u8;
        s[0x0C..0x0E].copy_from_slice(&size.to_le_bytes());
        s[0x12] = kind;
        s[0x15..0x17].copy_from_slice(&speed.to_le_bytes());
        if len >= 0x22 {
            s[0x20..0x22].copy_from_slice(&configured.to_le_bytes());
        }
        s.extend_from_slice(b"DIMM 1\0Maker\0\0");
        s
    }

    #[test]
    fn smbios_gives_the_type_and_the_speed_the_modules_run_at() {
        // A BIOS record first (other types are stepped over), an empty slot,
        // then two modules: both can do 3600, one is set to 3200.
        let mut table = vec![0u8, 5, 0, 0, 0];
        table.extend_from_slice(b"Vendor\0\0");
        table.extend(device(0x28, 0, 0x02, 0, 0));
        table.extend(device(0x28, 16384, 0x1A, 3600, 3600));
        table.extend(device(0x28, 16384, 0x1A, 3600, 3200));
        table.extend([127, 4, 0, 0, 0, 0]);
        assert_eq!(ram_from_smbios(&table), Ram { kind: Some("DDR4".into()), mhz: Some(3200) });
    }

    #[test]
    fn smbios_before_2_7_has_only_the_speed_it_can_run_at() {
        let table = device(0x1B, 8192, 0x18, 1600, 0);
        assert_eq!(ram_from_smbios(&table), Ram { kind: Some("DDR3".into()), mhz: Some(1600) });
    }

    #[test]
    fn a_broken_smbios_table_gives_what_was_read() {
        assert_eq!(ram_from_smbios(&[]), Ram::default());
        assert_eq!(ram_from_smbios(&[17, 200, 0]), Ram::default());
        // A record with no end to its strings: read, then the walk stops.
        let mut table = device(0x28, 16384, 0x22, 5600, 5600);
        table.truncate(table.len() - 2);
        assert_eq!(ram_from_smbios(&table), Ram { kind: Some("DDR5".into()), mhz: Some(5600) });
    }

    #[test]
    fn profiler_reads_apple_silicon_and_intel_macs() {
        let apple = serde_json::json!({ "SPMemoryDataType": [{ "dimm_manufacturer": "Maker", "dimm_type": "LPDDR5", "SPMemoryDataType": "64 GB" }] });
        assert_eq!(ram_from_profiler(&apple), Ram { kind: Some("LPDDR5".into()), mhz: None });
        let intel = serde_json::json!({ "SPMemoryDataType": [{ "_items": [
            { "_name": "BANK 0/ChannelA-DIMM0", "dimm_size": "empty", "dimm_speed": "empty", "dimm_type": "empty" },
            { "_name": "BANK 1/ChannelB-DIMM0", "dimm_size": "16 GB", "dimm_speed": "2667 MHz", "dimm_type": "DDR4" },
            { "_name": "BANK 2/ChannelA-DIMM1", "dimm_size": "16 GB", "dimm_speed": "2400 MHz", "dimm_type": "DDR4" },
        ] }] });
        assert_eq!(ram_from_profiler(&intel), Ram { kind: Some("DDR4".into()), mhz: Some(2400) });
    }
}
