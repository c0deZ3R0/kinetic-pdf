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
        let mut hex = Zeroizing::new(String::with_capacity(64));
        for &byte in bytes.iter() {
            use std::fmt::Write;
            write!(&mut *hex, "{byte:02x}").expect("writing to String");
        }
        self.bearer = Some(hex);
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
    load_with(target, Profile::decode)
}
fn load_with<T>(target: &str, decode: impl FnOnce(&[u8]) -> Result<T, String>) -> Result<Option<T>, String> {
    let mut raw = ptr::null_mut();
    // SAFETY: the target is terminated; on success Windows returns one owned allocation.
    if unsafe { cred::CredReadW(wide(target).as_ptr(), cred::CRED_TYPE_GENERIC, 0, &mut raw) } == 0 {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
            Ok(None)
        } else {
            Err(failure(e))
        };
    }
    // SAFETY: CredReadW succeeded and owns the record and its bounded blob until CredFree below.
    unsafe {
        let record = &*raw;
        let result = if record.Persist == cred::CRED_PERSIST_LOCAL_MACHINE && !record.CredentialBlob.is_null() {
            let blob = slice::from_raw_parts_mut(record.CredentialBlob, record.CredentialBlobSize as usize);
            let result = decode(blob);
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
    let mut blob = Zeroizing::new(Vec::with_capacity(70));
    blob.extend_from_slice(MAGIC);
    blob.extend_from_slice(&profile.port.to_le_bytes());
    if let Some(token) = &profile.bearer {
        blob.extend_from_slice(token.as_bytes());
    }
    store_blob(target_name, &mut blob)?;
    if !load(target_name)?.is_some_and(|p| p.port == profile.port && p.bearer == profile.bearer) {
        return Err("Windows Credential Manager did not retain the connection profile; access not enabled".into());
    }
    Ok(())
}
fn store_blob(target_name: &str, blob: &mut [u8]) -> Result<(), String> {
    let target = wide(target_name);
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
    Ok(())
}

/// Separate, non-secret write-ahead record. Only Ready permits bearer admission.
/// Recovery retains the old lease name until its irreversible signal succeeded.
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum Mode {
    Ready,
    Revoked,
    Recovery,
}
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Status {
    // Missing in profiles written before standing consent existed: always off.
    #[serde(default)]
    pub consent: Consent,
    #[serde(default)]
    pub serving_term: Option<u64>,
    pub port: u16,
    pub mode: Mode,
    pub lease: Option<super::lease::LeaseId>,
}
/// A local window's consent cannot cross a global withdrawal, even after takeover.
#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Consent {
    pub every: bool,
    pub generation: u64,
}
impl Consent {
    /// Manual consent needs the same withdrawal generation; a standing launch
    /// additionally needs the durable opt-in to still exist at actual admission.
    pub fn permits(self, request: Self) -> bool {
        self.generation == request.generation && (!request.every || self.every)
    }
    pub fn withdrawn(self) -> Result<Self, String> {
        Ok(Self {
            every: false,
            generation: self.generation.checked_add(1).ok_or("Consent generation exhausted")?,
        })
    }
}
impl Status {
    pub fn load(target: &str) -> Result<Option<Self>, String> {
        load_with(&format!("{target}/status"), |blob| {
            serde_json::from_slice(blob).map_err(|_| "Invalid connection status; access is closed".into())
        })
    }
    pub fn store(self, target: &str) -> Result<(), String> {
        store_blob(
            &format!("{target}/status"),
            &mut serde_json::to_vec(&self).map_err(|e| e.to_string())?,
        )?;
        if Self::load(target)? != Some(self) {
            return Err("Windows did not retain broker status; access is closed".into());
        }
        Ok(())
    }
    pub fn close(self, target: &str) -> Result<(), String> {
        let journal = Self {
            mode: Mode::Recovery,
            ..self
        }
        .store(target);
        let signal = self.lease.map_or(Ok(()), |id| id.retire());
        if let Err(error) = journal {
            // Independent fail-closed fallback if the public record cannot be written.
            // Never acknowledge a change that neither durable record could retain.
            store(target, &Profile::empty(self.port)).map_err(|other| {
                format!("No durable change confirmed: {error}; {other}. Disable all windows before retrying")
            })?;
            return Err(error);
        }
        signal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_status_is_independent_of_secret_record_access() {
        let profile = super::super::TestConnection::new().unwrap();
        let connection = profile.profile();
        let target = &connection.0;
        Status {
            consent: Default::default(),
            serving_term: None,
            port: 47891,
            mode: Mode::Ready,
            lease: None,
        }
        .store(target)
        .unwrap();
        store_blob(target, &mut [1, 2, 3]).unwrap(); // malformed secret cannot be decoded
        assert_eq!(
            connection.status().unwrap(),
            Some(("http://127.0.0.1:47891/mcp".into(), true))
        );
        assert!(connection.info().is_err());
    }
    #[test]
    fn missing_consent_defaults_off_and_unreadable_status_refuses_automatic_registration() {
        let old: Status = serde_json::from_str(r#"{"port":47892,"mode":"Ready","lease":null}"#).unwrap();
        assert!(!old.consent.every && old.consent.generation == 0);
        let fixture = super::super::TestConnection::new().unwrap();
        let profile = fixture.profile();
        profile.manage(super::super::Action::EveryWindow).unwrap();
        let (_, _, generation) = profile.access().unwrap().unwrap();
        // Corrupt only the independently named synthetic public status record.
        store_blob(&format!("{}/status", profile.0), &mut [0xff]).unwrap();
        assert!(profile.access().unwrap_err().contains("access is closed"));
        let (client, _) = crate::control::channel(|| {});
        assert!(profile.follow(client, "unavailable-vault".into(), generation).is_err());
    }
    #[test]
    fn stable_port_rotate_revoke_and_invalid_formats() {
        let _guard = super::super::tests::VAULT_FIXTURE
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let name = format!(
            "KineticPDF/TestOnly/{}-{}",
            std::process::id(),
            getrandom::u64().unwrap()
        );
        assert!(load(&name).unwrap().is_none());
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let key = wide(&self.0);
                // SAFETY: exact fixture-owned target is NUL-terminated for this call.
                if unsafe { cred::CredDeleteW(key.as_ptr(), cred::CRED_TYPE_GENERIC, 0) } == 0
                    && io::Error::last_os_error().raw_os_error() != Some(1168)
                {
                    eprintln!("Failed to remove isolated vault fixture");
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
