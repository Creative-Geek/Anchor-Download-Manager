//! Making a part file sparse on Windows (ADR-0097).
//!
//! Unix `ftruncate` already leaves holes, so `set_len(total)` costs nothing there. NTFS does
//! not: extending a normal file allocates every cluster up to the new length, and writing at a
//! high offset allocates everything before that offset. The part file is written at several
//! spread-out offsets from the first seconds, so without the sparse flag the whole declared
//! length is taken from the volume before the bytes arrive — which is what made the space
//! warning count the same file twice. `FSCTL_SET_SPARSE` makes the filesystem charge only the
//! ranges that are actually written.

use std::io;

/// Marks `file` sparse, best effort. A volume without sparse support (FAT, exFAT) keeps the
/// old all-at-once behaviour, and the preflight still reads the real allocated size and stays
/// honest.
#[cfg(windows)]
#[allow(unsafe_code)] // The one platform call that cannot be written safely (ADR-0097).
pub(crate) fn mark_sparse<F>(file: &F) -> io::Result<()>
where
    F: std::os::windows::io::AsRawHandle,
{
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;

    // SAFETY: `DeviceIoControl` with `FSCTL_SET_SPARSE` takes no input or output buffers; both
    // pointers are null and both lengths are zero, so the call only reads the handle. The
    // handle comes from `file`, stays open for the whole call, and is not retained.
    let ok = unsafe {
        let mut returned: u32 = 0;
        DeviceIoControl(
            file.as_raw_handle() as HANDLE,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// No-op on Unix: the length call already creates holes.
#[cfg(not(windows))]
pub(crate) fn mark_sparse<F>(_file: &F) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, SeekFrom, Write};

    use fs4::FileExt;

    use super::mark_sparse;

    /// I5-adjacent: the declared length must not cost the volume its clusters. This fails
    /// without the flag on NTFS (the extension allocates the whole 256 MiB).
    #[test]
    fn a_marked_file_is_charged_only_for_its_written_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("part.anchor");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .unwrap();
        mark_sparse(&file).unwrap();

        let total = 256u64 * 1024 * 1024;
        file.set_len(total).unwrap();
        file.seek(SeekFrom::Start(200 * 1024 * 1024)).unwrap();
        file.write_all(&[7u8; 4096]).unwrap();
        file.sync_all().unwrap();

        let allocated = file.allocated_size().unwrap();
        assert!(
            allocated < 32 * 1024 * 1024,
            "a sparse part file must not carry its declared {total} bytes: allocated {allocated}"
        );
    }
}
