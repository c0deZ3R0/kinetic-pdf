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
    (MEDIUM_INTEGRITY_RID..0x3000).contains(&level) && !restricted && !container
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
fn info(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<u64>> {
    let mut n = 0;
    // SAFETY: this documented size probe writes only the required length.
    unsafe {
        GetTokenInformation(token, class, ptr::null_mut(), 0, &mut n);
    }
    if n == 0 || n > 65536 {
        return Err(io::Error::last_os_error());
    }
    // Word storage aligns TOKEN_STATISTICS (including LARGE_INTEGER) on Windows x86/x64/arm64.
    let mut data = vec![0u64; (n as usize).div_ceil(mem::size_of::<u64>())];
    // SAFETY: data has at least n writable bytes; Windows checks the supplied size.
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
    // SAFETY: live process handle and writable output; successful call transfers one token handle.
    check(unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) })?;
    // SAFETY: owned token returned above is closed exactly once.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    token_identity(token.as_raw_handle())
}
fn token_identity(t: HANDLE) -> io::Result<Identity> {
    let user = info(t, TokenUser)?;
    let stats = info(t, TokenStatistics)?;
    let level = info(t, TokenIntegrityLevel)?;
    // SAFETY: all casts correspond to the requested TOKEN_INFORMATION_CLASS; the
    // buffers remain alive while inspecting embedded pointers supplied by Windows.
    unsafe {
        let sid = (*(user.as_ptr().cast::<TOKEN_USER>())).User.Sid;
        let il = (*(level.as_ptr().cast::<TOKEN_MANDATORY_LABEL>())).Label.Sid;
        let count = *GetSidSubAuthorityCount(il);
        let level = if count == 0 {
            0
        } else {
            *GetSidSubAuthority(il, (count - 1).into())
        };
        let restrictions = info(t, TokenRestrictedSids)?;
        let container = info(t, TokenAppContainerSid)?;
        let sandboxed = !(*(container.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()))
            .TokenAppContainer
            .is_null();
        if info(t, TokenElevation)?[0] != 0
            || !trusted_token(
                level,
                (*(restrictions.as_ptr().cast::<TOKEN_GROUPS>())).GroupCount != 0,
                sandboxed,
            )
        {
            return Err(denied(
                "Assistant IPC requires a non-sandboxed medium-integrity process",
            ));
        }
        let logon = (*(stats.as_ptr().cast::<TOKEN_STATISTICS>())).AuthenticationId;
        Ok(Identity {
            user: std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize).to_vec(),
            session: info(t, TokenSessionId)?[0] as u32,
            logon: (logon.HighPart, logon.LowPart),
        })
    }
}

pub(super) struct Peer {
    _process: OwnedHandle,
    identity: Identity,
}
impl Peer {
    /// Check the effective token of the last bytes read. No await, application code,
    /// or return while impersonating. Never continue a worker thread on revert failure.
    pub fn check_writer(&self, pipe: &NamedPipeServer) -> io::Result<()> {
        // SAFETY: live connected server handle; caller just finished reading one frame.
        check(unsafe { ImpersonateNamedPipeClient(pipe.as_raw_handle()) })?;
        let mut raw = ptr::null_mut();
        // SAFETY: current-thread pseudo-handle, query only, writable token output.
        let opened = check(unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut raw) });
        // SAFETY: same synchronous thread that successfully impersonated above.
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
        opened?;
        // SAFETY: OpenThreadToken succeeded and transferred the handle.
        let t = unsafe { OwnedHandle::from_raw_handle(raw) };
        if token_identity(t.as_raw_handle())? != self.identity {
            return Err(denied(
                "Effective pipe writer identity does not match the approved logon",
            ));
        }
        Ok(())
    }
}
pub(super) struct Endpoint {
    pub name: String,
    me: Identity,
}
impl Endpoint {
    pub fn new(label: &str) -> io::Result<Self> {
        // SAFETY: borrowed current-process pseudo-handle, never closed.
        let me = identity(unsafe { GetCurrentProcess() })?;
        let mut hash = Sha256::new();
        hash.update(&me.user);
        hash.update(label.as_bytes());
        let key: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self {
            name: format!(r"\\.\pipe\KineticPDF-MCP-{key}"),
            me,
        })
    }
    pub fn create(&self, first: bool) -> io::Result<NamedPipeServer> {
        // Protected object with one explicit ACE. The owner SID is the only user
        // who can open or create instances. The service rejects network opens.
        // SAFETY: initialized below before any descriptor fields are consumed.
        let mut sd: SECURITY_DESCRIPTOR = unsafe { mem::zeroed() };
        let mut acl = [0usize; 64];
        let acl_ptr = acl.as_mut_ptr().cast();
        // SAFETY: aligned descriptor/ACL storage and owned SID outlive all calls.
        // CreateNamedPipe copies the descriptor; no pointers escape creation.
        unsafe {
            check(InitializeSecurityDescriptor(
                (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                1,
            ))?;
            check(InitializeAcl(acl_ptr, mem::size_of_val(&acl) as u32, ACL_REVISION))?;
            check(AddAccessAllowedAce(
                acl_ptr,
                ACL_REVISION,
                FILE_ALL_ACCESS,
                self.me.user.as_ptr().cast_mut().cast(),
            ))?;
            check(SetSecurityDescriptorDacl(
                (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
                1,
                acl_ptr,
                0,
            ))?;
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
    fn verify(&self, pid: u32) -> io::Result<Peer> {
        // SAFETY: Win32 validates this kernel-reported PID; no memory access requested.
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: non-null owning handle pinned for the connection lifetime.
        let process = unsafe { OwnedHandle::from_raw_handle(h) };
        let peer = identity(process.as_raw_handle())?;
        if peer != self.me {
            return Err(denied(
                "Assistant access is active under another account or logon session",
            ));
        }
        Ok(Peer {
            _process: process,
            identity: peer,
        })
    }
    pub fn connect(&self) -> io::Result<(NamedPipeClient, Peer)> {
        // SECURITY_IDENTIFICATION: the peer cannot impersonate us to access files.
        let c = ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&self.name)?;
        let mut pid = 0;
        // SAFETY: just-opened client pipe, writable PID. No data sent yet.
        check(unsafe { GetNamedPipeServerProcessId(c.as_raw_handle(), &mut pid) })?;
        Ok((c, self.verify(pid)?))
    }
    pub fn verify_client(&self, server: &NamedPipeServer) -> io::Result<Peer> {
        let mut pid = 0;
        // SAFETY: live connected server pipe, writable PID.
        check(unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut pid) })?;
        self.verify(pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_restricted_effective_writer_is_not_its_trusted_primary_token() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        super::super::runtime().unwrap().block_on(async {
            let ep = Endpoint::new(&format!("TestOnly/restricted/{}", getrandom::u64().unwrap())).unwrap();
            let mut server = ep.create(true).unwrap();
            // SAFETY: all handles are owned once on success; restrict the disposable
            // token with our own SID, then create a pipe client *as that token*.
            // No await, assertion or call into application code while impersonating.
            let client = unsafe {
                let mut raw = ptr::null_mut();
                check(OpenProcessToken(
                    GetCurrentProcess(),
                    TOKEN_DUPLICATE | TOKEN_QUERY,
                    &mut raw,
                ))
                .unwrap();
                let primary = OwnedHandle::from_raw_handle(raw);
                let restricting = SID_AND_ATTRIBUTES {
                    Sid: ep.me.user.as_ptr().cast_mut().cast(),
                    Attributes: 0,
                };
                check(CreateRestrictedToken(
                    primary.as_raw_handle(),
                    0,
                    0,
                    ptr::null(),
                    0,
                    ptr::null(),
                    1,
                    &restricting,
                    &mut raw,
                ))
                .unwrap();
                let restricted = OwnedHandle::from_raw_handle(raw);
                assert!(token_identity(restricted.as_raw_handle()).is_err());
                check(ImpersonateLoggedOnUser(restricted.as_raw_handle())).unwrap();
                let client = ClientOptions::new()
                    .security_qos_flags(SECURITY_IDENTIFICATION)
                    .open(&ep.name);
                if RevertToSelf() == 0 {
                    std::process::abort();
                }
                client
            };
            let mut client = client.unwrap();
            server.connect().await.unwrap();
            let peer = ep.verify_client(&server).unwrap();
            client.write_u8(7).await.unwrap();
            assert_eq!(server.read_u8().await.unwrap(), 7);
            assert!(
                peer.check_writer(&server).is_err(),
                "same process primary must not authorize a restricted effective token"
            );
        });
    }
    #[test]
    fn token_policy_and_effective_pipe_acl() {
        assert!(trusted_token(0x2000, false, false));
        assert!(!trusted_token(0x3000, false, false));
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
            // SAFETY: live pipe; properly aligned descriptor buffer and out-parameters
            // remain alive until after the DACL, single ACE and SID have been checked.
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
