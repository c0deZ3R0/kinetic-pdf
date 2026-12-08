//! Machine-wide revocation signal checked at actual queue/continuation start.
//!
//! PATH: src/mcp/broker/lease.rs
//! CONSUMED BY: broker owner, offline Settings and destination admissions
use serde::{Deserialize, Serialize};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, WAIT_TIMEOUT},
    System::Threading::{
        CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE,
    },
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct LeaseId([u8; 16]);
impl LeaseId {
    fn name(self) -> Vec<u16> {
        let nonce = u128::from_le_bytes(self.0);
        format!("Global\\KineticPDF-MCP-grant-{nonce:032x}")
            .encode_utf16()
            .chain(Some(0))
            .collect()
    }
    /// Only an owner creates a fresh, unpredictable event. Never recreate an expired lease.
    pub fn create() -> Result<(Self, Lease), String> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
        let id = Self(bytes);
        let name = id.name();
        // SAFETY: terminated UTF-16 name; default (non-inheritable, token default DACL)
        // handle. Manual-reset, initially nonsignalled. No code ever resets it.
        let h = unsafe { CreateEventW(ptr::null(), 1, 0, name.as_ptr()) };
        if h.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        // SAFETY: GetLastError has no arguments; CreateEvent returned an owned handle.
        let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        // SAFETY: non-null handle from the successful create/open, closed exactly once.
        let lease = Lease(unsafe { OwnedHandle::from_raw_handle(h) });
        if exists {
            return Err("Lease name collision; retry enable".into());
        }
        Ok((id, lease))
    }
    fn open(self, access: u32) -> io::Result<Lease> {
        let name = self.name();
        // SAFETY: name is terminated; non-inheritable handle is owned on success.
        let h = unsafe { OpenEventW(access, 0, name.as_ptr()) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: ownership transferred by successful OpenEventW.
        Ok(Lease(unsafe { OwnedHandle::from_raw_handle(h) }))
    }
    pub fn observer(self) -> Result<Lease, String> {
        self.open(SYNCHRONIZATION_SYNCHRONIZE).map_err(|e| e.to_string())
    }
    pub fn retire(self) -> Result<(), String> {
        match self.open(EVENT_MODIFY_STATE) {
            // No handles remain, and destinations can only open (not recreate) it.
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => Ok(()),
            Err(e) => Err(e.to_string()),
            Ok(event) => event.signal(),
        }
    }
}
pub(super) struct Lease(OwnedHandle);
impl Lease {
    pub fn active(&self) -> bool {
        // SAFETY: owned event stays alive; a zero timeout never blocks the UI thread.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }
    pub fn signal(&self) -> Result<(), String> {
        // SAFETY: live event handle. Access errors are not treated as revocation success.
        if unsafe { SetEvent(self.0.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(())
    }
}
