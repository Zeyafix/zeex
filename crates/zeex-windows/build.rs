#![forbid(unsafe_code)]

use std::env;
use std::error::Error;
use std::fs;
use std::path::PathBuf;

const APP_ICON_RESOURCE_ID: u16 = 1;
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const LANG_EN_US: u16 = 0x0409;
const RES_HEADER_BYTES: u32 = 32;
const REQUIRED_SIZES: [u16; 7] = [16, 24, 32, 48, 64, 128, 256];

struct IconEntry<'a> {
    header_prefix: [u8; 12],
    width: u16,
    height: u16,
    data: &'a [u8],
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, Box<dyn Error>> {
    let end = offset.checked_add(2).ok_or("ICO u16 offset overflow")?;
    let slice = bytes.get(offset..end).ok_or("unexpected end of ICO file")?;
    let raw: [u8; 2] = slice.try_into()?;
    Ok(u16::from_le_bytes(raw))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, Box<dyn Error>> {
    let end = offset.checked_add(4).ok_or("ICO u32 offset overflow")?;
    let slice = bytes.get(offset..end).ok_or("unexpected end of ICO file")?;
    let raw: [u8; 4] = slice.try_into()?;
    Ok(u32::from_le_bytes(raw))
}

fn parse_ico(bytes: &[u8]) -> Result<Vec<IconEntry<'_>>, Box<dyn Error>> {
    if bytes.len() < 6 {
        return Err("ICO file is smaller than 6-byte header".into());
    }
    let reserved = read_u16_le(bytes, 0)?;
    let image_type = read_u16_le(bytes, 2)?;
    let count = usize::from(read_u16_le(bytes, 4)?);
    if reserved != 0 || image_type != 1 || count == 0 {
        return Err("invalid ICO header".into());
    }

    let mut entries = Vec::with_capacity(count);
    for index in 0..count {
        let entry_offset = 6usize
            .checked_add(index.checked_mul(16).ok_or("ICO directory overflow")?)
            .ok_or("ICO directory overflow")?;
        let prefix_end = entry_offset
            .checked_add(12)
            .ok_or("ICO entry prefix overflow")?;
        let prefix_slice = bytes
            .get(entry_offset..prefix_end)
            .ok_or("truncated ICO directory entry")?;
        let header_prefix: [u8; 12] = prefix_slice.try_into()?;
        let [raw_w, raw_h, ..] = header_prefix;
        let width = if raw_w == 0 { 256 } else { u16::from(raw_w) };
        let height = if raw_h == 0 { 256 } else { u16::from(raw_h) };
        let data_size = usize::try_from(read_u32_le(bytes, entry_offset + 8)?)?;
        let data_offset = usize::try_from(read_u32_le(bytes, prefix_end)?)?;
        let data_end = data_offset
            .checked_add(data_size)
            .ok_or("ICO image payload overflow")?;
        let data = bytes
            .get(data_offset..data_end)
            .ok_or("ICO image payload out of bounds")?;
        if data.is_empty() {
            return Err("ICO image payload is empty".into());
        }
        entries.push(IconEntry {
            header_prefix,
            width,
            height,
            data,
        });
    }

    for required in REQUIRED_SIZES {
        let present = entries
            .iter()
            .any(|entry| entry.width == required && entry.height == required);
        if !present {
            return Err(format!("ICO is missing required {required}x{required} frame").into());
        }
    }

    Ok(entries)
}

fn push_res_record(
    out: &mut Vec<u8>,
    type_id: u16,
    name_id: u16,
    memory_flags: u16,
    data: &[u8],
) -> Result<(), Box<dyn Error>> {
    let data_size = u32::try_from(data.len())?;
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&RES_HEADER_BYTES.to_le_bytes());
    out.extend_from_slice(&0xFFFF_u16.to_le_bytes());
    out.extend_from_slice(&type_id.to_le_bytes());
    out.extend_from_slice(&0xFFFF_u16.to_le_bytes());
    out.extend_from_slice(&name_id.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&memory_flags.to_le_bytes());
    out.extend_from_slice(&LANG_EN_US.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    Ok(())
}

fn compile_icon_res(entries: &[IconEntry<'_>]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut out = Vec::new();
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&RES_HEADER_BYTES.to_le_bytes());
    out.extend_from_slice(&0xFFFF_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0xFFFF_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());

    let count = u16::try_from(entries.len())?;
    let mut group_data = Vec::with_capacity(6 + entries.len() * 14);
    group_data.extend_from_slice(&0_u16.to_le_bytes());
    group_data.extend_from_slice(&1_u16.to_le_bytes());
    group_data.extend_from_slice(&count.to_le_bytes());

    for (index, entry) in entries.iter().enumerate() {
        let icon_id = u16::try_from(index + 1)?;
        push_res_record(&mut out, RT_ICON, icon_id, 0x1010, entry.data)?;
        group_data.extend_from_slice(&entry.header_prefix);
        group_data.extend_from_slice(&icon_id.to_le_bytes());
    }

    push_res_record(
        &mut out,
        RT_GROUP_ICON,
        APP_ICON_RESOURCE_ID,
        0x1030,
        &group_data,
    )?;

    Ok(out)
}

fn main() -> Result<(), Box<dyn Error>> {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("no manifest dir")?);
    let ico_path = manifest_dir
        .join("..")
        .join("..")
        .join("assets")
        .join("icons")
        .join("zeex.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    let ico_bytes = fs::read(&ico_path)?;
    let entries = parse_ico(&ico_bytes)?;
    let res_bytes = compile_icon_res(&entries)?;

    let is_windows = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let is_msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if is_windows && is_msvc {
        let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("no OUT_DIR")?);
        let res_path = out_dir.join("zeex_icon.res");
        fs::write(&res_path, &res_bytes)?;
        println!("cargo:rustc-link-arg={}", res_path.display());
    }

    Ok(())
}
