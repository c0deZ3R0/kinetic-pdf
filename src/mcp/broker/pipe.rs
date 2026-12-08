//! Authenticated Windows pipe endpoints for broker election and routing.
//!
//! PATH: src/mcp/broker/pipe.rs
//! CONSUMED BY: broker coordinator; never accept an identity from wire data
use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::{FILE_ALL_ACCESS, SECURITY_IDENTIFICATION};

use std::{
    io, mem,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};
use windows_sys::Win32::{
    Foundation::HANDLE,
    Security::*,
    System::{Pipes::*, Threading::*},
};

const MEDIUM_INTEGRITY_RID: u32 = 0x2000;
fn trusted_token(level: u32, restricted: bool, container: bool) -> bool {
    level >= MEDIUM_INTEGRITY_RID && !restricted && !container
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn denied(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, reason)
}

/// Pointer-bearing token records need aligned storage; Windows sets their internal pointers.
fn info(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<usize>> {
    let mut n = 0;
    unsafe {
        GetTokenInformation(token, class, ptr::null_mut(), 0, &mut n);
    }
    if n == 0 || n > 65536 {
        return Err(io::Error::last_os_error());
    }
    let mut data = vec![0usize; (n as usize).div_ceil(mem::size_of::<usize>())];
    check(unsafe { GetTokenInformation(token, class, data.as_mut_ptr().cast(), n, &mut n) })?;
    Ok(data)
}

#[derive(PartialEq, Eq)]
struct Identity {
    user: Vec<u8>,
    session: u32,
    logon: (i32, u32),
}
fn identity(process: HANDLE) -> io::Result<Identity> {
    let mut token = ptr::null_mut();
    check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let t = token.as_raw_handle();
    let user = info(t, TokenUser)?;
    let stats = info(t, TokenStatistics)?;
    let level = info(t, TokenIntegrityLevel)?;
    // SAFETY: all casts correspond to the requested TOKEN_INFORMATION_CLASS; the
    // buffers remain alive while inspecting embedded pointers supplied by Windows.
    unsafe {
        let sid = (*(user.as_ptr().cast::<TOKEN_USER>())).User.Sid;
        let il = (*(level.as_ptr().cast::<TOKEN_MANDATORY_LABEL>())).Label.Sid;
        let count = *GetSidSubAuthorityCount(il);
        let level = if count == 0 { 0 } else { *GetSidSubAuthority(il, (count - 1).into()) };
        if !trusted_token(level, IsTokenRestricted(t) != 0, info(t, TokenIsAppContainer)?[0] != 0) {
            return Err(denied("Assistant IPC requires a non-sandboxed medium-integrity process"));
        }
        let logon = (*(stats.as_ptr().cast::<TOKEN_STATISTICS>())).AuthenticationId;
        Ok(Identity {
            user: std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize).to_vec(),
            session: info(t, TokenSessionId)?[0] as u32,
            logon: (logon.HighPart, logon.LowPart),
        })
    }
}

pub(super) struct Endpoint {
    pub name: String,
    me: Identity,
}
impl Endpoint {
    pub fn new(label: &str) -> io::Result<Self> {
        let me = identity(unsafe { GetCurrentProcess() })?;
        let mut hash = Sha256::new();
        hash.update(&me.user);
        hash.update(label.as_bytes());
        let key: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self { name: format!(r"\\.\pipe\KineticPDF-MCP-{key}"), me })
    }
    pub fn create(&self, first: bool) -> io::Result<NamedPipeServer> {
        // Protected object with one explicit ACE. The owner SID is the only user
        // who can open or create instances. The service rejects network opens.
        let mut sd: SECURITY_DESCRIPTOR = unsafe { mem::zeroed() };
        let mut acl = [0usize; 64];
        let acl_ptr = acl.as_mut_ptr().cast();
        unsafe {
            check(InitializeSecurityDescriptor((&mut sd as *mut SECURITY_DESCRIPTOR).cast(), 1))?;
            check(InitializeAcl(acl_ptr, mem::size_of_val(&acl) as u32, ACL_REVISION))?;
            check(AddAccessAllowedAce(
                acl_ptr,
                ACL_REVISION,
                FILE_ALL_ACCESS,
                self.me.user.as_ptr().cast_mut().cast(),
            ))?;
            check(SetSecurityDescriptorDacl((&mut sd as *mut SECURITY_DESCRIPTOR).cast(), 1, acl_ptr, 0))?;
            check(SetSecurityDescriptorControl(
                (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                SE_DACL_PROTECTED,
                SE_DACL_PROTECTED,
            ))?;
            let mut sa = SECURITY_ATTRIBUTES {
                nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                bInheritHandle: 0,
            };
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(&self.name, (&mut sa as *mut SECURITY_ATTRIBUTES).cast())
        }
    }
    fn verify(&self, pid: u32) -> io::Result<()> {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        let process = unsafe { OwnedHandle::from_raw_handle(h) };
        let peer = identity(process.as_raw_handle())?;
        if peer != self.me {
            return Err(denied("Assistant access is active under another account or logon session"));
        }
        Ok(())
    }
    pub fn connect(&self) -> io::Result<NamedPipeClient> {
        // SECURITY_IDENTIFICATION: the peer cannot impersonate us to access files.
        let c = ClientOptions::new().security_qos_flags(SECURITY_IDENTIFICATION).open(&self.name)?;
        let mut pid = 0;
        check(unsafe { GetNamedPipeServerProcessId(c.as_raw_handle(), &mut pid) })?;
        self.verify(pid)?;
        Ok(c)
    }
    pub fn verify_client(&self, server: &NamedPipeServer) -> io::Result<()> {
        let mut pid = 0;
        check(unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut pid) })?;
        self.verify(pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn token_policy_and_effective_pipe_acl() {
        assert!(trusted_token(0x2000, false, false));
        assert!(!trusted_token(0x1000, false, false));
        assert!(!trusted_token(0x2000, true, false));
        assert!(!trusted_token(0x2000, false, true));
        super::super::runtime().unwrap().block_on(async {
            let ep = Endpoint::new(&format!("TestOnly/{}", getrandom::u64().unwrap())).unwrap();
            let pipe = ep.create(true).unwrap();
            let mut bytes = [0usize; 128];
            let sd = bytes.as_mut_ptr().cast();
            let mut len = 0;
            let mut acl = ptr::null_mut();
            let mut present = 0;
            let mut defaulted = 0;
            let mut ace = ptr::null_mut();
            unsafe {
                check(GetKernelObjectSecurity(
                    pipe.as_raw_handle(),
                    DACL_SECURITY_INFORMATION,
                    sd,
                    mem::size_of_val(&bytes) as u32,
                    &mut len,
                ))
                .unwrap();
                check(GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut defaulted)).unwrap();
                assert!(present != 0 && !acl.is_null());
                assert_eq!((*acl).AceCount, 1);
                check(GetAce(acl, 0, &mut ace)).unwrap();
                let entry = &*ace.cast::<ACCESS_ALLOWED_ACE>();
                assert_eq!(entry.Header.AceType, 0); // ACCESS_ALLOWED_ACE_TYPE
                let sid = ptr::addr_of!(entry.SidStart).cast_mut().cast();
                assert_ne!(EqualSid(sid, ep.me.user.as_ptr().cast_mut().cast()), 0);
            }
        });
    }
}
