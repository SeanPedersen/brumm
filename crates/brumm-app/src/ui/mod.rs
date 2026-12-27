//! Screens and widgets. Each screen is a function of (state, view-local state) that pushes
//! [`brumm_core::api::Command`]s; none of them own core state.

pub mod add_contact;
#[cfg(any(target_os = "ios", all(test, target_os = "macos")))]
pub mod apple_emoji;
pub mod avatar;
pub mod bubble;
pub mod call;
pub mod chat;
mod chat_search;
pub mod composer;
mod contact_card;
pub mod devices;
pub mod editing;
pub mod emoji;
pub mod emoji_font;
pub mod errors;
pub mod files;
pub mod group_info;
mod group_rows;
mod icons;
mod links;
pub mod logout;
pub mod main_screen;
pub mod markdown;
pub mod narrow;
pub mod new_group;
pub mod onboarding;
mod pending_contacts;
pub mod qr;
pub mod retention;
pub mod revoked;
pub mod seed_phrase;
mod share_contact;
pub mod sidebar;
pub mod sound;
pub mod starting;
mod sync_hint;
mod text_selection;
pub mod theme;
pub mod time_fmt;
pub mod voice;
mod welcome;

use std::collections::HashMap;

use brumm_core::api::ConversationId;

/// Transient, view-only state (text drafts, open dialogs, cached textures).
#[derive(Default)]
pub struct ViewState {
    pub onboarding: onboarding::OnboardingView,
    pub add_contact: add_contact::AddContactView,
    pub devices: devices::DevicesView,
    pub new_group: new_group::NewGroupView,
    pub group_info: group_info::GroupInfoView,
    pub logout: logout::LogoutView,
    pub chat: chat::ChatView,
    pub call: call::CallUi,
    pub narrow: narrow::NarrowNav,
    pub drafts: HashMap<ConversationId, String>,
    pub search: String,
    pub remove_avatar_requested: bool,
    /// The ☰ menu asked for the sound settings (they live in the app, not the view state).
    pub sound_requested: bool,
    /// Desktop: "Keep running in the background" as `brumm --background` reports it.
    pub background: Option<bool>,
    /// The ☰ menu switched it; the app passes it on.
    pub background_requested: Option<bool>,
    /// The ☰ menu's "Quit brumm".
    pub quit_requested: bool,
}
