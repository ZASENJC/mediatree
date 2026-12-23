//! Darwin ACLs can grant rights beyond the mode bits. Reject grants that could
//! change the checked directory or its entries, including inheritable grants.
//! Denies cannot broaden access. Unknown permissions or ACL errors fail closed.
use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io;
use std::ptr::{self, NonNull};

mod filesec;
use filesec::FileSecurity;

// Darwin <sys/acl.h>. acl_t and acl_entry_t are opaque pointers. An entry is
// borrowed from its ACL. Both native allocations below use acl_free.
extern "C" {
    fn acl_free(acl: *mut c_void) -> c_int;
    fn acl_get_entry(acl: *mut c_void, which: c_int, entry: *mut *mut c_void) -> c_int;
    fn acl_get_tag_type(entry: *mut c_void, tag: *mut c_int) -> c_int;
    fn acl_get_permset_mask_np(entry: *mut c_void, mask: *mut u64) -> c_int;
    fn acl_get_qualifier(entry: *mut c_void) -> *mut c_void;
    fn mbr_uid_to_uuid(uid: u32, uuid: *mut u8) -> c_int;
}

// Darwin <sys/fcntl.h>: O_SEARCH is O_EXEC | O_DIRECTORY. The caller
// adds O_DIRECTORY and O_NOFOLLOW. A traversable ancestor need not be listable.
pub(super) const SEARCH_ONLY: rustix::fs::OFlags =
    rustix::fs::OFlags::from_bits_retain(0x4000_0000);

#[cfg(test)]
mod tests;

const ACL_FIRST_ENTRY: c_int = 0;
const ACL_NEXT_ENTRY: c_int = -1;
const ACL_EXTENDED_ALLOW: c_int = 1;
const ACL_EXTENDED_DENY: c_int = 2;
const LIST_AND_SEARCH: u64 = (1 << 1) | (1 << 3);
const READ_METADATA: u64 = (1 << 7) | (1 << 9) | (1 << 11);

struct AclAllocation(NonNull<c_void>);

impl Drop for AclAllocation {
    fn drop(&mut self) {
        // SAFETY: FILESEC_ACL retrieval and acl_get_qualifier transfer their allocated
        // result to the caller, who must free it using acl_free exactly once.
        #[allow(unsafe_code)]
        unsafe {
            acl_free(self.0.as_ptr())
        };
    }
}

pub(super) fn check(dir: &File, private: bool) -> io::Result<()> {
    check_with(dir, private, filesec::fstatx_np)
}

fn check_with(dir: &File, private: bool, read_stat: filesec::ReadStat) -> io::Result<()> {
    let snapshot = FileSecurity::read(dir, read_stat)?;
    let Some(acl) = snapshot.acl()? else {
        return Ok(());
    };
    let allowed = if private {
        READ_METADATA
    } else {
        READ_METADATA | LIST_AND_SEARCH
    };
    let mut which = ACL_FIRST_ENTRY;
    loop {
        let mut entry = ptr::null_mut();
        // SAFETY: acl owns a valid library ACL and entry is writable for one pointer.
        #[allow(unsafe_code)]
        if unsafe { acl_get_entry(acl.0.as_ptr(), which, &mut entry) } != 0 {
            let error = io::Error::last_os_error();
            // Darwin acl_get_entry(3) uses EINVAL for an out-of-range cursor.
            return if error.kind() == io::ErrorKind::InvalidInput {
                Ok(())
            } else {
                Err(error)
            };
        }
        let entry = NonNull::new(entry).ok_or_else(|| io::Error::other("null Darwin ACL entry"))?;
        check_entry(entry, allowed)?;
        which = ACL_NEXT_ENTRY;
    }
}

fn grants_only_to_service(entry: NonNull<c_void>) -> io::Result<bool> {
    let mut service_uuid = [0_u8; 16];
    let uid = rustix::process::geteuid().as_raw();
    // SAFETY: membership.h writes exactly one uuid_t (16 bytes). An extended
    // ACL qualifier is a separately allocated uuid_t, valid until acl_free.
    #[allow(unsafe_code)]
    unsafe {
        let status = mbr_uid_to_uuid(uid, service_uuid.as_mut_ptr());
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status));
        }
        let qualifier =
            NonNull::new(acl_get_qualifier(entry.as_ptr())).ok_or_else(io::Error::last_os_error)?;
        let qualifier = AclAllocation(qualifier);
        Ok(*qualifier.0.cast::<[u8; 16]>().as_ref() == service_uuid)
    }
}

fn check_entry(entry: NonNull<c_void>, allowed: u64) -> io::Result<()> {
    let mut tag = 0;
    let mut mask = 0;
    // SAFETY: the caller keeps the owning ACL alive for this whole inspection.
    // Each output pointer has the size and alignment declared in <sys/acl.h>.
    #[allow(unsafe_code)]
    unsafe {
        if acl_get_tag_type(entry.as_ptr(), &mut tag) != 0
            || acl_get_permset_mask_np(entry.as_ptr(), &mut mask) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    match tag {
        ACL_EXTENDED_DENY => Ok(()),
        ACL_EXTENDED_ALLOW if mask & !allowed == 0 || grants_only_to_service(entry)? => Ok(()),
        _ => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "socket directory ACL grants access beyond its permitted rights",
        )),
    }
}
