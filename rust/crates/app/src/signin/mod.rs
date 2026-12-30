//! Sign-in, account switcher, Accounts dialog, and server join/create/manage dialogs.
//!
//! All views are driven by plain view-model structs and emit typed `EventEmitter` events
//! so `Shell` and `aaacord-session` can wire them cleanly without touching this API.
//! No network, no `aaacord-net` dependency, no token storage, and no auto-started QR flows.

mod accounts;
mod auth;
mod qr;
mod servers;

#[cfg(test)]
mod tests;

pub use accounts::{
    AccountButton, AccountEvent, AccountMenuPopover, AccountRow, AccountsDialog, AccountsModel,
};
pub use auth::{
    AddAccountTab, MAX_MFA_CODE_LEN, MAX_PASSWORD_LEN, MfaMethod, MfaPrompt, SignInEvent,
    SignInMode, SignInModel, SignInView, validate_credentials, validate_mfa_code,
};
pub use qr::{
    QUIET_ZONE, QrGrid, QrImageCache, QrStage, integer_module_px, qr_empty_plate, qr_plate,
    rasterize_qr, synthetic_qr_grid,
};
pub use servers::{
    CreateInviteDialog, CreateInviteEvent, CreateInviteModel, InviteChannel, InvitePreview,
    JoinServerDialog, JoinServerEvent, JoinServerModel, LeaveServerDialog, LeaveServerEvent,
    MAX_INVITE_INPUT_LEN, MAX_NICKNAME_LEN, MAX_SERVER_NAME_LEN, ServerNicknameDialog,
    ServerNicknameEvent, parse_invite_code, validate_nickname, validate_server_name,
};

use crate::theme::Colors;
use gpui::Hsla;

/// Shared compact safety notice.
#[cfg(windows)]
pub const SAFETY_WARNING: &str = "Unofficial client. Discord may restrict your account.";
#[cfg(not(windows))]
pub const SAFETY_WARNING: &str =
    "Unofficial client. Discord may restrict your account. Sign-in lasts until you quit.";

/// Semantic foreground tone for status and error lines across sign-in and server dialogs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusTone {
    #[default]
    Neutral,
    Progress,
    Good,
    Error,
}

impl StatusTone {
    pub fn color(self, colors: &Colors) -> Hsla {
        match self {
            StatusTone::Neutral => colors.faint,
            StatusTone::Progress => colors.accent,
            StatusTone::Good => colors.good,
            StatusTone::Error => colors.danger,
        }
    }
}
