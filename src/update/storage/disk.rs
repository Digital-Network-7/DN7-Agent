use super::*;
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    sync::{Arc, Weak},
};

const TEMP: &str = "release-tmp";
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
const RESERVE: u64 = 4 * 1024 * 1024;

pub(in crate::update) struct Disk {
    dir: Arc<File>,
    #[cfg(test)]
    pub(in crate::update) free: std::cell::Cell<Option<u64>>,
    #[cfg(test)]
    pub(in crate::update) stop: std::cell::Cell<Option<usize>>,
}

fn owned(file: &File, directory: bool) -> Result<()> {
    let m = file.metadata().map_err(|_| Error::Storage)?;
    if m.uid() != rustix::process::geteuid().as_raw()
        || if directory {
            !m.is_dir() || m.mode() & 0o7777 != 0o700
        } else {
            !m.is_file() || m.nlink() != 1 || m.mode() & 0o7777 != 0o600
        }
    {
        return Err(Error::Storage);
    }
    Ok(())
}

impl Disk {
    pub(super) fn open(path: &Path, empty: bool) -> Result<Self> {
        let dir: File = fs::open(path, READ | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| Error::Storage)?
            .into();
        owned(&dir, true)?;
        dir.try_lock().map_err(|_| Error::Busy)?;
        if empty {
            for entry in fs::Dir::read_from(&dir).map_err(|_| Error::Storage)? {
                let entry = entry.map_err(|_| Error::Storage)?;
                if !matches!(entry.file_name().to_bytes(), b"." | b"..") {
                    return Err(Error::Storage);
                }
            }
        }
        Ok(Self {
            dir: Arc::new(dir),
            #[cfg(test)]
            free: std::cell::Cell::new(None),
            #[cfg(test)]
            stop: std::cell::Cell::new(None),
        })
    }

    pub(super) fn ownership(&self) -> Weak<File> {
        Arc::downgrade(&self.dir)
    }

    pub(super) fn reserve(&self, bytes: usize) -> Result<()> {
        let stat = fs::fstatvfs(&self.dir).map_err(|_| Error::Space)?;
        let available = stat
            .f_bavail
            .checked_mul(stat.f_frsize)
            .ok_or(Error::Space)?;
        #[cfg(test)]
        let available = self.free.get().unwrap_or(available);
        if available < RESERVE.checked_add(bytes as u64).ok_or(Error::Space)? {
            return Err(Error::Space);
        }
        Ok(())
    }

    fn file(&self, name: &str) -> Result<Option<File>> {
        owned(&self.dir, true)?;
        match fs::openat(&self.dir, name, READ, Mode::empty()) {
            Ok(fd) => {
                let file: File = fd.into();
                owned(&file, false)?;
                Ok(Some(file))
            }
            Err(rustix::io::Errno::NOENT) => Ok(None),
            Err(_) => Err(Error::Storage),
        }
    }

    pub(super) fn read(&self, name: &str, limit: usize) -> Result<Vec<u8>> {
        let file = self.file(name)?.ok_or(Error::Storage)?;
        let len = file.metadata().map_err(|_| Error::Storage)?.len();
        if !(1..=limit as u64).contains(&len) {
            return Err(Error::Storage);
        }
        read_bytes(file, len as usize)
    }

    #[cfg(test)]
    fn boundary(&self) -> Result<()> {
        if let Some(left) = self.stop.get() {
            if left <= 1 {
                self.stop.set(None);
                return Err(Error::Storage);
            }
            self.stop.set(Some(left - 1));
        }
        Ok(())
    }

    pub(super) fn replace(&self, name: &str, bytes: &[u8]) -> Result<()> {
        self.file(name)?;
        if self.file(TEMP)?.is_some() {
            fs::unlinkat(&self.dir, TEMP, AtFlags::empty()).map_err(|_| Error::Storage)?;
        }
        let mut file: File = fs::openat(
            &self.dir,
            TEMP,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|_| Error::Storage)?
        .into();
        owned(&file, false)?;
        #[cfg(test)]
        self.boundary()?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| Error::Storage)?;
        #[cfg(test)]
        self.boundary()?;
        self.rename(TEMP, name)
    }

    pub(super) fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.file(from)?.ok_or(Error::Storage)?;
        self.file(to)?;
        fs::renameat(&self.dir, from, &self.dir, to).map_err(|_| Error::Storage)?;
        #[cfg(test)]
        self.boundary()?;
        self.dir.sync_all().map_err(|_| Error::Storage)?;
        #[cfg(test)]
        self.boundary()?;
        Ok(())
    }
}

fn read_bytes(mut file: impl Read, len: usize) -> Result<Vec<u8>> {
    // A read must never implicitly grow a large buffer on a changing file.
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).map_err(|_| Error::Memory)?;
    bytes.resize(len, 0);
    file.read_exact(&mut bytes).map_err(|_| Error::Storage)?;
    if file.read(&mut [0]).map_err(|_| Error::Storage)? != 0 {
        return Err(Error::Storage);
    }
    Ok(bytes)
}

#[cfg(test)]
#[test]
fn bounded_reads_reject_failed_allocations_and_growing_or_shrinking_files() {
    let data = &b"abc"[..];
    assert_eq!(read_bytes(data, usize::MAX), Err(Error::Memory));
    assert_eq!(read_bytes(data, 2), Err(Error::Storage));
    assert_eq!(read_bytes(data, 4), Err(Error::Storage));
    assert_eq!(read_bytes(data, 3).unwrap(), data);
}
