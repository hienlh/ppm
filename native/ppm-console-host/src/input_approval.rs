//! The last word on a relay input, given at the moment the worker would inject it.
//!
//! The service decides from a snapshot of the console that can be a few hundred milliseconds old.
//! In that time a viewer can open a UAC prompt from the desktop, or a self-elevating program can
//! put an admin window in front, and keys sent "for the desktop" would land there. So every relay
//! input carries the approval it was decided under, the worker classifies the console again right
//! before `SendInput`, and [`allowed`] compares the two. Anything that does not match is dropped.

use crate::surface::SurfaceKind;
use serde::{Deserialize, Serialize};

/// What the service approved an input for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// The surface the session confirmed, or `None` (the normal desktop) when nothing was confirmed.
    pub kind: SurfaceKind,
    /// Which appearance of that surface: one UAC prompt, one admin process. Zero when unconfirmed.
    pub instance: u64,
    pub confirmed: bool,
}

/// What the worker sees right before injecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub kind: SurfaceKind,
    pub instance: u64,
    /// The process the input would land on (the window at a click's target point, the foreground
    /// window for keys), when that process runs elevated or its level cannot be read.
    pub elevated_target: Option<u64>,
}

pub fn allowed(a: &Approval, seen: &Seen) -> bool {
    if !a.confirmed {
        // Unconfirmed relay input reaches only the normal desktop, and nothing on it that runs
        // above the signed-in user.
        return seen.kind == SurfaceKind::None && seen.elevated_target.is_none();
    }
    if a.kind == SurfaceKind::Elevated {
        // Confirmed for one admin process: the normal desktop, with or without it in front, and
        // never another admin process.
        let on_desktop = matches!(seen.kind, SurfaceKind::None | SurfaceKind::Elevated);
        let same_front = seen.kind != SurfaceKind::Elevated || seen.instance == a.instance;
        return on_desktop && same_front && seen.elevated_target.is_none_or(|p| p == a.instance);
    }
    // Confirmed for one UAC prompt, one lock or sign-in screen: exactly that one, still showing.
    seen.kind == a.kind && seen.instance == a.instance
}

#[cfg(test)]
mod tests {
    use super::*;
    use SurfaceKind::*;

    fn unconfirmed() -> Approval {
        Approval { kind: None, instance: 0, confirmed: false }
    }

    fn seen(kind: SurfaceKind, instance: u64, target: Option<u64>) -> Seen {
        Seen { kind, instance, elevated_target: target }
    }

    #[test]
    fn a_uac_prompt_opened_between_decision_and_injection_gets_nothing() {
        // Win+R, cmd, Ctrl+Shift+Enter from the desktop, then Alt+Y repeatedly: by the time the
        // keys are injected the prompt is up, and the approval said "desktop, unconfirmed".
        assert!(!allowed(&unconfirmed(), &seen(Uac, 4321, Option::None)));
        assert!(!allowed(&unconfirmed(), &seen(Secure, 0, Option::None)));
        assert!(!allowed(&unconfirmed(), &seen(Lock, 99, Option::None)));
    }

    #[test]
    fn an_admin_window_that_appears_without_a_desktop_switch_gets_nothing() {
        // A self-elevating Task Manager on Default: in front before the service saw it.
        assert!(!allowed(&unconfirmed(), &seen(Elevated, 77, Some(77))));
        assert!(!allowed(&unconfirmed(), &seen(None, 0, Some(77))), "a click aimed at a covered admin window");
        assert!(allowed(&unconfirmed(), &seen(None, 0, Option::None)));
    }

    #[test]
    fn a_confirmation_covers_one_appearance_of_one_surface() {
        let uac = Approval { kind: Uac, instance: 100, confirmed: true };
        assert!(allowed(&uac, &seen(Uac, 100, Option::None)));
        assert!(!allowed(&uac, &seen(Uac, 200, Option::None)), "a second prompt needs its own fingerprint");
        assert!(!allowed(&uac, &seen(None, 0, Option::None)), "the prompt closed");
        let admin = Approval { kind: Elevated, instance: 77, confirmed: true };
        assert!(allowed(&admin, &seen(Elevated, 77, Some(77))));
        assert!(allowed(&admin, &seen(None, 0, Some(77))), "the confirmed window, now covered");
        assert!(allowed(&admin, &seen(None, 0, Option::None)), "an ordinary window beside it");
        assert!(!allowed(&admin, &seen(Elevated, 88, Some(88))), "another admin process");
        assert!(!allowed(&admin, &seen(None, 0, Some(88))), "a click aimed at another admin process");
        assert!(!allowed(&admin, &seen(Uac, 77, Option::None)), "confirmed for a window, then a UAC prompt");
    }
}
