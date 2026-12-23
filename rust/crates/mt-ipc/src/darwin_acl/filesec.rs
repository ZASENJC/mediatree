//! Read one Darwin file-security snapshot. Only a successful read can establish
//! that FILESEC_ACL is absent. Errors from the filesystem (including ENOENT)
//! and errors inspecting the snapshot are propagated separately.
use super::AclAllocation;
use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::AsRawFd;
use std::ptr::{self, NonNull};

const FILESEC_ACL: c_int = 5; // <sys/fcntl.h>, filesec_property_t

extern "C" {
    fn filesec_init() -> *mut c_void;
    fn filesec_free(filesec: *mut c_void);
    // <sys/stat.h>: use the same struct stat ABI and symbol variant as fstat.
    #[cfg_attr(
        all(target_os = "macos", any(target_arch = "x86", target_arch = "x86_64")),
        link_name = "fstatx_np$INODE64"
    )]
    pub(super) fn fstatx_np(fd: c_int, stat: *mut rustix::fs::Stat, filesec: *mut c_void) -> c_int;
    fn filesec_query_property(filesec: *mut c_void, property: c_int, present: *mut c_int) -> c_int;
    fn filesec_get_property(filesec: *mut c_void, property: c_int, value: *mut c_void) -> c_int;
}

pub(super) type ReadStat = unsafe extern "C" fn(c_int, *mut rustix::fs::Stat, *mut c_void) -> c_int;

pub(super) struct FileSecurity(NonNull<c_void>);

impl Drop for FileSecurity {
    fn drop(&mut self) {
        // SAFETY: filesec_init allocated this unique handle; filesec_free releases it once.
        #[allow(unsafe_code)]
        unsafe {
            filesec_free(self.0.as_ptr())
        }
    }
}

impl FileSecurity {
    pub(super) fn read(dir: &File, read_stat: ReadStat) -> io::Result<Self> {
        let mut stat = MaybeUninit::<rustix::fs::Stat>::uninit();
        // SAFETY: the live fd and filesec handle cover the call. rustix's Darwin
        // Stat is libc::stat. The out buffer has its exact size and alignment;
        // nothing in the caller reads it, including on error.
        #[allow(unsafe_code)]
        unsafe {
            let file_sec = Self(NonNull::new(filesec_init()).ok_or_else(io::Error::last_os_error)?);
            if read_stat(dir.as_raw_fd(), stat.as_mut_ptr(), file_sec.0.as_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(file_sec)
        }
    }

    pub(super) fn acl(&self) -> io::Result<Option<AclAllocation>> {
        let mut present = 0;
        let mut acl: *mut c_void = ptr::null_mut();
        // SAFETY: both queries use the same live snapshot. The presence out-arg
        // is int; the FILESEC_ACL value out-arg is acl_t*. On success the caller
        // owns the returned ACL independently of the snapshot.
        #[allow(unsafe_code)]
        unsafe {
            if filesec_query_property(self.0.as_ptr(), FILESEC_ACL, &mut present) != 0 {
                return Err(io::Error::last_os_error());
            }
            if present == 0 {
                return Ok(None);
            }
            if filesec_get_property(self.0.as_ptr(), FILESEC_ACL, (&raw mut acl).cast()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        let acl = NonNull::new(acl)
            .ok_or_else(|| io::Error::other("missing ACL in Darwin file security snapshot"))?;
        Ok(Some(AclAllocation(acl)))
    }
}
