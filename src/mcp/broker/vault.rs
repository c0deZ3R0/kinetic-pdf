//! Stable connection profile in the current user's machine-local credential vault.
//!
//! PATH: src/mcp/broker/vault.rs
//! CONSUMED BY: broker owner and offline Settings, under exclusive election
use std::{io, ptr, slice};
use windows_sys::Win32::{Foundation::ERROR_NOT_FOUND, Security::Credentials as cred};
use zeroize::{Zeroize, Zeroizing};

pub(super) const TARGET: &str = "KineticPDF/MCP/connection/v1";
const MAGIC: &[u8] = b"KPM1";

pub(super) struct Profile {
    pub port: u16,
    pub bearer: Option<Zeroizing<String>>,
}

impl Profile {
    pub fn empty(port: u16) -> Self {
        Self { port, bearer: None }
    }

    pub fn rotate(&mut self) -> Result<(), String> {
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(bytes.as_mut()).map_err(|e| e.to_string())?;
        self.bearer = Some(Zeroizing::new(bytes.iter().map(|v| format!("{v:02x}")).collect()));
        Ok(())
    }

    fn decode(blob: &[u8]) -> Result<Self, String> {
        let invalid = "Invalid Kinetic connection profile in Windows Credential Manager";
        let body = blob.strip_prefix(MAGIC).ok_or(invalid)?;
        let (port, token) = body.split_at_checked(2).ok_or(invalid)?;
        let port = u16::from_le_bytes([port[0], port[1]]);
        if port == 0 {
            return Err(invalid.into());
        }
        let bearer = if token.is_empty() {
            None
        } else {
            if token.len() != 64 || !token.iter().all(u8::is_ascii_hexdigit) {
                return Err(invalid.into());
            }
            Some(Zeroizing::new(String::from_utf8(token.to_vec()).map_err(|_| invalid)?))
        };
        Ok(Self { port, bearer })
    }
}

fn wide(target: &str) -> Vec<u16> {
    target.encode_utf16().chain(Some(0)).collect()
}
fn failure(e: io::Error) -> String {
    format!("Windows Credential Manager is unavailable: {e}. Assistant setup requires an accessible user vault.")
}

pub(super) fn load(target: &str) -> Result<Option<Profile>, String> {
    let mut raw = ptr::null_mut();
    // SAFETY: the target is terminated; on success Windows returns one owned allocation.
    if unsafe { cred::CredReadW(wide(target).as_ptr(), cred::CRED_TYPE_GENERIC, 0, &mut raw) } == 0 {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(ERROR_NOT_FOUND as i32) { Ok(None) } else { Err(failure(e)) };
    }
    unsafe {
        let record = &*raw;
        let result = if record.Persist == cred::CRED_PERSIST_LOCAL_MACHINE && !record.CredentialBlob.is_null() {
            let blob = slice::from_raw_parts_mut(record.CredentialBlob, record.CredentialBlobSize as usize);
            let result = Profile::decode(blob);
            blob.zeroize();
            result
        } else {
            Err("Unsupported assistant credential record".into())
        };
        cred::CredFree(raw.cast());
        result.map(Some)
    }
}

pub(super) fn store(target_name: &str, profile: &Profile) -> Result<(), String> {
    let target = wide(target_name);
    let mut blob = Zeroizing::new(Vec::with_capacity(70));
    blob.extend_from_slice(MAGIC);
    blob.extend_from_slice(&profile.port.to_le_bytes());
    if let Some(token) = &profile.bearer {
        blob.extend_from_slice(token.as_bytes());
    }
    let record = cred::CREDENTIALW {
        Type: cred::CRED_TYPE_GENERIC,
        TargetName: target.as_ptr().cast_mut(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: cred::CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: the buffers outlive the synchronous call, and no pointers are retained.
    if unsafe { cred::CredWriteW(&record, 0) } == 0 {
        return Err(failure(io::Error::last_os_error()));
    }
    if !load(target_name)?.is_some_and(|p| p.port == profile.port && p.bearer == profile.bearer) {
        return Err("Windows Credential Manager did not retain the connection profile; access not enabled".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_port_rotate_revoke_and_invalid_formats() {
        let _guard = super::super::tests::VAULT_FIXTURE.lock().unwrap_or_else(|p| p.into_inner());
        let name = format!("KineticPDF/TestOnly/{}-{}", std::process::id(), getrandom::u64().unwrap());
        assert!(load(&name).unwrap().is_none());
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                unsafe {
                    cred::CredDeleteW(wide(&self.0).as_ptr(), cred::CRED_TYPE_GENERIC, 0);
                }
            }
        }
        let _cleanup = Cleanup(name.clone());
        let mut p = Profile::empty(47931);
        p.rotate().unwrap();
        store(&name, &p).unwrap();
        let mut read = load(&name).unwrap().unwrap();
        assert!(p.bearer == read.bearer);
        read.rotate().unwrap();
        assert!(p.bearer != read.bearer);
        store(&name, &read).unwrap();
        assert!(load(&name).unwrap().unwrap().bearer == read.bearer);
        read.bearer = None;
        store(&name, &read).unwrap();
        let revoked = load(&name).unwrap().unwrap();
        assert_eq!(revoked.port, p.port);
        assert!(revoked.bearer.is_none());
        for bad in [b"".as_slice(), b"KPM1", b"KPM1\0\0", b"KPM1\x01\0short"] {
            assert!(Profile::decode(bad).is_err());
        }
    }
}
