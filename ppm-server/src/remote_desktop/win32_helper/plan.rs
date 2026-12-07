//! What one install of the helper contains (`helper-install-plan.ts`): bring the session back
//! (`Reattach`), the virtual display (`DisplayOn`/`DisplayOff` plus the pinned driver) and the safety
//! net behind both (`Confirm`/`Rescue`). One install, one administrator prompt. The tasks are
//! `paths::HELPER_ACTIONS`; the driver download is `HelperService::prepare`; the extra admin steps are
//! `scripts::vdd_install_steps` / `vdd_uninstall_steps`.

use super::scripts::{confirm_action, display_off_action, display_on_action, reattach_action, rescue_action, ActionScript};

/// The `helper.ps1` actions, in TS's order.
pub(crate) fn helper_actions() -> Vec<ActionScript> {
    vec![reattach_action(), display_on_action(), display_off_action(), confirm_action(), rescue_action()]
}
