//! One thing at a time per model folder: a download, a file check or a delete.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use crate::error::{Error, Result};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Use {
    Download,
    Check,
    Delete,
    /// Restoring or deleting an old version.
    Versions,
}

#[derive(Clone, Default)]
pub struct Claims(Arc<Mutex<HashMap<String, Use>>>);

/// Holds a model folder. Released when dropped, however the work ends.
pub struct Claim {
    name: String,
    claims: Claims,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.claims.0.lock().unwrap().remove(&self.name);
    }
}

impl Claims {
    pub fn claim(&self, name: &str, purpose: Use) -> Result<Claim> {
        let mut claims = self.0.lock().unwrap();
        let conflict = match (claims.get(name), purpose) {
            (None, _) => {
                claims.insert(name.to_owned(), purpose);
                return Ok(Claim { name: name.to_owned(), claims: self.clone() });
            }
            (Some(Use::Delete), _) => "This model is being deleted",
            (Some(Use::Download), Use::Download) => "This model is already downloading",
            (Some(Use::Download), Use::Check) => "Finish the download before checking the files",
            (Some(Use::Download), Use::Delete | Use::Versions) => "Stop the download first",
            (Some(Use::Versions), _) => "An old version of this model is being restored or deleted",
            (Some(Use::Check), Use::Check) => "Already checking this model",
            (Some(Use::Check), _) => "Wait until the file check of this model has finished",
        };
        Err(Error::conflict(conflict))
    }

    pub fn holds(&self, name: &str, purpose: Use) -> bool {
        self.0.lock().unwrap().get(name) == Some(&purpose)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_use_at_a_time() {
        let claims = Claims::default();
        for held in [Use::Download, Use::Check, Use::Delete, Use::Versions] {
            let claim = claims.claim("a", held).ok().unwrap();
            for wanted in [Use::Download, Use::Check, Use::Delete, Use::Versions] {
                assert!(claims.claim("a", wanted).is_err(), "{wanted:?} during {held:?}");
            }
            assert!(claims.claim("b", Use::Download).is_ok(), "other models aren't affected");
            drop(claim);
        }
        assert!(claims.claim("a", Use::Download).is_ok());
    }
}
