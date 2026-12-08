//! Non-Windows builds cannot opt in without the Windows user/session security boundary.
//!
//! PATH: src/mcp/broker/unsupported.rs
//! CONSUMED BY: Assistant Settings when compiled on a non-Windows platform
const REASON: &str = "Assistant access requires Windows named pipes and Windows Credential Manager";
pub struct Server(std::convert::Infallible);
impl Server {
    pub fn url(&self) -> &str {
        match self.0 {}
    }
    pub fn status(&self) -> String {
        match self.0 {}
    }
    pub(crate) fn reachable(&self) -> bool {
        match self.0 {}
    }
    pub(crate) fn finished(&self) -> bool {
        match self.0 {}
    }
    pub(crate) fn generation(&self) -> u64 {
        match self.0 {}
    }
    pub fn running(&self) -> bool {
        match self.0 {}
    }
}
#[derive(Clone, Copy)]
pub enum CredentialAction {
    Rotate,
    Revoke,
    EveryWindow,
    ThisWindowOnly,
}
#[derive(Default, Clone)]
pub struct ConnectionProfile;
impl ConnectionProfile {
    pub(crate) fn access(&self) -> Result<Option<(bool, bool, u64)>, String> {
        Err(REASON.into())
    }
    pub(crate) fn follow(&self, _: crate::control::Client, _: String, _: u64) -> Result<Server, String> {
        Err(REASON.into())
    }
    pub fn status(&self) -> Result<Option<(String, bool)>, String> {
        Err(REASON.into())
    }
    pub fn enable(&self, _: crate::control::Client, _: String) -> Result<Server, String> {
        Err(REASON.into())
    }
    pub fn manage(&self, _: CredentialAction) -> Result<(), String> {
        Err(REASON.into())
    }
    pub fn info(&self) -> Result<Option<(String, Option<zeroize::Zeroizing<String>>)>, String> {
        Err(REASON.into())
    }
}
