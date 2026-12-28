use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::Result;

const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_FILE_EXECUTABLE_IMAGE: u16 = 0x0002;
const IMAGE_FILE_DLL: u16 = 0x2000;
const PE32_PLUS_MAGIC: u16 = 0x020B;
const IMAGE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;
const IMAGE_DLLCHARACTERISTICS_HIGH_ENTROPY_VA: u16 = 0x0020;
const IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE: u16 = 0x0040;
const IMAGE_DLLCHARACTERISTICS_NX_COMPAT: u16 = 0x0100;
const REQUIRED_SECURITY_FLAGS: u16 = IMAGE_DLLCHARACTERISTICS_HIGH_ENTROPY_VA
    | IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE
    | IMAGE_DLLCHARACTERISTICS_NX_COMPAT;
const IMPORT_DIRECTORY_INDEX: usize = 1;
const DELAY_IMPORT_DIRECTORY_INDEX: usize = 13;
const MAX_IMPORT_DESCRIPTORS: usize = 1024;
const MAX_DLL_NAME_BYTES: usize = 260;

const ALLOWED_OS_DLLS: &[&str] = &[
    "advapi32.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "combase.dll",
    "d2d1.dll",
    "dwrite.dll",
    "gdi32.dll",
    "iphlpapi.dll",
    "kernel32.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleaut32.dll",
    "psapi.dll",
    "shell32.dll",
    "shlwapi.dll",
    "uiautomationcore.dll",
    "user32.dll",
    "userenv.dll",
    "ws2_32.dll",
];

#[derive(Debug, Clone, Copy)]
struct SectionHeader {
    virtual_size: u32,
    virtual_address: u32,
    size_of_raw_data: u32,
    pointer_to_raw_data: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PeVerification {
    pub(crate) size_bytes: usize,
    pub(crate) machine: u16,
    pub(crate) subsystem: u16,
    pub(crate) dll_characteristics: u16,
    pub(crate) imports: BTreeSet<String>,
    pub(crate) delay_imports: BTreeSet<String>,
    pub(crate) sha256: String,
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    let end = offset.checked_add(2).ok_or("PE offset overflow")?;
    let slice = bytes.get(offset..end).ok_or("unexpected end of PE file")?;
    let raw: [u8; 2] = slice.try_into()?;
    Ok(u16::from_le_bytes(raw))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    let end = offset.checked_add(4).ok_or("PE offset overflow")?;
    let slice = bytes.get(offset..end).ok_or("unexpected end of PE file")?;
    let raw: [u8; 4] = slice.try_into()?;
    Ok(u32::from_le_bytes(raw))
}

fn rva_to_offset(sections: &[SectionHeader], rva: u32) -> Option<usize> {
    for section in sections {
        if let Some(delta) = rva.checked_sub(section.virtual_address) {
            let within_virtual = section.virtual_size == 0 || delta < section.virtual_size;
            if delta < section.size_of_raw_data && within_virtual {
                let raw_offset = section.pointer_to_raw_data.checked_add(delta)?;
                return usize::try_from(raw_offset).ok();
            }
        }
    }
    None
}

fn read_c_string(bytes: &[u8], offset: usize) -> Result<String> {
    let rest = bytes
        .get(offset..)
        .ok_or("PE string offset is outside the file")?;
    let limit = rest.len().min(MAX_DLL_NAME_BYTES);
    let window = rest.get(..limit).ok_or("PE string window out of bounds")?;
    let terminator = window
        .iter()
        .position(|&byte| byte == 0)
        .ok_or("unterminated DLL name in PE import table")?;
    let raw = window
        .get(..terminator)
        .ok_or("PE DLL name slice out of bounds")?;
    if raw.is_empty() {
        return Err("empty DLL name in PE import table".into());
    }
    let text = std::str::from_utf8(raw)?;
    Ok(text.to_ascii_lowercase())
}

fn read_data_directory(
    bytes: &[u8],
    dir_table_offset: usize,
    dir_count: usize,
    index: usize,
) -> Result<Option<(u32, u32)>> {
    if index >= dir_count {
        return Ok(None);
    }
    let entry_offset = dir_table_offset
        .checked_add(
            index
                .checked_mul(8)
                .ok_or("data directory offset overflow")?,
        )
        .ok_or("data directory offset overflow")?;
    let rva = read_u32(bytes, entry_offset)?;
    let size = read_u32(bytes, entry_offset.checked_add(4).ok_or("offset overflow")?)?;
    if rva == 0 || size == 0 {
        return Ok(None);
    }
    Ok(Some((rva, size)))
}

fn parse_standard_imports(
    bytes: &[u8],
    sections: &[SectionHeader],
    dir_rva: u32,
) -> Result<BTreeSet<String>> {
    let start = rva_to_offset(sections, dir_rva)
        .ok_or("PE import directory RVA does not map to any section")?;
    let mut imports = BTreeSet::new();
    for index in 0..MAX_IMPORT_DESCRIPTORS {
        let offset = start
            .checked_add(index.checked_mul(20).ok_or("import descriptor overflow")?)
            .ok_or("import descriptor overflow")?;
        let end = offset.checked_add(20).ok_or("import descriptor overflow")?;
        let descriptor = bytes
            .get(offset..end)
            .ok_or("truncated PE import descriptor")?;
        if descriptor.iter().all(|&byte| byte == 0) {
            return Ok(imports);
        }
        let name_rva = read_u32(bytes, offset.checked_add(12).ok_or("offset overflow")?)?;
        if name_rva == 0 {
            return Err("PE import descriptor is missing a DLL name RVA".into());
        }
        let name_offset = rva_to_offset(sections, name_rva)
            .ok_or("PE import DLL name RVA does not map to any section")?;
        imports.insert(read_c_string(bytes, name_offset)?);
    }
    Err("PE import table exceeded descriptor limit without a null terminator".into())
}

fn parse_delay_imports(
    bytes: &[u8],
    sections: &[SectionHeader],
    dir_rva: u32,
) -> Result<BTreeSet<String>> {
    let start = rva_to_offset(sections, dir_rva)
        .ok_or("PE delay-load import directory RVA does not map to any section")?;
    let mut imports = BTreeSet::new();
    for index in 0..MAX_IMPORT_DESCRIPTORS {
        let offset = start
            .checked_add(
                index
                    .checked_mul(32)
                    .ok_or("delay-load descriptor overflow")?,
            )
            .ok_or("delay-load descriptor overflow")?;
        let end = offset
            .checked_add(32)
            .ok_or("delay-load descriptor overflow")?;
        let descriptor = bytes
            .get(offset..end)
            .ok_or("truncated PE delay-load import descriptor")?;
        if descriptor.iter().all(|&byte| byte == 0) {
            return Ok(imports);
        }
        let attrs = read_u32(bytes, offset)?;
        if (attrs & 1) == 0 {
            return Err("unsupported VA-based delay-load import descriptor".into());
        }
        let name_rva = read_u32(bytes, offset.checked_add(4).ok_or("offset overflow")?)?;
        if name_rva == 0 {
            return Err("PE delay-load import descriptor is missing a DLL name RVA".into());
        }
        let name_offset = rva_to_offset(sections, name_rva)
            .ok_or("PE delay-load DLL name RVA does not map to any section")?;
        imports.insert(read_c_string(bytes, name_offset)?);
    }
    Err("PE delay-load import table exceeded descriptor limit without a null terminator".into())
}

fn is_allowed_os_dll(dll_name: &str) -> bool {
    ALLOWED_OS_DLLS.contains(&dll_name)
        || (dll_name.starts_with("api-ms-win-core-")
            && Path::new(dll_name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dll")))
}

fn sha256_hex(bytes: &[u8]) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}

struct ParsedHeaders {
    machine: u16,
    subsystem: u16,
    dll_characteristics: u16,
    dir_table_offset: usize,
    dir_count: usize,
    section_table_offset: usize,
    section_count: usize,
}

fn parse_pe_headers(bytes: &[u8]) -> Result<ParsedHeaders> {
    if bytes.get(..2) != Some(b"MZ") {
        return Err("file is missing DOS MZ header".into());
    }
    let pe_offset = usize::try_from(read_u32(bytes, 0x3C)?)?;
    let pe_sig_end = pe_offset
        .checked_add(4)
        .ok_or("PE header offset overflow")?;
    if bytes.get(pe_offset..pe_sig_end) != Some(b"PE\0\0") {
        return Err("file is missing PE signature".into());
    }

    let coff_offset = pe_sig_end;
    let machine = read_u16(bytes, coff_offset)?;
    if machine != IMAGE_FILE_MACHINE_AMD64 {
        return Err(format!(
            "unsupported PE machine 0x{machine:04x}; expected x64 (0x{IMAGE_FILE_MACHINE_AMD64:04x})"
        )
        .into());
    }

    let section_count = usize::from(read_u16(bytes, coff_offset + 2)?);
    if section_count == 0 {
        return Err("PE file contains zero sections".into());
    }

    let optional_size = usize::from(read_u16(bytes, coff_offset + 16)?);
    if optional_size < 112 {
        return Err(format!("PE optional header too small ({optional_size} bytes)").into());
    }

    let characteristics = read_u16(bytes, coff_offset + 18)?;
    if (characteristics & IMAGE_FILE_EXECUTABLE_IMAGE) == 0
        || (characteristics & IMAGE_FILE_DLL) != 0
    {
        return Err(format!(
            "PE file is not a standalone executable image (characteristics 0x{characteristics:04x})"
        )
        .into());
    }

    let opt_offset = coff_offset
        .checked_add(20)
        .ok_or("optional header offset overflow")?;
    let section_table_offset = opt_offset
        .checked_add(optional_size)
        .ok_or("optional header end overflow")?;
    if section_table_offset > bytes.len() {
        return Err("PE optional header extends beyond end of file".into());
    }

    let magic = read_u16(bytes, opt_offset)?;
    if magic != PE32_PLUS_MAGIC {
        return Err(format!(
            "unsupported PE optional header magic 0x{magic:04x}; expected PE32+ (0x{PE32_PLUS_MAGIC:04x})"
        )
        .into());
    }

    let subsystem = read_u16(bytes, opt_offset + 68)?;
    if subsystem != IMAGE_SUBSYSTEM_WINDOWS_GUI {
        return Err(format!(
            "unexpected PE subsystem {subsystem}; expected Windows GUI ({IMAGE_SUBSYSTEM_WINDOWS_GUI})"
        )
        .into());
    }

    let dll_characteristics = read_u16(bytes, opt_offset + 70)?;
    let missing_flags = REQUIRED_SECURITY_FLAGS & !dll_characteristics;
    if missing_flags != 0 {
        return Err(format!(
            "PE is missing required security flags 0x{missing_flags:04x} (got 0x{dll_characteristics:04x})"
        )
        .into());
    }

    let declared_dirs = usize::try_from(read_u32(bytes, opt_offset + 108)?)?;
    let max_dirs = (optional_size - 112) / 8;
    Ok(ParsedHeaders {
        machine,
        subsystem,
        dll_characteristics,
        dir_table_offset: opt_offset + 112,
        dir_count: declared_dirs.min(max_dirs),
        section_table_offset,
        section_count,
    })
}

fn parse_sections(
    bytes: &[u8],
    table_offset: usize,
    section_count: usize,
) -> Result<Vec<SectionHeader>> {
    let mut sections = Vec::with_capacity(section_count);
    for index in 0..section_count {
        let offset = table_offset
            .checked_add(index.checked_mul(40).ok_or("section table overflow")?)
            .ok_or("section table overflow")?;
        if offset.checked_add(40).ok_or("section table overflow")? > bytes.len() {
            return Err("PE section table extends beyond end of file".into());
        }
        sections.push(SectionHeader {
            virtual_size: read_u32(bytes, offset + 8)?,
            virtual_address: read_u32(bytes, offset + 12)?,
            size_of_raw_data: read_u32(bytes, offset + 16)?,
            pointer_to_raw_data: read_u32(bytes, offset + 20)?,
        });
    }
    Ok(sections)
}

pub(crate) fn verify_pe_bytes(bytes: &[u8]) -> Result<PeVerification> {
    let headers = parse_pe_headers(bytes)?;
    let sections = parse_sections(bytes, headers.section_table_offset, headers.section_count)?;

    let Some((import_rva, _)) = read_data_directory(
        bytes,
        headers.dir_table_offset,
        headers.dir_count,
        IMPORT_DIRECTORY_INDEX,
    )?
    else {
        return Err("PE file has no import directory".into());
    };
    let imports = parse_standard_imports(bytes, &sections, import_rva)?;
    if imports.is_empty() {
        return Err("PE import directory lists zero DLLs".into());
    }

    let delay_imports = match read_data_directory(
        bytes,
        headers.dir_table_offset,
        headers.dir_count,
        DELAY_IMPORT_DIRECTORY_INDEX,
    )? {
        Some((delay_rva, _)) => parse_delay_imports(bytes, &sections, delay_rva)?,
        None => BTreeSet::new(),
    };

    let disallowed: Vec<String> = imports
        .iter()
        .chain(delay_imports.iter())
        .filter(|dll| !is_allowed_os_dll(dll))
        .cloned()
        .collect();
    if !disallowed.is_empty() {
        return Err(format!(
            "portable Windows EXE imports disallowed non-OS DLL(s): {}",
            disallowed.join(", ")
        )
        .into());
    }

    Ok(PeVerification {
        size_bytes: bytes.len(),
        machine: headers.machine,
        subsystem: headers.subsystem,
        dll_characteristics: headers.dll_characteristics,
        imports,
        delay_imports,
        sha256: sha256_hex(bytes)?,
    })
}

pub(crate) fn format_sha256_line(sha256: &str, file_name: &str) -> String {
    format!("{sha256}  {file_name}\n")
}

pub(crate) fn verify_windows_exe(path: &Path, write_sha256: Option<&Path>) -> Result {
    let bytes =
        fs::read(path).map_err(|error| format!("failed to read `{}`: {error}", path.display()))?;
    let report = verify_pe_bytes(&bytes)?;
    if let Some(sha_path) = write_sha256 {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("Windows executable path is missing a valid UTF-8 file name")?;
        if let Some(parent) = sha_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(sha_path, format_sha256_line(&report.sha256, file_name))?;
    }
    let dlls: Vec<&str> = report
        .imports
        .iter()
        .chain(report.delay_imports.iter())
        .map(String::as_str)
        .collect();
    println!(
        "Verified portable Windows EXE: {} ({} bytes, machine=0x{:04x}, subsystem={}, dll_flags=0x{:04x}, imports={}, sha256={})",
        path.display(),
        report.size_bytes,
        report.machine,
        report.subsystem,
        report.dll_characteristics,
        dlls.join(", "),
        report.sha256
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::Scratch;

    fn write_u16(buf: &mut [u8], offset: usize, value: u16) -> Result {
        let end = offset.checked_add(2).ok_or("offset overflow")?;
        let target = buf.get_mut(offset..end).ok_or("slice out of bounds")?;
        target.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn write_u32(buf: &mut [u8], offset: usize, value: u32) -> Result {
        let end = offset.checked_add(4).ok_or("offset overflow")?;
        let target = buf.get_mut(offset..end).ok_or("slice out of bounds")?;
        target.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn build_synthetic_pe(
        machine: u16,
        subsystem: u16,
        dll_characteristics: u16,
        imports: &[&str],
        delay_imports: &[&str],
    ) -> Result<Vec<u8>> {
        let pe_offset: usize = 0x80;
        let coff_offset = pe_offset + 4;
        let opt_offset = coff_offset + 20;
        let optional_size: usize = 240;
        let section_table_offset = opt_offset + optional_size;
        let section_raw_offset: usize = 0x200;
        let section_rva: u32 = 0x1000;

        let mut section_data = Vec::new();
        let import_dir_rva = section_rva;
        let import_table_bytes = (imports.len() + 1) * 20;
        section_data.resize(import_table_bytes, 0);

        let mut delay_dir_rva = 0_u32;
        let mut delay_dir_size = 0_u32;
        let delay_table_offset = section_data.len();
        if !delay_imports.is_empty() {
            delay_dir_rva = section_rva + u32::try_from(delay_table_offset)?;
            let table_bytes = (delay_imports.len() + 1) * 32;
            delay_dir_size = u32::try_from(table_bytes)?;
            section_data.resize(delay_table_offset + table_bytes, 0);
        }

        for (index, dll) in imports.iter().enumerate() {
            let name_rva = section_rva + u32::try_from(section_data.len())?;
            section_data.extend_from_slice(dll.as_bytes());
            section_data.push(0);
            write_u32(&mut section_data, index * 20 + 12, name_rva)?;
        }

        for (index, dll) in delay_imports.iter().enumerate() {
            let name_rva = section_rva + u32::try_from(section_data.len())?;
            section_data.extend_from_slice(dll.as_bytes());
            section_data.push(0);
            let entry = delay_table_offset + index * 32;
            write_u32(&mut section_data, entry, 1)?;
            write_u32(&mut section_data, entry + 4, name_rva)?;
        }

        let mut image = vec![0_u8; section_raw_offset + section_data.len()];
        image
            .get_mut(..2)
            .ok_or("header too small")?
            .copy_from_slice(b"MZ");
        write_u32(&mut image, 0x3C, u32::try_from(pe_offset)?)?;
        image
            .get_mut(pe_offset..pe_offset + 4)
            .ok_or("PE signature out of bounds")?
            .copy_from_slice(b"PE\0\0");

        write_u16(&mut image, coff_offset, machine)?;
        write_u16(&mut image, coff_offset + 2, 1)?;
        write_u16(&mut image, coff_offset + 16, u16::try_from(optional_size)?)?;
        write_u16(&mut image, coff_offset + 18, IMAGE_FILE_EXECUTABLE_IMAGE)?;

        write_u16(&mut image, opt_offset, PE32_PLUS_MAGIC)?;
        write_u16(&mut image, opt_offset + 68, subsystem)?;
        write_u16(&mut image, opt_offset + 70, dll_characteristics)?;
        write_u32(&mut image, opt_offset + 108, 16)?;

        let dir_table = opt_offset + 112;
        write_u32(
            &mut image,
            dir_table + IMPORT_DIRECTORY_INDEX * 8,
            import_dir_rva,
        )?;
        write_u32(
            &mut image,
            dir_table + IMPORT_DIRECTORY_INDEX * 8 + 4,
            u32::try_from(import_table_bytes)?,
        )?;
        write_u32(
            &mut image,
            dir_table + DELAY_IMPORT_DIRECTORY_INDEX * 8,
            delay_dir_rva,
        )?;
        write_u32(
            &mut image,
            dir_table + DELAY_IMPORT_DIRECTORY_INDEX * 8 + 4,
            delay_dir_size,
        )?;

        let section_len = u32::try_from(section_data.len())?;
        write_u32(&mut image, section_table_offset + 8, section_len)?;
        write_u32(&mut image, section_table_offset + 12, section_rva)?;
        write_u32(&mut image, section_table_offset + 16, section_len)?;
        write_u32(
            &mut image,
            section_table_offset + 20,
            u32::try_from(section_raw_offset)?,
        )?;

        image
            .get_mut(section_raw_offset..)
            .ok_or("section raw data out of bounds")?
            .copy_from_slice(&section_data);
        Ok(image)
    }

    #[test]
    fn accepts_portable_x64_gui_pe_with_builtin_os_dlls() -> Result {
        let pe = build_synthetic_pe(
            IMAGE_FILE_MACHINE_AMD64,
            IMAGE_SUBSYSTEM_WINDOWS_GUI,
            REQUIRED_SECURITY_FLAGS | 0x8000,
            &[
                "KERNEL32.dll",
                "user32.dll",
                "d2d1.dll",
                "iphlpapi.dll",
                "shlwapi.dll",
                "api-ms-win-core-synch-l1-2-0.dll",
            ],
            &[],
        )?;
        let verified = verify_pe_bytes(&pe)?;
        assert_eq!(verified.machine, IMAGE_FILE_MACHINE_AMD64);
        assert_eq!(verified.subsystem, IMAGE_SUBSYSTEM_WINDOWS_GUI);
        assert!(verified.imports.contains("kernel32.dll"));
        assert!(verified.imports.contains("iphlpapi.dll"));
        assert!(verified.imports.contains("shlwapi.dll"));
        assert!(
            verified
                .imports
                .contains("api-ms-win-core-synch-l1-2-0.dll")
        );
        assert!(verified.delay_imports.is_empty());
        assert_eq!(verified.sha256.len(), 64);
        Ok(())
    }

    #[test]
    fn rejects_dynamic_vcruntime_ucrt_and_webview_imports() -> Result {
        let with_vcruntime = build_synthetic_pe(
            IMAGE_FILE_MACHINE_AMD64,
            IMAGE_SUBSYSTEM_WINDOWS_GUI,
            REQUIRED_SECURITY_FLAGS,
            &[
                "KERNEL32.dll",
                "VCRUNTIME140.dll",
                "api-ms-win-crt-runtime-l1-1-0.dll",
            ],
            &[],
        )?;
        let Err(err) = verify_pe_bytes(&with_vcruntime) else {
            return Err("dynamic CRT imports must fail portability verification".into());
        };
        let err = err.to_string();
        assert!(err.contains("vcruntime140.dll"));
        assert!(err.contains("api-ms-win-crt-runtime-l1-1-0.dll"));

        let with_delay_webview = build_synthetic_pe(
            IMAGE_FILE_MACHINE_AMD64,
            IMAGE_SUBSYSTEM_WINDOWS_GUI,
            REQUIRED_SECURITY_FLAGS,
            &["KERNEL32.dll"],
            &["WebView2Loader.dll"],
        )?;
        let Err(delay_err) = verify_pe_bytes(&with_delay_webview) else {
            return Err("delay-loaded WebView2 runtime must fail portability verification".into());
        };
        let delay_err = delay_err.to_string();
        assert!(delay_err.contains("webview2loader.dll"));
        Ok(())
    }

    #[test]
    fn rejects_console_subsystem_wrong_arch_and_missing_security_flags() -> Result {
        let console_pe = build_synthetic_pe(
            IMAGE_FILE_MACHINE_AMD64,
            3,
            REQUIRED_SECURITY_FLAGS,
            &["KERNEL32.dll"],
            &[],
        )?;
        assert!(verify_pe_bytes(&console_pe).is_err());

        let x86_pe = build_synthetic_pe(
            0x014C,
            IMAGE_SUBSYSTEM_WINDOWS_GUI,
            REQUIRED_SECURITY_FLAGS,
            &["KERNEL32.dll"],
            &[],
        )?;
        assert!(verify_pe_bytes(&x86_pe).is_err());

        let insecure_pe = build_synthetic_pe(
            IMAGE_FILE_MACHINE_AMD64,
            IMAGE_SUBSYSTEM_WINDOWS_GUI,
            IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE,
            &["KERNEL32.dll"],
            &[],
        )?;
        assert!(verify_pe_bytes(&insecure_pe).is_err());

        assert!(verify_pe_bytes(b"not a pe binary").is_err());
        Ok(())
    }

    #[test]
    fn writes_gnu_compatible_sha256_checksum_file() -> Result {
        let scratch = Scratch::create()?;
        let exe_path = scratch.0.join("ZeEx-0.1.0-windows-x64.exe");
        let sha_path = scratch.0.join("ZeEx-0.1.0-windows-x64.exe.sha256");
        let pe = build_synthetic_pe(
            IMAGE_FILE_MACHINE_AMD64,
            IMAGE_SUBSYSTEM_WINDOWS_GUI,
            REQUIRED_SECURITY_FLAGS,
            &["KERNEL32.dll"],
            &[],
        )?;
        fs::write(&exe_path, &pe)?;
        verify_windows_exe(&exe_path, Some(&sha_path))?;
        let checksum_line = fs::read_to_string(&sha_path)?;
        let expected = format_sha256_line(&sha256_hex(&pe)?, "ZeEx-0.1.0-windows-x64.exe");
        assert_eq!(checksum_line, expected);
        assert!(checksum_line.ends_with("  ZeEx-0.1.0-windows-x64.exe\n"));
        assert!(!checksum_line.contains('\r'));
        Ok(())
    }
}
