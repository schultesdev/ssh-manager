//! The data one device publishes: a snapshot of its synced files.

use std::collections::BTreeMap;
use std::fmt;

use sc_sshdir::files::{Access, Hash, hash_bytes};
use serde::{Deserialize, Serialize};

use crate::ids::DeviceId;

/// How many older versions a text file carries.
pub const HISTORY_LEN: usize = 20;

mod b64 {
    use data_encoding::BASE64;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&BASE64.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(d)?;
        BASE64
            .decode(text.as_bytes())
            .map_err(serde::de::Error::custom)
    }
}

/// Per-device change counters of one path; replaces timestamps.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<DeviceId, u64>")]
pub struct VersionVector(BTreeMap<DeviceId, u64>);

/// Counters above this can only be made up; they would leave no room to count on.
const MAX_COUNTER: u64 = 1 << 53;

impl TryFrom<BTreeMap<DeviceId, u64>> for VersionVector {
    type Error = &'static str;

    /// Drops zero counters, so that equal vectors have one representation.
    fn try_from(mut counters: BTreeMap<DeviceId, u64>) -> Result<Self, Self::Error> {
        counters.retain(|_, counter| *counter > 0);
        if counters.values().any(|counter| *counter > MAX_COUNTER) {
            return Err("version counter out of range");
        }
        Ok(Self(counters))
    }
}

/// How two version vectors relate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Identical.
    Equal,
    /// The first is contained in the second.
    Before,
    /// The second is contained in the first.
    After,
    /// Neither contains the other.
    Concurrent,
}

impl VersionVector {
    /// A vector with one counter.
    pub fn single(device: DeviceId, counter: u64) -> Self {
        Self(BTreeMap::from([(device, counter)]))
    }

    /// The counter of `device` (0 if unknown).
    pub fn get(&self, device: &DeviceId) -> u64 {
        self.0.get(device).copied().unwrap_or(0)
    }

    /// A copy with the counter of `device` raised by one.
    pub fn bumped(&self, device: &DeviceId) -> Self {
        let mut next = self.clone();
        let slot = next.0.entry(*device).or_default();
        *slot = slot.saturating_add(1);
        next
    }

    /// The component-wise maximum.
    pub fn join(&self, other: &Self) -> Self {
        let mut out = self.clone();
        for (device, counter) in &other.0 {
            let slot = out.0.entry(*device).or_default();
            *slot = (*slot).max(*counter);
        }
        out
    }

    /// Whether every counter of `other` is reached.
    pub fn covers(&self, other: &Self) -> bool {
        other.0.iter().all(|(d, c)| self.get(d) >= *c)
    }

    /// Sum of all counters; larger means newer along one history.
    pub fn total(&self) -> u64 {
        self.0.values().fold(0, |a, c| a.saturating_add(*c))
    }

    /// Compares two vectors.
    pub fn compare(&self, other: &Self) -> Order {
        match (self.covers(other), other.covers(self)) {
            (true, true) => Order::Equal,
            (true, false) => Order::After,
            (false, true) => Order::Before,
            (false, false) => Order::Concurrent,
        }
    }
}

/// Permissions a file is written with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Perm {
    /// Owner only.
    Private,
    /// World-readable (`.pub` files).
    Public,
}

impl Perm {
    /// The matching write mode of `sc-sshdir`.
    pub fn access(self) -> Access {
        match self {
            Self::Private => Access::Private,
            Self::Public => Access::Public,
        }
    }
}

/// What a path holds in one version.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum State {
    /// A regular file.
    File {
        /// The bytes.
        #[serde(with = "b64")]
        content: Vec<u8>,
        /// Permissions to write it with.
        access: Perm,
    },
    /// A deletion marker.
    Deleted,
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File { content, access } => {
                write!(f, "File({} bytes, {access:?})", content.len())
            }
            Self::Deleted => f.write_str("Deleted"),
        }
    }
}

impl State {
    /// A file state.
    pub fn file(content: impl Into<Vec<u8>>, access: Perm) -> Self {
        Self::File {
            content: content.into(),
            access,
        }
    }

    /// The bytes of a file state.
    pub fn content(&self) -> Option<&[u8]> {
        match self {
            Self::File { content, .. } => Some(content),
            Self::Deleted => None,
        }
    }

    /// Same file bytes, or both deleted; permissions do not count.
    pub fn same_content(&self, other: &Self) -> bool {
        self.content() == other.content()
    }

    /// SHA-256 of the content; `None` for a deletion.
    pub fn hash(&self) -> Option<Hash> {
        self.content().map(hash_bytes)
    }
}

/// An older version of a path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    /// Its version vector.
    pub vv: VersionVector,
    /// Its state.
    pub state: State,
}

/// A path in a snapshot: current version plus older ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Version vector of the current state.
    pub vv: VersionVector,
    /// The current state.
    pub state: State,
    /// Older versions of mergeable text files, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<Version>,
}

impl Entry {
    /// The current version followed by the history, newest first.
    pub fn versions(&self) -> impl Iterator<Item = (&VersionVector, &State)> {
        std::iter::once((&self.vv, &self.state))
            .chain(self.history.iter().rev().map(|v| (&v.vv, &v.state)))
    }
}

/// The complete synced state of one device.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Display name of the device.
    pub device_name: String,
    /// Entries by `/`-separated path relative to the ssh directory.
    pub entries: BTreeMap<String, Entry>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_vectors_are_normalized_and_bounded() {
        let a = DeviceId::from_bytes([1; 16]);
        let b = DeviceId::from_bytes([2; 16]);
        let json = |c: u64, d: u64| format!("{{\"{a}\":{c},\"{b}\":{d}}}");
        let vv: VersionVector = serde_json::from_str(&json(3, 0)).unwrap();
        assert_eq!(vv, VersionVector::single(a, 3));
        assert!(serde_json::from_str::<VersionVector>(&json(1, u64::MAX)).is_err());
        let text = serde_json::to_string(&vv).unwrap();
        assert_eq!(serde_json::from_str::<VersionVector>(&text).unwrap(), vv);
    }
}
