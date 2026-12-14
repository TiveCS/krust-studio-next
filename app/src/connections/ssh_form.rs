//! SSH tunnel fields, validation, and rendering for the connection dialog.
//! The draft types hold no secrets and test without a window.

use std::{collections::HashMap, path::PathBuf, rc::Rc};

use gpui_kit::component::{
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::*;
use krust_core::model::{SshAuth, SshTunnel};

use super::dialog::{field_block, segmented};
use super::form::{Invalid, Slot};
use crate::theme::Palette;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SshAuthKind {
    #[default]
    Password,
    KeyFile,
    Agent,
}

impl SshAuthKind {
    pub const ALL: [Self; 3] = [Self::Password, Self::KeyFile, Self::Agent];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Password => "ssh-auth-password",
            Self::KeyFile => "ssh-auth-key",
            Self::Agent => "ssh-auth-agent",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Password => "Password",
            Self::KeyFile => "Key file",
            Self::Agent => "SSH agent",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SshField {
    Host,
    Port,
    User,
    Password,
    KeyPath,
    Passphrase,
}

impl SshField {
    pub const ALL: [Self; 6] = [
        Self::Host,
        Self::Port,
        Self::User,
        Self::Password,
        Self::KeyPath,
        Self::Passphrase,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Host => "field-ssh-host",
            Self::Port => "field-ssh-port",
            Self::User => "field-ssh-user",
            Self::Password => "field-ssh-password",
            Self::KeyPath => "field-ssh-key-path",
            Self::Passphrase => "field-ssh-passphrase",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Host => "SSH host",
            Self::Port => "Port",
            Self::User => "SSH user",
            Self::Password => "SSH password",
            Self::KeyPath => "Private key file",
            Self::Passphrase => "Passphrase",
        }
    }

    pub const fn placeholder(self) -> &'static str {
        match self {
            Self::Host => "bastion.example.com",
            Self::Port => "22",
            Self::User => "",
            Self::Password => "",
            Self::KeyPath => "~/.ssh/id_ed25519",
            Self::Passphrase => "Optional",
        }
    }

    pub const fn is_secret(self) -> bool {
        matches!(self, Self::Password | Self::Passphrase)
    }

    pub const fn is_narrow(self) -> bool {
        matches!(self, Self::Port)
    }
}

/// Raw SSH tunnel fields typed by the user, before validation. Never stores a
/// password or passphrase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshDraft {
    pub enabled: bool,
    pub host: String,
    pub port: String,
    pub user: String,
    pub auth: SshAuthKind,
    pub key_path: String,
}

impl Default for SshDraft {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: "22".into(),
            user: String::new(),
            auth: SshAuthKind::Password,
            key_path: String::new(),
        }
    }
}

impl SshDraft {
    pub fn from_tunnel(tunnel: Option<&SshTunnel>) -> Self {
        let Some(tunnel) = tunnel else {
            return Self::default();
        };
        let (auth, key_path) = match &tunnel.auth {
            SshAuth::Password => (SshAuthKind::Password, String::new()),
            SshAuth::KeyFile { path } => (SshAuthKind::KeyFile, path.display().to_string()),
            SshAuth::Agent => (SshAuthKind::Agent, String::new()),
        };
        Self {
            enabled: true,
            host: tunnel.host.clone(),
            port: tunnel.port.to_string(),
            user: tunnel.user.clone(),
            auth,
            key_path,
        }
    }

    pub fn tunnel(&self) -> Result<Option<SshTunnel>, Invalid> {
        if !self.enabled {
            return Ok(None);
        }
        let host = required(&self.host, SshField::Host, "SSH host")?;
        let port = ssh_port(&self.port)?;
        let user = required(&self.user, SshField::User, "SSH user")?;
        let auth = match self.auth {
            SshAuthKind::Password => SshAuth::Password,
            SshAuthKind::KeyFile => SshAuth::KeyFile {
                path: PathBuf::from(required(
                    &self.key_path,
                    SshField::KeyPath,
                    "Private key file",
                )?),
            },
            SshAuthKind::Agent => SshAuth::Agent,
        };
        Ok(Some(SshTunnel {
            host,
            port,
            user,
            auth,
        }))
    }
}

fn required(text: &str, field: SshField, label: &str) -> Result<String, Invalid> {
    match text.trim() {
        "" => Err(Invalid::new(
            Slot::Ssh(field),
            format!("{label} is required"),
        )),
        text => Ok(text.to_owned()),
    }
}

fn ssh_port(text: &str) -> Result<u16, Invalid> {
    text.trim()
        .parse()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| {
            Invalid::new(
                Slot::Ssh(SshField::Port),
                "SSH port must be a whole number from 1 to 65535",
            )
        })
}

pub(super) fn render_fields(
    auth: SshAuthKind,
    fields: &HashMap<SshField, Entity<InputState>>,
    invalid: Option<&Invalid>,
    palette: &Palette,
    on_auth: impl Fn(SshAuthKind, &mut Window, &mut App) + 'static,
) -> Div {
    let field = |field| ssh_row_field(field, fields, invalid, palette);
    let on_auth = Rc::new(on_auth);
    let auth_control = segmented(
        SshAuthKind::ALL.into_iter().map(|kind| {
            let on_auth = Rc::clone(&on_auth);
            (
                kind.id(),
                kind.label(),
                kind == auth,
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    on_auth(kind, window, cx);
                },
            )
        }),
        palette,
    );

    let mut body = v_flex()
        .pt_3()
        .gap_3()
        .child(
            h_flex()
                .gap_3()
                .items_start()
                .child(field(SshField::Host))
                .child(field(SshField::Port)),
        )
        .child(h_flex().gap_3().items_start().child(field(SshField::User)))
        .child(
            h_flex()
                .gap_3()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.muted)
                        .child("Authentication"),
                )
                .child(auth_control),
        );

    match auth {
        SshAuthKind::Password => {
            body = body.child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(field(SshField::Password).child(keychain_note(palette))),
            );
        }
        SshAuthKind::KeyFile => {
            body = body
                .child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        .child(field(SshField::KeyPath)),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        .child(field(SshField::Passphrase).child(keychain_note(palette))),
                );
        }
        SshAuthKind::Agent => {
            body = body.child(div().text_size(px(11.)).text_color(palette.muted).child(
                "Uses keys loaded in your local SSH agent \
                         (OpenSSH Agent or Pageant on Windows, SSH_AUTH_SOCK on macOS and Linux).",
            ));
        }
    }

    body
}

fn ssh_row_field(
    field: SshField,
    fields: &HashMap<SshField, Entity<InputState>>,
    invalid: Option<&Invalid>,
    palette: &Palette,
) -> Div {
    let error = invalid
        .filter(|invalid| invalid.slot == Slot::Ssh(field))
        .map(|invalid| invalid.message.as_str());
    let mut input = Input::new(&fields[&field])
        .id(field.id())
        .aria_label(field.label());
    if field.is_secret() {
        input = input.mask_toggle();
    }
    let block = field_block(field.label(), input, error, palette);
    if field.is_narrow() {
        div().w(px(120.)).child(block)
    } else {
        div().flex_1().min_w_0().child(block)
    }
}

fn keychain_note(palette: &Palette) -> Div {
    div()
        .mt_1()
        .text_size(px(11.))
        .text_color(palette.muted)
        .child("Stored in the OS keychain, never in the config file.")
}

#[cfg(test)]
mod tests {
    // Not a glob import: `gpui_kit::*` would shadow `#[test]`.
    use std::path::PathBuf;

    use krust_core::model::{SshAuth, SshTunnel};

    use super::{SshAuthKind, SshDraft};

    fn enabled_draft() -> SshDraft {
        SshDraft {
            enabled: true,
            host: " bastion.example.com ".into(),
            port: " 2222 ".into(),
            user: " ops ".into(),
            auth: SshAuthKind::Password,
            key_path: String::new(),
        }
    }

    #[test]
    fn disabled_draft_returns_none_even_when_fields_are_invalid() {
        let draft = SshDraft {
            enabled: false,
            host: String::new(),
            port: "not-a-port".into(),
            user: String::new(),
            auth: SshAuthKind::KeyFile,
            key_path: String::new(),
        };
        assert_eq!(draft.tunnel(), Ok(None));
        assert_eq!(SshDraft::from_tunnel(None), SshDraft::default());
    }

    #[test]
    fn password_key_file_and_agent_round_trip_through_from_tunnel() {
        let cases = [
            (
                enabled_draft(),
                SshTunnel {
                    host: "bastion.example.com".into(),
                    port: 2222,
                    user: "ops".into(),
                    auth: SshAuth::Password,
                },
            ),
            (
                SshDraft {
                    auth: SshAuthKind::KeyFile,
                    key_path: " ~/.ssh/id_ed25519 ".into(),
                    ..enabled_draft()
                },
                SshTunnel {
                    host: "bastion.example.com".into(),
                    port: 2222,
                    user: "ops".into(),
                    auth: SshAuth::KeyFile {
                        path: PathBuf::from("~/.ssh/id_ed25519"),
                    },
                },
            ),
            (
                SshDraft {
                    auth: SshAuthKind::Agent,
                    ..enabled_draft()
                },
                SshTunnel {
                    host: "bastion.example.com".into(),
                    port: 2222,
                    user: "ops".into(),
                    auth: SshAuth::Agent,
                },
            ),
        ];

        for (draft, expected) in cases {
            let tunnel = draft.tunnel().unwrap().unwrap();
            assert_eq!(tunnel, expected);
            let restored = SshDraft::from_tunnel(Some(&tunnel));
            assert_eq!(restored.tunnel(), Ok(Some(expected)));
        }
    }

    #[test]
    fn invalid_fields_report_clear_messages() {
        type Edit = fn(&mut SshDraft);
        let cases: [(Edit, &str); 6] = [
            (|d| d.host = "  ".into(), "SSH host is required"),
            (
                |d| d.port = "0".into(),
                "SSH port must be a whole number from 1 to 65535",
            ),
            (
                |d| d.port = "abc".into(),
                "SSH port must be a whole number from 1 to 65535",
            ),
            (
                |d| d.port = "70000".into(),
                "SSH port must be a whole number from 1 to 65535",
            ),
            (|d| d.user = String::new(), "SSH user is required"),
            (
                |d| {
                    d.auth = SshAuthKind::KeyFile;
                    d.key_path = "   ".into();
                },
                "Private key file is required",
            ),
        ];

        for (edit, message) in cases {
            let mut draft = enabled_draft();
            edit(&mut draft);
            assert_eq!(
                draft.tunnel().map_err(|invalid| invalid.message),
                Err(message.into())
            );
        }
    }
}
