//! Isolated live-test profile shared by generated app instances, never a user profile.
//!
//! PATH: src/mcp/broker/test_connection.rs
//! CONSUMED BY: tests/control_live.rs and tests/mcp_broker.rs
use super::{vault, Client, Server};

#[doc(hidden)]
pub struct TestConnection {
    target: String,
    // Unit tests share a process and profile environment. Serialize unrelated
    // vault fixtures, not the windows or management calls within a fixture.
    #[cfg(test)]
    _fixture: std::sync::MutexGuard<'static, ()>,
}
impl TestConnection {
    pub fn new() -> Result<Self, String> {
        #[cfg(test)]
        let guard = super::tests::VAULT_FIXTURE.lock().unwrap_or_else(|p| p.into_inner());
        let name = format!(
            "KineticPDF/TestOnly/{}-{}",
            std::process::id(),
            getrandom::u64().map_err(|e| e.to_string())?
        );
        if vault::load(&name)?.is_some() || vault::Status::load(&name)?.is_some() {
            return Err("Synthetic vault target already exists".into());
        }
        Ok(Self {
            target: name,
            #[cfg(test)]
            _fixture: guard,
        })
    }
    pub fn profile(&self) -> super::ConnectionProfile {
        super::ConnectionProfile(self.target.clone())
    }
    pub fn enable(&self, client: Client, instance: String) -> Result<Server, String> {
        Server::start_in(client, instance, self.target.clone())
    }
    pub fn manage(&self, action: super::Action) -> Result<(), String> {
        super::manage_in(&self.target, action)
    }
    pub fn bearer(&self) -> Result<zeroize::Zeroizing<String>, String> {
        vault::load(&self.target)?
            .and_then(|p| p.bearer)
            .ok_or_else(|| "Synthetic credential unavailable".into())
    }
}
impl Drop for TestConnection {
    fn drop(&mut self) {
        use windows_sys::Win32::Security::Credentials::*;
        for target in [self.target.clone(), format!("{}/status", self.target)] {
            let name: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
            // SAFETY: NUL-terminated unique synthetic target; delete precisely this record.
            if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0
                && std::io::Error::last_os_error().raw_os_error() != Some(1168)
            {
                eprintln!("Failed to delete synthetic broker test credential");
            }
        }
    }
}
