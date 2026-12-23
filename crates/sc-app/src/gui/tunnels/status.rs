//! Texts and colors for the state of a tunnel.

use std::time::Duration;

use egui::Color32;
use sc_ssh::tunnel::{FailureKind, TunnelState};

use crate::gui::theme;

/// Whether the tunnel has a process or is about to start one.
pub fn is_active(state: &TunnelState) -> bool {
    matches!(
        state,
        TunnelState::Connecting | TunnelState::Up | TunnelState::Retrying { .. }
    )
}

/// Text and color of the state pill. `wait` is the time left until the next
/// attempt of a retrying tunnel.
pub fn pill(state: &TunnelState, wait: Option<Duration>) -> (String, Color32) {
    let palette = theme::palette();
    match state {
        TunnelState::Stopped => ("Getrennt".into(), palette.text_dim),
        TunnelState::Connecting => ("Verbindet".into(), palette.accent),
        TunnelState::Up => ("Aktiv".into(), palette.success),
        TunnelState::Retrying { delay, .. } => {
            let seconds = wait.unwrap_or(*delay).as_secs_f32().ceil() as u64;
            (format!("Neuer Versuch in {seconds} s"), palette.warning)
        }
        TunnelState::Failed { .. } => ("Fehler".into(), palette.error),
    }
}

/// What went wrong, in one German sentence.
pub fn failure_text(kind: FailureKind) -> &'static str {
    match kind {
        FailureKind::LocalBind => {
            "Der lokale Port ist schon belegt oder darf nicht verwendet werden. \
             Ein anderes Programm nutzt ihn vielleicht oder ein anderer Tunnel läuft noch."
        }
        FailureKind::RemoteBind => {
            "Der Server hat die Remote-Weiterleitung abgelehnt, der Port ist dort vermutlich belegt."
        }
        FailureKind::Auth => {
            "Die Anmeldung ist fehlgeschlagen. Bitte Benutzer, Schlüssel und Passwort prüfen."
        }
        FailureKind::HostKeyChanged => {
            "Der Host-Schlüssel hat sich geändert. Das kann ein Angriff sein. \
             Bitte den Eintrag in known_hosts erst nach einer Prüfung ersetzen."
        }
        FailureKind::HostKeyRejected => "Der Host-Schlüssel wurde nicht akzeptiert.",
        FailureKind::UnknownHost => "Der Host-Name lässt sich nicht auflösen.",
        FailureKind::ConnectionLost => {
            "Die Verbindung ist nicht zustande gekommen oder wurde getrennt."
        }
        FailureKind::Spawn => "ssh konnte nicht gestartet werden.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pills_name_the_state() {
        assert_eq!(pill(&TunnelState::Stopped, None).0, "Getrennt");
        assert_eq!(pill(&TunnelState::Connecting, None).0, "Verbindet");
        assert_eq!(pill(&TunnelState::Up, None).0, "Aktiv");
        let retry = TunnelState::Retrying {
            attempt: 1,
            delay: Duration::from_secs(8),
        };
        assert_eq!(pill(&retry, None).0, "Neuer Versuch in 8 s");
        assert_eq!(
            pill(&retry, Some(Duration::from_millis(2300))).0,
            "Neuer Versuch in 3 s"
        );
        let failed = TunnelState::Failed {
            kind: FailureKind::Auth,
            message: String::new(),
        };
        assert_eq!(pill(&failed, None).0, "Fehler");
    }

    #[test]
    fn only_running_states_are_active() {
        assert!(is_active(&TunnelState::Up));
        assert!(is_active(&TunnelState::Connecting));
        assert!(!is_active(&TunnelState::Stopped));
        assert!(!is_active(&TunnelState::Failed {
            kind: FailureKind::Spawn,
            message: String::new()
        }));
    }

    #[test]
    fn every_failure_has_a_text() {
        for kind in [
            FailureKind::LocalBind,
            FailureKind::RemoteBind,
            FailureKind::Auth,
            FailureKind::HostKeyChanged,
            FailureKind::HostKeyRejected,
            FailureKind::UnknownHost,
            FailureKind::ConnectionLost,
            FailureKind::Spawn,
        ] {
            assert!(failure_text(kind).ends_with('.'));
        }
    }
}
