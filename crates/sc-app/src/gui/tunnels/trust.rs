//! Which tunnel profiles may listen on non-loopback addresses on this
//! machine. A profile synced from another machine is not trusted until the
//! user confirmed it here; the confirmation is bound to host and forwardings,
//! so a changed profile has to be confirmed again. Stored in the settings of
//! this machine, never synced.

use serde_norway::{Mapping, Value};

use crate::settings::Settings;

/// Key in the unknown part of the settings.
const KEY: &str = "confirmed_tunnel_binds";

/// Whether `signature` was confirmed for the profile `id`.
pub fn is_confirmed(settings: &Settings, id: &str, signature: &str) -> bool {
    settings
        .extra
        .get(KEY)
        .and_then(Value::as_mapping)
        .and_then(|map| map.get(id))
        .and_then(Value::as_str)
        .is_some_and(|known| known == signature)
}

/// Remembers the confirmation; returns whether the settings changed.
pub fn confirm(settings: &mut Settings, id: &str, signature: &str) -> bool {
    if is_confirmed(settings, id, signature) {
        return false;
    }
    let entry = settings
        .extra
        .entry(KEY.to_owned())
        .or_insert_with(|| Value::Mapping(Mapping::new()));
    if let Value::Mapping(map) = entry {
        map.insert(Value::from(id), Value::from(signature));
        true
    } else {
        *entry = Value::Mapping(Mapping::from_iter([(
            Value::from(id),
            Value::from(signature),
        )]));
        true
    }
}

/// Forgets the confirmation of a deleted profile; returns whether the
/// settings changed.
pub fn forget(settings: &mut Settings, id: &str) -> bool {
    let Some(Value::Mapping(map)) = settings.extra.get_mut(KEY) else {
        return false;
    };
    let removed = map.remove(id).is_some();
    if map.is_empty() {
        settings.extra.remove(KEY);
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_is_bound_to_the_signature() {
        let mut settings = Settings::default();
        assert!(!is_confirmed(&settings, "a", "x"));
        assert!(confirm(&mut settings, "a", "x"));
        assert!(!confirm(&mut settings, "a", "x"));
        assert!(is_confirmed(&settings, "a", "x"));
        assert!(!is_confirmed(&settings, "a", "y"));
        assert!(!is_confirmed(&settings, "b", "x"));
        assert!(confirm(&mut settings, "a", "y"));
        assert!(!is_confirmed(&settings, "a", "x"));
    }

    #[test]
    fn forgetting_cleans_up_and_survives_a_round_trip() {
        let mut settings = Settings::default();
        confirm(&mut settings, "a", "x");
        let yaml = serde_norway::to_string(&settings).unwrap();
        let loaded: Settings = serde_norway::from_str(&yaml).unwrap();
        assert!(is_confirmed(&loaded, "a", "x"));
        assert!(forget(&mut settings, "a"));
        assert!(!forget(&mut settings, "a"));
        assert!(settings.extra.is_empty());
    }
}
