//! Inspect ELF64 program headers in the already authenticated, bounded image.
//! Require a file-backed executable entry. A static PIE can contain relocations.

pub(super) fn compatible(image: &[u8], arch: &str) -> bool {
    let machine = match arch {
        "x86_64" => 62,
        "aarch64" => 183,
        _ => return false,
    };
    layout(image, machine).unwrap_or(false)
}

fn layout(image: &[u8], machine: u16) -> Option<bool> {
    let header = image.get(..64)?;
    let short = |offset| {
        Some(u16::from_le_bytes(
            header.get(offset..)?.first_chunk::<2>().copied()?,
        ))
    };
    let word = |data: &[u8], offset| {
        Some(u64::from_le_bytes(
            data.get(offset..)?.first_chunk::<8>().copied()?,
        ))
    };
    if &header[..7] != b"\x7fELF\x02\x01\x01"
        || !matches!(header[7], 0 | 3)
        || !matches!(short(16)?, 2 | 3)
        || short(18)? != machine
        || header[20..24] != 1u32.to_le_bytes()
        || short(52)? != 64
        || short(54)? != 56
    {
        return None;
    }
    let entry = word(header, 24)?;
    let start = usize::try_from(word(header, 32)?).ok()?;
    let count = usize::from(short(56)?);
    if entry == 0 || start < 64 || !(1..=128).contains(&count) {
        return None;
    }
    let mut executable = false;
    let mut dynamic = false;
    for segment in image.get(start..)?.get(..count * 56)?.as_chunks::<56>().0 {
        let offset = usize::try_from(word(segment, 8)?).ok()?;
        let length = usize::try_from(word(segment, 32)?).ok()?;
        let data = image.get(offset..)?.get(..length)?;
        match u32::from_le_bytes(*segment.first_chunk::<4>()?) {
            1 => {
                let addr = word(segment, 16)?;
                if length as u64 > word(segment, 40)? {
                    return None;
                }
                if segment[4] & 1 != 0 && (addr..addr.checked_add(length as u64)?).contains(&entry)
                {
                    executable = true;
                }
            }
            2 => {
                if dynamic || !length.is_multiple_of(16) {
                    return None;
                }
                for item in data.as_chunks::<16>().0 {
                    match word(item, 0)? {
                        0 => {
                            dynamic = true;
                            break;
                        }
                        1 => return None, // DT_NEEDED
                        _ => {}
                    }
                }
                if !dynamic {
                    return None;
                }
            }
            3 => return None, // PT_INTERP
            _ => {}
        }
    }
    Some(executable)
}
