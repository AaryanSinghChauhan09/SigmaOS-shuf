//! Isolated libc FFI for SigmaOS-shuf.
//!
//! The only module in this crate containing `unsafe`. It mirrors the OS
//! primitives the reference `shuf` relies on: `getrandom(2)` for ISAAC
//! seeding, `fstat`/`lseek` for the stdin size hint used by
//! reservoir-sampling, and `signal(SIGPIPE, SIG_DFL)` so writes to a
//! closed pipe kill the process like the C original.

#![allow(unsafe_code)]
#![allow(missing_docs)]

use std::io;

/// get_nonce(): fill `buf` from getrandom(2), retrying on EINTR.
/// Returns Err(errno) on failure, matching C's get_nonce().
pub fn getrandom(buf: &mut [u8]) -> io::Result<()> {
    let mut done = 0usize;
    while done < buf.len() {
        let n = unsafe {
            libc::syscall(
                libc::SYS_getrandom,
                buf.as_mut_ptr().add(done),
                buf.len() - done,
                0 as libc::c_uint,
            )
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            // getrandom never returns 0 for len>0; treat as EIO
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        done += n as usize;
    }
    Ok(())
}

/// input_size() support: fstat(2) + lseek(2, SEEK_CUR) on an fd.
/// Returns (st_mode, st_size, current_offset) or Err.
pub fn fd_stat_offset(fd: i32) -> io::Result<(u32, i64, i64)> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::fstat(fd, &mut st) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let off = unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) };
    if off < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((st.st_mode, st.st_size, off))
}

/// usable_st_size(): st_size is meaningful for regular files, symlinks,
/// and SysV shared memory / POSIX shm objects.
pub fn usable_st_size(mode: u32) -> bool {
    let fmt = mode & libc::S_IFMT;
    fmt == libc::S_IFREG || fmt == libc::S_IFLNK
}

/// Restore SIGPIPE to SIG_DFL (Rust's runtime ignores it; the C
/// shuf dies of SIGPIPE like any normal Unix tool).
pub fn reset_sigpipe() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}
