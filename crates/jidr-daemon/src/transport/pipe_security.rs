//! The daemon pipe's security descriptor (D54, ADR-0005): only the user who
//! runs the daemon may open it. A pipe's default DACL also gives Everyone
//! and the anonymous account read access.
//!
//! `unsafe` is allowed in this module only. tokio's one way to give a pipe a
//! security descriptor, `ServerOptions::create_with_security_attributes_raw`,
//! is `unsafe`, and so are the Win32 calls that build and read descriptors;
//! no maintained crate wraps them safely. Each block says what it relies on.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;
use std::ptr::null_mut;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// "Full access for `sid`, nothing for anyone else": a protected DACL (`P`)
/// so nothing is inherited from the parent namespace.
pub fn owner_only_sddl(sid: &str) -> String {
    format!("D:P(A;;GA;;;{sid})")
}

/// A security descriptor that admits only the current user.
pub struct OwnerOnly {
    /// Allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`,
    /// freed with `LocalFree` in `Drop`.
    descriptor: PSECURITY_DESCRIPTOR,
}

// SAFETY: the descriptor is memory this value alone owns; after it is built
// nothing writes to it, and Win32 only reads it while a pipe is created.
unsafe impl Send for OwnerOnly {}
// SAFETY: as above, shared access is read-only.
unsafe impl Sync for OwnerOnly {}

impl OwnerOnly {
    pub fn for_current_user() -> io::Result<Self> {
        let sddl = wide(&owner_only_sddl(&current_user_sid()?));
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `sddl` is a NUL-terminated UTF-16 string that outlives the
        // call; `descriptor` receives a LocalAlloc'd descriptor that `Drop`
        // frees.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { descriptor })
    }

    /// Creates an instance of the pipe `name` with this descriptor.
    pub fn create(&self, opts: &ServerOptions, name: &str) -> io::Result<NamedPipeServer> {
        let mut attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor,
            bInheritHandle: 0,
        };
        // SAFETY: `attrs` is a valid SECURITY_ATTRIBUTES whose descriptor
        // lives as long as `self`; tokio passes it to CreateNamedPipeW,
        // which only reads it during the call.
        unsafe { opts.create_with_security_attributes_raw(name, (&raw mut attrs).cast::<c_void>()) }
    }
}

impl Drop for OwnerOnly {
    fn drop(&mut self) {
        // SAFETY: `descriptor` came from LocalAlloc (through the SDDL
        // conversion) and is freed only here.
        unsafe {
            LocalFree(self.descriptor);
        }
    }
}

/// The current user's SID as a string (`S-1-5-21-…`).
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no
    // closing; `token` receives a real handle, closed by `Handle`'s Drop.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Handle(token);
    let mut len = 0u32;
    // SAFETY: a size query: a null buffer of length 0, `len` receives the size.
    unsafe { GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64s, so the TOKEN_USER (which holds pointers) is aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` has at least `len` writable bytes, aligned for TOKEN_USER.
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr().cast::<c_void>(),
            len,
            &mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: GetTokenInformation wrote a TOKEN_USER at the start of `buf`;
    // its SID points into `buf`, which is alive until the end of this fn.
    let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut text = null_mut();
    // SAFETY: `sid` is valid (above); `text` receives a LocalAlloc'd string.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `text` is a NUL-terminated UTF-16 string from the call above,
    // freed once here.
    unsafe { Ok(take_local_wide(text)) }
}

/// The DACL of a pipe instance as SDDL, e.g. `D:P(A;;FA;;;S-1-5-21-…)`.
pub fn dacl_of(pipe: &NamedPipeServer) -> io::Result<String> {
    use std::os::windows::io::AsRawHandle;
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the pipe handle is open for the duration of the call; only
    // `descriptor` is requested back (LocalAlloc'd, freed below).
    let err = unsafe {
        GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    if err != 0 {
        return Err(io::Error::from_raw_os_error(err as i32));
    }
    let mut text = null_mut();
    // SAFETY: `descriptor` is the valid descriptor from GetSecurityInfo;
    // `text` receives a LocalAlloc'd string.
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            null_mut(),
        )
    };
    let result = if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: `text` is a NUL-terminated UTF-16 string from the call
        // above, freed once here.
        Ok(unsafe { take_local_wide(text) })
    };
    // SAFETY: `descriptor` came from GetSecurityInfo (LocalAlloc) and is
    // freed once here.
    unsafe {
        LocalFree(descriptor);
    }
    result
}

/// Closes a Win32 handle on drop.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenProcessToken and is closed once.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copies a LocalAlloc'd, NUL-terminated UTF-16 string and frees it.
///
/// # Safety
/// `p` must be a NUL-terminated UTF-16 string allocated with LocalAlloc and
/// not used after this call.
unsafe fn take_local_wide(p: *mut u16) -> String {
    let mut len = 0;
    // SAFETY: the caller promises NUL termination, so every read up to and
    // including the NUL is in bounds.
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` u16s starting at `p` were just read.
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) });
    // SAFETY: the caller promises `p` came from LocalAlloc and isn't reused.
    unsafe {
        LocalFree(p.cast::<c_void>());
    }
    s
}
