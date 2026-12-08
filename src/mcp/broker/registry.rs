//! Admission and selection for one broker term. A grant is never reused.
//!
//! PATH: src/mcp/broker/registry.rs
//! CONSUMED BY: broker IPC and HTTP dispatch (under one short-lived lock)
use crate::control::{Error, ErrorCode};
use std::collections::BTreeMap;

pub(super) const MAX_WINDOWS: usize = 64;
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(super) struct Grant {
    pub term: u64,
    pub number: u64,
}

pub(super) struct Registry<R> {
    term: u64,
    next: u64,
    epoch: u64,
    open: bool,
    rows: BTreeMap<String, (Grant, R)>,
    pending: BTreeMap<String, (Grant,R)>,
    membership:u64,
}

impl<R> Registry<R> {
    pub fn new(term: u64) -> Self {
        Self { term, next: 0, epoch: 1, open: true, rows: BTreeMap::new(),pending:BTreeMap::new(),membership:0 }
    }
    pub fn register(&mut self, id: String, route: R) -> Result<Grant, Error> {
        let grant = self.reserve(id.clone(),route)?;
        self.activate(&id,grant,self.epoch)?;
        Ok(grant)
    }
    pub fn reserve(&mut self,id:String,route:R)->Result<Grant,Error>{
        if id.is_empty() || id.len() > 128 || self.rows.contains_key(&id) || self.pending.contains_key(&id) {
            return Err(Error::new(ErrorCode::InvalidParameters, "Invalid or duplicate window ID; reconnect"));
        }
        if !self.open || self.rows.len()+self.pending.len() >= MAX_WINDOWS {
            return Err(Error::new(ErrorCode::Busy, "Broker unavailable or window limit reached; retry later"));
        }
        self.next += 1;
        let grant = Grant { term: self.term, number: self.next };
        self.pending.insert(id, (grant, route));
        Ok(grant)
    }
    pub fn activate(&mut self,id:&str,grant:Grant,epoch:u64)->Result<(),Error>{
        if self.epoch()!=Some(epoch) || !self.pending.get(id).is_some_and(|r|r.0==grant){
            return Err(Error::new(ErrorCode::Cancelled,"Consent changed during registration; reconnect"));
        }
        self.rows.insert(id.to_owned(),self.pending.remove(id).unwrap());
        self.membership+=1;
        Ok(())
    }
    pub fn membership(&self)->u64 { self.membership }
    pub fn remove(&mut self, id: &str, grant: Grant) {
        if self.rows.get(id).is_some_and(|r| r.0 == grant) {
            self.rows.remove(id);
            self.membership+=1;
        }
        if self.pending.get(id).is_some_and(|r|r.0==grant){
            self.pending.remove(id);
        }
    }
    pub fn epoch(&self) -> Option<u64> {
        self.open.then_some(self.epoch)
    }
    pub fn invalidate(&mut self) {
        self.pending.clear();
        self.open = false;
        self.epoch += 1;
    }
    pub fn resume(&mut self) {
        self.open = true;
    }
    pub fn ids(&self) -> Vec<String> {
        self.rows.keys().cloned().collect()
    }
    pub fn select(&self, epoch: u64, id: Option<&str>, target: Option<&str>) -> Result<(&str, Grant, &R), Error> {
        if self.epoch() != Some(epoch) {
            return Err(Error::new(ErrorCode::Cancelled, "Credential changed; reconnect"));
        }
        let (key, (grant, route)) = match id {
            Some(id) => self
                .rows
                .get_key_value(id)
                .ok_or_else(|| Error::new(ErrorCode::NotFound, "Window not enabled; list windows again"))?,
            None if self.rows.is_empty() => {
                return Err(Error::new(ErrorCode::Unavailable, "Enable assistant access in a Kinetic window"))
            }
            None if self.rows.len() == 1 => self.rows.first_key_value().unwrap(),
            None => {
                return Err(Error::new(
                    ErrorCode::InvalidParameters,
                    format!("Choose window_id from {}", self.ids().join(", ")),
                ))
            }
        };
        if target.is_some_and(|t| t != key) {
            return Err(Error::new(ErrorCode::StaleDocument, "Target belongs to another window; inspect this window"));
        }
        Ok((key, *grant, route))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_checks_membership_epoch_and_target_without_guessing() {
        let mut r = Registry::new(17);
        assert_eq!(r.select(1, None, None).unwrap_err().code, ErrorCode::Unavailable);
        let a = r.register("a".into(), 1).unwrap();
        assert_eq!(r.select(1, None, None).unwrap().1, a);
        assert!(r.register("a".into(), 7).is_err());
        let b = r.register("b".into(), 2).unwrap();
        assert_eq!(r.select(1, None, Some("b")).unwrap_err().code, ErrorCode::InvalidParameters);
        assert_eq!(r.select(1, Some("b"), Some("a")).unwrap_err().code, ErrorCode::StaleDocument);
        assert_eq!(r.select(1, Some("b"), Some("b")).unwrap().1, b);
        r.remove("b", a);
        assert_eq!(r.ids(), ["a", "b"]);
        r.remove("b", b);
        assert_eq!(r.select(1, Some("b"), None).unwrap_err().code, ErrorCode::NotFound);
        r.invalidate();
        assert!(r.select(1, None, None).is_err());
        assert!(r.register("b".into(), 2).is_err());
        r.resume();
        assert!(r.select(1, None, None).is_err());
        assert!(r.select(2, None, None).is_ok());
        assert_ne!(r.register("b".into(), 2).unwrap(), b);
    }
    #[test]
    fn join_ack_and_list_snapshots_do_not_survive_epoch_or_membership_aba(){
        let mut r=Registry::new(4);
        let pending=r.reserve("a".into(),()).unwrap();
        assert!(r.ids().is_empty());
        r.invalidate(); r.resume();
        assert!(r.activate("a",pending,1).is_err());
        let a=r.register("a".into(),()).unwrap();
        let snapshot=(r.membership(),r.ids());
        r.remove("a",a);
        r.register("a".into(),()).unwrap();
        assert_eq!(snapshot.1,r.ids());
        assert_ne!(snapshot.0,r.membership());
    }
    #[test]
    fn registrations_are_bounded_and_old_terms_cannot_remove_a_new_window() {
        let mut r = Registry::new(4);
        for i in 0..MAX_WINDOWS {
            r.register(i.to_string(), ()).unwrap();
        }
        assert!(r.register("excess".into(), ()).is_err());
        r.remove("0", Grant { term: 3, number: 1 });
        assert_eq!(r.ids().len(), MAX_WINDOWS);
    }
}
