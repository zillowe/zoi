//! What there is to look after of one installed snap, for the page about that.

use std::collections::BTreeMap;

use super::rights::{is_unknown, rights, summaries};
use super::services::{Service, services};
use super::{Before, Place, Right, Trouble, answers, client};

/// What snapd says of an installed snap besides what its list tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Care {
    /// The version it had before, if snapd has kept that.
    pub before: Result<Option<Before>, Trouble>,
    /// What it may use.
    pub rights: Result<Vec<Right>, Trouble>,
    /// Its services.
    pub services: Result<Vec<Service>, Trouble>
}

impl Place {
    /// What there is to look after of the installed snap `name`.
    #[must_use]
    pub fn care(&self, name: &str) -> Care {
        Care {
            before: self.before(name),
            rights: self.rights(name),
            services: self.services(name)
        }
    }

    /// The version that the snap `name` had before.
    fn before(&self, name: &str) -> Result<Option<Before>, Trouble> {
        let query = [("select", "all"), ("snaps", name)];
        let told = client::get(&self.socket, "/v2/snaps", &query, self.soon)?;
        answers::before(told, name).map_err(|_| Trouble::Nonsense)
    }

    /// The services of the snap `name`. Those of all are asked for, as it is
    /// an error to ask for those of one that has none.
    fn services(&self, name: &str) -> Result<Vec<Service>, Trouble> {
        let query = [("select", "service")];
        let told = client::get(&self.socket, "/v2/apps", &query, self.soon)?;
        services(told, name).map_err(|_| Trouble::Nonsense)
    }

    /// What the snap `name` may use. All plugs and slots are asked for, as
    /// those that are not connected are not told with its own.
    fn rights(&self, name: &str) -> Result<Vec<Right>, Trouble> {
        let every = [("select", "all")];
        let told =
            client::get(&self.socket, "/v2/connections", &every, self.soon)?;
        let read = |told, says: &BTreeMap<String, String>| {
            rights(told, says, name).map_err(|_| Trouble::Nonsense)
        };
        let found = read(told.clone(), &BTreeMap::new())?;
        if !found.iter().any(is_unknown) {
            return Ok(found);
        }
        // Without its words it is still listed.
        let says =
            client::get(&self.socket, "/v2/interfaces", &every, self.soon)
                .ok()
                .and_then(|told| summaries(told).ok())
                .unwrap_or_default();
        read(told, &says)
    }
}
