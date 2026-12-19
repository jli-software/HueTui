//! Find bridges in the local network via mDNS. No cloud service involved.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent};

#[derive(Clone, Debug)]
pub struct Found {
    pub id: String,
    pub address: IpAddr,
}

/// Collect bridges for `wait`, or stop early once `wanted` shows up.
pub fn bridges(wait: Duration, wanted: Option<&str>) -> Result<Vec<Found>> {
    let daemon = ServiceDaemon::new()?;
    let events = daemon.browse("_hue._tcp.local.")?;
    let deadline = Instant::now() + wait;
    let mut found = BTreeMap::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(event) = events.recv_timeout(left) else {
            break;
        };
        let ServiceEvent::ServiceResolved(info) = event else {
            continue;
        };
        let Some(id) = info.get_property_val_str("bridgeid") else {
            continue;
        };
        let id = id.to_ascii_lowercase();
        if let Some(address) = info.get_addresses_v4().into_iter().next() {
            let done = wanted.is_some_and(|w| w.eq_ignore_ascii_case(&id));
            found.insert(id, IpAddr::V4(address));
            if done {
                break;
            }
        }
    }
    let _ = daemon.shutdown();
    let list = found.into_iter();
    Ok(list.map(|(id, address)| Found { id, address }).collect())
}
