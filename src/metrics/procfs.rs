use super::{Error, Interfaces, Memory};
use dn7_types::ByteCount;
#[cfg(any(target_os = "linux", test))]
use std::io::{BufRead, Read};

const CPU_LIMIT: usize = 1024;
pub(super) const MEMORY_LIMIT: usize = 64 * 1024;
pub(super) const NETWORK_LIMIT: usize = 1024 * 1024;

#[cfg(any(target_os = "linux", test))]
pub(super) fn read_cpu(reader: impl BufRead) -> Result<Vec<u8>, Error> {
    let mut buf = Vec::new();
    reader
        .take((CPU_LIMIT + 1) as u64)
        .read_until(b'\n', &mut buf)
        .map_err(|_| Error::Read)?;
    bounded(&buf, CPU_LIMIT)?;
    Ok(buf)
}

#[cfg(any(target_os = "linux", test))]
pub(super) fn read_file(reader: impl Read, cap: usize) -> Result<Vec<u8>, Error> {
    let mut buf = Vec::new();
    reader
        .take((cap + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|_| Error::Read)?;
    bounded(&buf, cap)?;
    Ok(buf)
}

fn bounded(bytes: &[u8], max: usize) -> Result<(), Error> {
    if bytes.len() > max {
        return Err(Error::Oversize);
    }
    Ok(())
}

fn number(raw: &[u8]) -> Result<u64, Error> {
    if raw.is_empty() || raw.len() > 20 || !raw.iter().all(u8::is_ascii_digit) {
        return Err(Error::Invalid);
    }
    raw.iter()
        .try_fold(0u64, |n, b| {
            n.checked_mul(10)?.checked_add(u64::from(*b - b'0'))
        })
        .ok_or(Error::Invalid)
}

fn fields(row: &[u8]) -> impl Iterator<Item = &[u8]> {
    row.split(u8::is_ascii_whitespace).filter(|x| !x.is_empty())
}

pub(super) fn cpu(line: &[u8]) -> Result<[u64; 8], Error> {
    bounded(line, CPU_LIMIT)?;
    let mut parts = fields(line);
    if parts.next() != Some(b"cpu".as_slice()) {
        return Err(Error::Invalid);
    }
    let mut ticks = [0; 8];
    for counter in &mut ticks {
        *counter = number(parts.next().ok_or(Error::Invalid)?)?;
    }
    for raw in parts {
        number(raw)?;
    }
    Ok(ticks)
}

pub(super) fn memory(source: &[u8]) -> Result<Memory, Error> {
    bounded(source, MEMORY_LIMIT)?;
    let (mut total, mut available) = (None, None);
    for row in source.split(|&b| b == b'\n') {
        let mut parts = fields(row);
        let field = match parts.next() {
            Some(b"MemTotal:") => &mut total,
            Some(b"MemAvailable:") => &mut available,
            _ => continue,
        };
        if field.is_some() {
            return Err(Error::Invalid);
        }
        let value = number(parts.next().ok_or(Error::Invalid)?)?;
        if parts.next() != Some(b"kB".as_slice()) || parts.next().is_some() {
            return Err(Error::Invalid);
        }
        *field = Some(value.checked_mul(1024).ok_or(Error::Invalid)?);
    }
    let total = total.ok_or(Error::Invalid)?;
    let available = available.ok_or(Error::Invalid)?;
    if total == 0 || available > total {
        return Err(Error::Invalid);
    }
    Ok(Memory {
        total_bytes: ByteCount::new(total),
        available_bytes: ByteCount::new(available),
    })
}

pub(super) fn network(source: &[u8]) -> Result<Interfaces, Error> {
    bounded(source, NETWORK_LIMIT)?;
    let mut lines = source.split(|&b| b == b'\n');
    let mut header = lines.next().ok_or(Error::Invalid)?.split(|&b| b == b'|');
    if !matches!(header.next(),Some(s) if s.trim_ascii()==b"Inter-")
        || !matches!(header.next(),Some(s) if s.trim_ascii()==b"Receive")
        || !matches!(header.next(),Some(s) if s.trim_ascii()==b"Transmit")
        || header.next().is_some()
    {
        return Err(Error::Invalid);
    }
    let mut columns = lines.next().ok_or(Error::Invalid)?.split(|&b| b == b'|');
    if !matches!(columns.next(),Some(s) if s.trim_ascii()==b"face") {
        return Err(Error::Invalid);
    }
    for _ in 0..2 {
        let mut names = fields(columns.next().ok_or(Error::Invalid)?);
        if names.next() != Some(b"bytes".as_slice()) || names.count() != 7 {
            return Err(Error::Invalid);
        }
    }
    if columns.next().is_some() {
        return Err(Error::Invalid);
    }
    let mut links = Interfaces::new();
    for row in lines.filter(|line| !line.trim_ascii().is_empty()) {
        let sep = row.iter().rposition(|b| *b == b':').ok_or(Error::Invalid)?;
        let name = row[..sep].trim_ascii();
        if name.is_empty()
            || name.len() > 15
            || name.iter().any(|c| c.is_ascii_whitespace() || *c == 0)
        {
            return Err(Error::Invalid);
        }
        let mut counters = fields(&row[sep + 1..]);
        let mut bytes = [0; 2];
        for direction in &mut bytes {
            *direction = number(counters.next().ok_or(Error::Invalid)?)?;
            for _ in 0..7 {
                number(counters.next().ok_or(Error::Invalid)?)?;
            }
        }
        if counters.next().is_some() || links.insert(name.into(), bytes).is_some() {
            return Err(Error::Invalid);
        }
    }
    if links.is_empty() {
        return Err(Error::Invalid);
    }
    links.remove(b"lo".as_slice());
    Ok(links)
}

// Keep the indexes in the map's name order. Missing, invalid or duplicate
// answers make the aggregate interval incomparable, even if totals rose.
#[cfg(any(target_os = "linux", test))]
pub(super) fn indexes(
    links: &Interfaces,
    mut lookup: impl FnMut(&[u8]) -> Option<u32>,
) -> Option<Vec<std::num::NonZeroU32>> {
    let mut seen = std::collections::BTreeSet::new();
    links
        .keys()
        .map(|name| {
            let index = std::num::NonZeroU32::new(lookup(name)?)?;
            seen.insert(index).then_some(index)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforce_source_size_before_parsing_or_allocating_an_unbounded_file() {
        let mut source = b"cpu 1 2 3 4 5 6 7 8\n".to_vec();
        source.extend(std::iter::repeat_n(0u8, CPU_LIMIT * 2));
        let line = read_cpu(source.as_slice()).unwrap();
        assert_eq!(cpu(&line).unwrap(), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            read_cpu(&vec![b'0'; CPU_LIMIT + 1][..]),
            Err(Error::Oversize)
        );
        assert!(read_file(&b"xyz"[..], 3).is_ok());
        assert_eq!(read_file(&b"xyzx"[..], 3), Err(Error::Oversize));
    }
}
