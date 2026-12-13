//! Redis browser views: `:`-delimited key tree sidebar, type-specific key
//! viewer/editor with TTL and Production delete guard, new-key dialog, and
//! command console.

pub mod console;
pub mod key_view;
pub mod new_key;
pub mod tree;

use gpui_kit::component::button::ButtonCustomVariant;
use gpui_kit::*;
use krust_core::{model::ColorPreset, redis::KeyType};

use crate::{
    table_browser::Owner,
    theme::{Palette, connection_color},
};

pub use self::{
    console::{ConsoleEvent, RedisConsole},
    key_view::{RedisKeyEvent, RedisKeyView},
    new_key::{NewKeyDialog, NewKeyEvent, open_new_key_dialog},
    tree::{RedisKeyTree, RedisTreeEvent},
};

/// Muted grey at rest, red on hover/focus: see "Destructive actions" in the UI
/// spec.
pub(crate) fn quiet_danger_variant(palette: &Palette, cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .color(transparent_black())
        .foreground(palette.muted)
        .hover(palette.hover)
        .hover_foreground(palette.danger)
        .active(palette.elevated)
}

pub(crate) fn owner_info(owner: &Owner, cx: &App) -> (SharedString, bool) {
    match owner.connections.read(cx).get(&owner.id) {
        Some(connection) => (connection.name.clone().into(), connection.production),
        None => (owner.id.as_str().to_owned().into(), true),
    }
}

pub(crate) fn key_type_color(kind: &KeyType, palette: &Palette) -> Hsla {
    match kind {
        KeyType::String => connection_color(ColorPreset::Blue),
        KeyType::Hash => connection_color(ColorPreset::Purple),
        KeyType::List => connection_color(ColorPreset::Teal),
        KeyType::Set => connection_color(ColorPreset::Green),
        KeyType::ZSet => connection_color(ColorPreset::Amber),
        KeyType::Stream => connection_color(ColorPreset::Rust),
        KeyType::Other(_) => palette.muted,
    }
}
