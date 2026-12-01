//! Independent verification of imported PE headers and section metadata.
//! The native loader remains responsible for relocation and execution semantics.
use anyhow::{Context, Result, ensure};

use super::model::{Directory, Image, Section};

fn bytes<const N: usize>(data: &[u8], offset: usize) -> Result<[u8; N]> {
    Ok(data
        .get(offset..offset.checked_add(N).context("PE offset overflow")?)
        .context("truncated PE header")?
        .try_into()?)
}
fn u16(data: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(bytes(data, offset)?))
}
fn u32(data: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(bytes(data, offset)?))
}
fn u64(data: &[u8], offset: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(bytes(data, offset)?))
}

pub fn verify(image: &Image, data: &[u8]) -> Result<()> {
    image.validate()?;
    ensure!(data.starts_with(b"MZ"), "missing DOS header");
    let header = u32(data, 0x3c)? as usize;
    ensure!(
        bytes::<4>(data, header)? == *b"PE\0\0",
        "missing PE signature"
    );
    ensure!(
        u16(data, header + 4)? == image.machine,
        "PE machine mismatch"
    );
    let optional = header + 24;
    let optional_size = usize::from(u16(data, header + 20)?);
    let (bits, minimum, base) = match u16(data, optional)? {
        0x10b => (32, 96, u32(data, optional + 28)? as u64),
        0x20b => (64, 112, u64(data, optional + 24)?),
        _ => anyhow::bail!("unsupported optional PE header"),
    };
    ensure!(optional_size >= minimum, "short optional header");
    ensure!(
        bits == image.bits
            && base == image.image_base
            && u32(data, optional + 16)? as u64 == image.entry_rva
            && u32(data, optional + 56)? as u64 == image.image_size,
        "PE loader metadata mismatch"
    );
    let count = u32(data, optional + minimum - 4)?.min(16) as usize;
    ensure!(
        minimum + count * 8 <= optional_size,
        "directories exceed optional header"
    );
    let dirs = (0..count)
        .map(|i| {
            let start = optional + minimum + i * 8;
            Ok(Directory {
                index: i as u32,
                rva: u32(data, start)? as u64,
                size: u32(data, start + 4)? as u64,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(dirs == image.directories, "PE directories mismatch");
    let section_count = usize::from(u16(data, header + 6)?);
    ensure!(
        section_count <= 96 && section_count == image.sections.len(),
        "PE section count mismatch"
    );
    let start = optional + optional_size;
    for (index, expected) in image.sections.iter().enumerate() {
        let off = start + index * 40;
        let name = bytes::<8>(data, off)?;
        let name = name.split(|b| *b == 0).next().unwrap_or(&[]);
        let section = Section {
            name: String::from_utf8_lossy(name).into_owned(),
            virtual_size: u32(data, off + 8)? as u64,
            rva: u32(data, off + 12)? as u64,
            raw_size: u32(data, off + 16)? as u64,
            raw_offset: u32(data, off + 20)? as u64,
            flags: u32(data, off + 36)?,
        };
        ensure!(&section == expected, "PE section metadata mismatch");
    }
    Ok(())
}
