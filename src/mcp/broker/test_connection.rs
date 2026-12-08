//! Isolated live-test profile shared by generated app instances, never a user profile.
//!
//! PATH: src/mcp/broker/test_connection.rs
//! CONSUMED BY: tests/control_live.rs and tests/mcp_broker.rs
use super::{vault, Client, Server};

#[doc(hidden)]
pub struct TestConnection(String);
impl TestConnection {
    pub fn new() -> Result<Self, String> {
        let name =
            format!("KineticPDF/TestOnly/{}-{}", std::process::id(), getrandom::u64().map_err(|e| e.to_string())?);
        if vault::load(&name)?.is_some() {
            return Err("Synthetic vault target already exists".into());
        }
        Ok(Self(name))
    }
    pub fn profile(&self) -> super::ConnectionProfile {
        super::ConnectionProfile(self.0.clone())
    }
    pub fn enable(&self, client: Client, instance: String) -> Result<Server, String> {
        Server::start_in(client, instance, self.0.clone())
    }
    pub fn manage(&self, action: super::Action) -> Result<(), String> {
        super::manage_in(&self.0, action)
    }
    pub fn bearer(&self) -> Result<zeroize::Zeroizing<String>, String> {
        vault::load(&self.0)?.and_then(|p| p.bearer).ok_or_else(|| "Synthetic credential unavailable".into())
    }
}
impl Drop for TestConnection {
    fn drop(&mut self) {
        use windows_sys::Win32::Security::Credentials::*;
        let name: Vec<u16> = self.0.encode_utf16().chain(Some(0)).collect();
        unsafe {
            CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0);
        }
    }
}
