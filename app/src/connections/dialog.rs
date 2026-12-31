//! The connection dialog: pick a store type, fill in its fields, test, save,
//! or delete. See "Connection dialog" and "Production connections" in the UI
//! spec.

use std::{
    collections::{BTreeSet, HashMap},
    time::Instant,
};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use krust_core::{
    connections::{ConnectError, PasswordChange, Session, connect},
    model::{ColorPreset, Connection, ConnectionConfig, ConnectionId, Secret, StoreKind, TlsMode},
    ssh::{HostKey, KNOWN_HOSTS_ENV, KnownHosts, SshError},
};

use super::{
    form::{self, Draft, Field, Invalid, Slot},
    host_key,
    ssh_form::{self, SshAuthKind, SshDraft, SshField},
};
use crate::{
    AppState,
    theme::{Palette, connection_color, lucide},
};

/// The curated icons. "More…" with search comes later.
const ICONS: [&str; 12] = [
    "database",
    "server",
    "cloud",
    "box",
    "layers",
    "hard-drive",
    "archive",
    "globe",
    "cpu",
    "flask-conical",
    "zap",
    "shopping-cart",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogEvent {
    /// The connection was saved; the shell opens it.
    Saved(ConnectionId),
    /// The user confirmed a delete. The shell calls
    /// [`ConnectionDialog::delete`], after it asked about pending edits.
    Delete(ConnectionId),
    Deleted(ConnectionId),
}

/// Why the dialog can't go on: a field to fix, shown under that field, or a
/// problem for the footer.
enum Stop {
    Field(Invalid),
    Problem(String),
}

impl From<Invalid> for Stop {
    fn from(invalid: Invalid) -> Self {
        Self::Field(invalid)
    }
}

impl From<String> for Stop {
    fn from(problem: String) -> Self {
        Self::Problem(problem)
    }
}

struct CheckedConfig {
    config: ConnectionConfig,
    password: Option<Secret>,
    ssh_secret: Option<Secret>,
}

/// The footer's left side: the result of the last action.
enum Footer {
    Idle,
    /// Holds the test; dropping it stops waiting for the result.
    Testing {
        _task: Task<()>,
    },
    Passed(SharedString),
    Problem(SharedString),
    TrustHostKey(HostKey),
    ConfirmDelete,
}

/// Where the load of the server's schemas, for "Only these", stands.
enum SchemaLoad {
    /// Not loaded yet, or the last load failed and the footer says why.
    NotLoaded,
    /// Holds the load; dropping it stops waiting for the result.
    Loading {
        _task: Task<()>,
    },
    Loaded,
}

pub struct ConnectionDialog {
    state: AppState,
    /// The connection being edited; `None` for a new one.
    editing: Option<ConnectionId>,
    has_saved_password: bool,
    has_saved_ssh_secret: bool,
    saved_ssh_auth: Option<SshAuthKind>,
    kind: StoreKind,
    color: ColorPreset,
    icon: SharedString,
    production: bool,
    tls: TlsMode,
    redis_tls: bool,
    path_style: bool,
    ssh: bool,
    ssh_auth: SshAuthKind,
    /// "Databases to show" on SQL stores: `None` for All, or the ticked
    /// names. "Only these" starts empty; a save refuses it until one is
    /// ticked.
    shown_schemas: Option<BTreeSet<String>>,
    /// The names "Only these" offers: the saved picks, and every schema the
    /// server listed. A pick stays in the list after it is unticked.
    schema_names: BTreeSet<String>,
    schema_search: Entity<InputState>,
    schema_load: SchemaLoad,
    name: Entity<InputState>,
    fields: HashMap<Field, Entity<InputState>>,
    ssh_fields: HashMap<SshField, Entity<InputState>>,
    footer: Footer,
    /// The field the last test or save stopped at; its message shows under
    /// it until the user edits the form.
    invalid: Option<Invalid>,
    /// Scrolls the form to the field in `invalid`.
    form_scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DialogEvent> for ConnectionDialog {}

/// Opens the dialog for a new connection (`editing` is `None`) or for a
/// saved one.
pub fn open_connection_dialog(
    state: AppState,
    editing: Option<ConnectionId>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ConnectionDialog> {
    let dialog = cx.new(|cx| ConnectionDialog::new(state, editing, window, cx));
    let content = dialog.clone();
    // The builder runs on every rebuild of the dialog layer; focus the name
    // only on the first.
    let first_build = std::cell::Cell::new(true);
    window.open_dialog(cx, move |surface, window, cx| {
        if first_build.replace(false) {
            let name = content.read(cx).name.clone();
            name.update(cx, |name, cx| name.focus(window, cx));
        }
        surface
            .w(px(780.))
            .p_0()
            .close_button(false)
            .on_ok({
                let content = content.clone();
                move |_, window, cx| {
                    content.update(cx, |dialog, cx| dialog.enter(window, cx));
                    false
                }
            })
            .child(content.clone())
    });
    dialog
}

impl ConnectionDialog {
    fn new(
        state: AppState,
        editing: Option<ConnectionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let saved = editing
            .as_ref()
            .and_then(|id| state.connections.read(cx).get(id).cloned());
        let has_saved_password = editing.as_ref().is_some_and(|id| {
            state
                .connections
                .read(cx)
                .password(id)
                .is_ok_and(|password| password.is_some())
        });
        let has_saved_ssh_secret = editing.as_ref().is_some_and(|id| {
            state
                .connections
                .read(cx)
                .ssh_secret(id)
                .is_ok_and(|secret| secret.is_some())
        });
        let kind = saved
            .as_ref()
            .map_or(StoreKind::Postgres, |saved| saved.config.kind());
        let draft = saved
            .as_ref()
            .map_or_else(Draft::default, |saved| Draft::from_config(&saved.config));
        let saved_ssh_auth = draft.ssh.enabled.then_some(draft.ssh.auth);
        let shown_schemas = saved.as_ref().and_then(|saved| match &saved.config {
            ConnectionConfig::Postgres(sql) | ConnectionConfig::MariaDb(sql) => {
                sql.shown_schemas.clone()
            }
            ConnectionConfig::Redis(_) | ConnectionConfig::S3(_) => None,
        });

        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("prod-postgres")
                .default_value(
                    saved
                        .as_ref()
                        .map_or("", |saved| saved.name.as_str())
                        .to_owned(),
                )
        });
        let mut fields = HashMap::new();
        for field in Field::ALL {
            let value = match field {
                Field::Port if saved.is_none() => kind
                    .default_port()
                    .map_or_else(String::new, |port| port.to_string()),
                _ => draft.get(field).to_owned(),
            };
            let placeholder = match field {
                Field::Password if has_saved_password => {
                    "Saved in the OS keychain. Type to replace it."
                }
                _ => field.placeholder(kind),
            };
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(field == Field::Password)
                    .default_value(value)
            });
            fields.insert(field, input);
        }

        let mut ssh_fields = HashMap::new();
        for field in SshField::ALL {
            let value = match field {
                SshField::Host => draft.ssh.host.clone(),
                SshField::Port => draft.ssh.port.clone(),
                SshField::User => draft.ssh.user.clone(),
                SshField::KeyPath => draft.ssh.key_path.clone(),
                SshField::Password | SshField::Passphrase => String::new(),
            };
            let placeholder = ssh_field_placeholder(field, has_saved_ssh_secret, saved_ssh_auth);
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(field.is_secret())
                    .default_value(value)
            });
            ssh_fields.insert(field, input);
        }

        let mut subscriptions = Vec::new();
        for input in fields.values().chain(ssh_fields.values()).chain([&name]) {
            subscriptions.push(cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.invalid.take().is_some() {
                    cx.notify();
                }
                if matches!(event, InputEvent::Change)
                    && matches!(
                        this.footer,
                        Footer::Passed(_) | Footer::Problem(_) | Footer::TrustHostKey(_)
                    )
                {
                    this.footer = Footer::Idle;
                    cx.notify();
                }
            }));
        }

        let schema_search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search")
                .clean_on_escape()
        });
        subscriptions.push(
            cx.subscribe(&schema_search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );

        Self {
            editing,
            has_saved_password,
            has_saved_ssh_secret,
            saved_ssh_auth,
            kind,
            color: saved
                .as_ref()
                .map_or(kind.default_color(), |saved| saved.color),
            icon: saved.as_ref().map_or(kind.default_icon().into(), |saved| {
                saved.icon.clone().into()
            }),
            production: saved.as_ref().is_some_and(|saved| saved.production),
            tls: draft.tls,
            redis_tls: draft.redis_tls,
            path_style: draft.path_style,
            ssh: draft.ssh.enabled,
            ssh_auth: draft.ssh.auth,
            schema_names: shown_schemas.clone().unwrap_or_default(),
            shown_schemas,
            schema_search,
            schema_load: SchemaLoad::NotLoaded,
            state,
            name,
            fields,
            ssh_fields,
            footer: Footer::Idle,
            invalid: None,
            form_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn value(&self, field: Field, cx: &App) -> String {
        self.fields[&field].read(cx).value().to_string()
    }

    fn ssh_value(&self, field: SshField, cx: &App) -> String {
        self.ssh_fields[&field].read(cx).value().to_string()
    }

    fn set_ssh_auth(&mut self, auth: SshAuthKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.ssh_auth == auth {
            return;
        }
        self.ssh_auth = auth;
        for field in [SshField::Password, SshField::Passphrase] {
            let placeholder =
                ssh_field_placeholder(field, self.has_saved_ssh_secret, self.saved_ssh_auth);
            self.ssh_fields[&field].update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
        if matches!(
            self.footer,
            Footer::Passed(_) | Footer::Problem(_) | Footer::TrustHostKey(_)
        ) {
            self.footer = Footer::Idle;
        }
        cx.notify();
    }

    /// Switches the store type. The port, icon and color follow the new type
    /// unless the user changed them.
    fn set_kind(&mut self, kind: StoreKind, window: &mut Window, cx: &mut Context<Self>) {
        let old = self.kind;
        if old == kind {
            return;
        }
        let port = self.value(Field::Port, cx);
        if port.trim().is_empty() || old.default_port().map(|p| p.to_string()) == Some(port) {
            let new_port = kind
                .default_port()
                .map_or_else(String::new, |port| port.to_string());
            self.fields[&Field::Port].update(cx, |input, cx| input.set_value(new_port, window, cx));
        }
        if self.icon.as_ref() == old.default_icon() {
            self.icon = kind.default_icon().into();
        }
        if self.color == old.default_color() {
            self.color = kind.default_color();
        }
        for field in Field::ALL {
            let placeholder = match field {
                Field::Password if self.has_saved_password => {
                    "Saved in the OS keychain. Type to replace it."
                }
                _ => field.placeholder(kind),
            };
            self.fields[&field].update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
        self.kind = kind;
        // Another store type has other schemas.
        self.shown_schemas = None;
        self.schema_names.clear();
        self.schema_load = SchemaLoad::NotLoaded;
        self.footer = Footer::Idle;
        self.invalid = None;
        cx.notify();
    }

    /// Switches "Databases to show" between All and Only these. Only these
    /// loads the server's list the first time.
    fn set_shown_only(&mut self, only: bool, window: &mut Window, cx: &mut Context<Self>) {
        if only == self.shown_schemas.is_some() {
            return;
        }
        self.shown_schemas = only.then(BTreeSet::new);
        self.invalid = None;
        if only && matches!(self.schema_load, SchemaLoad::NotLoaded) {
            self.load_schemas(window, cx);
        }
        cx.notify();
    }

    fn set_shown_schema(&mut self, name: &str, shown: bool, cx: &mut Context<Self>) {
        let Some(picked) = &mut self.shown_schemas else {
            return;
        };
        if shown {
            picked.insert(name.to_owned());
        } else {
            picked.remove(name);
        }
        self.invalid = None;
        cx.notify();
    }

    /// The names that the search box finds.
    fn listed_schemas(&self, cx: &App) -> Vec<String> {
        let wanted = self.schema_search.read(cx).value().trim().to_lowercase();
        self.schema_names
            .iter()
            .filter(|name| name.to_lowercase().contains(&wanted))
            .cloned()
            .collect()
    }

    /// Ticks the listed names, or unticks them. The ones that the search
    /// hides stay as they are.
    fn set_listed_schemas(&mut self, shown: bool, cx: &mut Context<Self>) {
        for name in self.listed_schemas(cx) {
            self.set_shown_schema(&name, shown, cx);
        }
    }

    /// Reads the server's schemas with the settings Test connection uses.
    fn load_schemas(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let CheckedConfig {
            config,
            password,
            ssh_secret,
        } = match self.checked_config(cx) {
            Ok(checked) => checked,
            Err(stop) => return self.stop(stop, window, cx),
        };
        let known_hosts = self.state.known_hosts.clone();
        let loading = krust_core::spawn(async move {
            let connected = connect(
                &config,
                password.as_ref(),
                ssh_secret.as_ref(),
                known_hosts.as_ref(),
            )
            .await?;
            let Session::Sql(driver) = &connected.session else {
                return Err(ConnectError::NotSql(config.kind()));
            };
            driver.schemas().await.map_err(ConnectError::Sql)
        });
        let task = cx.spawn(async move |this, cx| {
            let result = loading.await;
            this.update(cx, |this, cx| {
                this.schema_load = match result {
                    Ok(Ok(names)) => {
                        this.schema_names.extend(names);
                        SchemaLoad::Loaded
                    }
                    Ok(Err(ConnectError::Ssh(SshError::UnknownHostKey(key)))) => {
                        this.footer = Footer::TrustHostKey(key);
                        SchemaLoad::NotLoaded
                    }
                    Ok(Err(error)) => {
                        this.footer = Footer::Problem(error.to_string().into());
                        SchemaLoad::NotLoaded
                    }
                    Err(error) => {
                        this.footer =
                            Footer::Problem(format!("The list did not load: {error}").into());
                        SchemaLoad::NotLoaded
                    }
                };
                cx.notify();
            })
            .ok();
        });
        self.schema_load = SchemaLoad::Loading { _task: task };
        cx.notify();
    }

    fn draft(&self, cx: &App) -> Draft {
        let ssh = SshDraft {
            enabled: self.ssh,
            host: self.ssh_value(SshField::Host, cx),
            port: self.ssh_value(SshField::Port, cx),
            user: self.ssh_value(SshField::User, cx),
            auth: self.ssh_auth,
            key_path: self.ssh_value(SshField::KeyPath, cx),
        };
        let mut draft = Draft {
            tls: self.tls,
            redis_tls: self.redis_tls,
            path_style: self.path_style,
            ssh,
            ..Draft::default()
        };
        for field in Field::ALL {
            draft.set(field, self.value(field, cx));
        }
        draft
    }

    fn checked_config(&self, cx: &App) -> Result<CheckedConfig, Stop> {
        let config = self.draft(cx).config(self.kind)?;
        let typed = self.value(Field::Password, cx);
        let password = if !typed.is_empty() {
            Some(Secret::new(typed))
        } else if let Some(id) = &self.editing {
            self.state
                .connections
                .read(cx)
                .password(id)
                .map_err(|error| error.to_string())?
        } else {
            None
        };
        let ssh_secret_field = if self.ssh {
            match self.ssh_auth {
                SshAuthKind::Password => Some(SshField::Password),
                SshAuthKind::KeyFile => Some(SshField::Passphrase),
                SshAuthKind::Agent => None,
            }
        } else {
            None
        };
        let ssh_secret = match ssh_secret_field {
            None => None,
            Some(field) => {
                let typed = self.ssh_value(field, cx);
                if !typed.is_empty() {
                    Some(Secret::new(typed))
                } else if let Some(id) = &self.editing
                    && self.saved_ssh_auth == Some(self.ssh_auth)
                {
                    self.state
                        .connections
                        .read(cx)
                        .ssh_secret(id)
                        .map_err(|error| error.to_string())?
                } else {
                    None
                }
            }
        };
        Ok(CheckedConfig {
            config,
            password,
            ssh_secret,
        })
    }

    fn test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let CheckedConfig {
            config,
            password,
            ssh_secret,
        } = match self.checked_config(cx) {
            Ok(checked) => checked,
            Err(stop) => return self.stop(stop, window, cx),
        };
        self.invalid = None;
        let known_hosts = self.state.known_hosts.clone();
        let started = Instant::now();
        let opening = krust_core::spawn(async move {
            connect(
                &config,
                password.as_ref(),
                ssh_secret.as_ref(),
                known_hosts.as_ref(),
            )
            .await
            .map(|connected| connected.server)
        });
        let task = cx.spawn(async move |this, cx| {
            let result = opening.await;
            let elapsed = started.elapsed().as_millis();
            this.update(cx, |this, cx| {
                this.footer = match result {
                    Ok(Ok(server)) => {
                        Footer::Passed(format!("Connected · {server} · {elapsed} ms").into())
                    }
                    Ok(Err(ConnectError::Ssh(SshError::UnknownHostKey(key)))) => {
                        Footer::TrustHostKey(key)
                    }
                    Ok(Err(error)) => Footer::Problem(error.to_string().into()),
                    Err(error) => Footer::Problem(format!("The test stopped: {error}").into()),
                };
                cx.notify();
            })
            .ok();
        });
        self.footer = Footer::Testing { _task: task };
        cx.notify();
    }

    fn trust_host_key(&mut self, key: HostKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(known_hosts) = self
            .state
            .known_hosts
            .clone()
            .or_else(KnownHosts::default_path)
        else {
            return self.problem(
                format!("no home folder: set {KNOWN_HOSTS_ENV} to the path of a known_hosts file"),
                cx,
            );
        };
        match known_hosts.trust(&key) {
            Ok(()) => self.test(window, cx),
            Err(error) => self.problem(error.to_string(), cx),
        }
    }

    /// Enter in a field presses the primary button, "Save" or "Save and
    /// connect". In the search of Databases to show it does nothing, nor
    /// while the footer asks about something else. Elsewhere it goes on to
    /// what has the keyboard, such as a button.
    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused =
            |input: &Entity<InputState>| input.read(cx).focus_handle(cx).is_focused(window);
        let asks = matches!(self.footer, Footer::ConfirmDelete | Footer::TrustHostKey(_));
        let mut fields = self.fields.values().chain(self.ssh_fields.values());
        if focused(&self.name) || fields.any(focused) {
            if !asks {
                self.save(window, cx);
            }
        } else if !focused(&self.schema_search) {
            cx.propagate();
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = match form::name(&self.name.read(cx).value()) {
            Ok(name) => name,
            Err(invalid) => return self.stop(invalid.into(), window, cx),
        };
        let mut config = match self.checked_config(cx) {
            Ok(checked) => checked.config,
            Err(stop) => return self.stop(stop, window, cx),
        };
        let shown_schemas = match form::shown_schemas(self.kind, self.shown_schemas.as_ref()) {
            Ok(shown) => shown,
            Err(invalid) => return self.stop(invalid.into(), window, cx),
        };
        if let ConnectionConfig::Postgres(sql) | ConnectionConfig::MariaDb(sql) = &mut config {
            sql.shown_schemas = shown_schemas;
        }
        self.invalid = None;
        let connections = self.state.connections.clone();
        let id = match &self.editing {
            Some(id) => id.clone(),
            None => match connections.read(cx).new_id() {
                Ok(id) => id,
                Err(error) => return self.problem(error.to_string(), cx),
            },
        };
        let typed = self.value(Field::Password, cx);
        let password = match (typed.is_empty(), self.editing.is_some()) {
            (false, _) => PasswordChange::Set(Secret::new(typed)),
            (true, true) => PasswordChange::Keep,
            (true, false) => PasswordChange::Clear,
        };
        let ssh_secret_field = if self.ssh {
            match self.ssh_auth {
                SshAuthKind::Password => Some(SshField::Password),
                SshAuthKind::KeyFile => Some(SshField::Passphrase),
                SshAuthKind::Agent => None,
            }
        } else {
            None
        };
        let ssh_secret = match ssh_secret_field {
            None => PasswordChange::Clear,
            Some(field) => {
                let typed = self.ssh_value(field, cx);
                if !typed.is_empty() {
                    PasswordChange::Set(Secret::new(typed))
                } else if self.editing.is_some() && self.saved_ssh_auth == Some(self.ssh_auth) {
                    PasswordChange::Keep
                } else {
                    PasswordChange::Clear
                }
            }
        };
        let connection = Connection {
            id: id.clone(),
            name,
            color: self.color,
            icon: self.icon.to_string(),
            production: self.production,
            config,
        };
        match connections.update(cx, |connections, cx| {
            connections.save(connection, password, ssh_secret, cx)
        }) {
            Ok(()) => {
                window.close_dialog(cx);
                cx.emit(DialogEvent::Saved(id));
            }
            Err(error) => self.problem(error.to_string(), cx),
        }
    }

    pub fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.editing.clone() else {
            return;
        };
        let deleted = self
            .state
            .connections
            .update(cx, |connections, cx| connections.delete(&id, cx));
        match deleted {
            Ok(()) => {
                self.state
                    .sessions
                    .update(cx, |sessions, cx| sessions.close(&id, cx));
                window.close_dialog(cx);
                cx.emit(DialogEvent::Deleted(id));
            }
            Err(error) => self.problem(error.to_string(), cx),
        }
    }

    /// Scrolls the form to its "Databases to show" card, for the
    /// connection menu's "Databases to show…".
    pub fn reveal_shown_schemas(&mut self, cx: &mut Context<Self>) {
        self.form_scroll
            .scroll_to_item(self.form_child(Slot::ShownSchemas));
        cx.notify();
    }

    /// Shows a field's problem under it, scrolled into view and focused, or
    /// any other problem in the footer.
    fn stop(&mut self, stop: Stop, window: &mut Window, cx: &mut Context<Self>) {
        let invalid = match stop {
            Stop::Problem(problem) => return self.problem(problem, cx),
            Stop::Field(invalid) => invalid,
        };
        let input = match invalid.slot {
            Slot::Name => Some(&self.name),
            Slot::Field(field) => Some(&self.fields[&field]),
            Slot::Ssh(field) => Some(&self.ssh_fields[&field]),
            Slot::ShownSchemas => None,
        };
        if let Some(input) = input {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.form_scroll
            .scroll_to_item(self.form_child(invalid.slot));
        self.invalid = Some(invalid);
        self.footer = Footer::Idle;
        cx.notify();
    }

    /// The index of the form's child that holds `slot`; must follow the
    /// order of the children in `render_form`.
    fn form_child(&self, slot: Slot) -> usize {
        // Name, color, icon, then the CONNECTION heading.
        const FIRST_ROW: usize = 4;
        let rows = form::rows(self.kind);
        match slot {
            Slot::Name => 0,
            Slot::Field(field) => rows
                .iter()
                .position(|row| row.contains(&field))
                // The CA file sits in the TLS card, after the SSH card.
                .map_or(FIRST_ROW + rows.len() + 1, |row| FIRST_ROW + row),
            Slot::Ssh(_) => FIRST_ROW + rows.len(),
            // "Databases to show" follows the TLS card.
            Slot::ShownSchemas => FIRST_ROW + rows.len() + 2,
        }
    }

    /// The message to show under `slot`, if the last test or save stopped
    /// there.
    fn error_for(&self, slot: Slot) -> Option<&str> {
        self.invalid
            .as_ref()
            .filter(|invalid| invalid.slot == slot)
            .map(|invalid| invalid.message.as_str())
    }

    fn problem(&mut self, problem: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.footer = Footer::Problem(problem.into());
        cx.notify();
    }
}

impl Render for ConnectionDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
        let mono = cx.theme().mono_font_family.clone();
        let title = if self.editing.is_some() {
            "Edit connection"
        } else {
            "New connection"
        };
        let trust_key = match &self.footer {
            Footer::TrustHostKey(key) => Some(key.clone()),
            _ => None,
        };
        let body_height = if trust_key.is_some() {
            px(450.)
        } else {
            px(560.)
        };
        let known_hosts_path = self
            .state
            .known_hosts
            .as_ref()
            .map(|known_hosts| known_hosts.path().to_path_buf());
        v_flex()
            .id("connection-dialog")
            .w_full()
            .text_color(palette.text)
            .child(
                h_flex()
                    .px_5()
                    .h(px(48.))
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        Label::new(title)
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.muted)
                            .mr_3()
                            .child("Esc"),
                    )
                    .child(
                        Button::new("dialog-close")
                            .ghost()
                            .xsmall()
                            .icon(lucide("x"))
                            .tooltip("Close")
                            .accessibility_label("Close")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
            .child(
                h_flex()
                    .h(body_height)
                    .items_start()
                    .child(self.render_kinds(&palette, cx))
                    .child(self.render_form(&palette, cx)),
            )
            .when_some(trust_key, |dialog, key| {
                let trust_key = key.clone();
                dialog.child(host_key::render_inline_prompt(
                    &key,
                    known_hosts_path.as_deref(),
                    &palette,
                    mono,
                    cx.listener(|this, _, _, cx| {
                        this.footer = Footer::Idle;
                        cx.notify();
                    }),
                    cx.listener(move |this, _, window, cx| {
                        this.trust_host_key(trust_key.clone(), window, cx)
                    }),
                ))
            })
            .child(self.render_footer(&palette, cx))
    }
}

impl ConnectionDialog {
    fn render_kinds(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let subtitle = |kind: StoreKind| match kind {
            StoreKind::Postgres => "9.6 – 17",
            StoreKind::MariaDb => "10.5+ / 8.0+",
            StoreKind::Redis => "6 – 7.4",
            StoreKind::S3 => "AWS, R2, MinIO",
        };
        let name = |kind: StoreKind| match kind {
            StoreKind::Postgres => "PostgreSQL",
            StoreKind::MariaDb => "MariaDB / MySQL",
            StoreKind::Redis => "Redis",
            StoreKind::S3 => "S3-compatible",
        };
        v_flex()
            // Wide enough for "MariaDB / MySQL" beside a "Soon" tag.
            .w(px(224.))
            .flex_none()
            .h_full()
            .p_2()
            .gap_1()
            .border_r_1()
            .border_color(palette.border)
            .child(
                div()
                    .px_2()
                    .pt_2()
                    .pb_1()
                    .text_size(px(11.))
                    .text_color(palette.muted)
                    .child("TYPE"),
            )
            .children(StoreKind::ALL.into_iter().map(|kind| {
                let selected = kind == self.kind;
                let id = SharedString::from(format!(
                    "kind-{}",
                    name(kind).to_lowercase().replace([' ', '/'], "")
                ));
                h_flex()
                    .id(id)
                    .test_support()
                    .role(Role::RadioButton)
                    .aria_label(name(kind))
                    .aria_selected(selected)
                    .gap_2()
                    .px_2()
                    .py_2()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if selected {
                        palette.border
                    } else {
                        transparent_black()
                    })
                    .when(selected, |row| row.bg(palette.elevated))
                    .hover(|row| row.bg(palette.elevated))
                    .child(
                        div()
                            .size(px(24.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .bg(palette.panel)
                            .child(
                                lucide(kind.default_icon())
                                    .size(px(15.))
                                    .text_color(connection_color(kind.default_color())),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .whitespace_nowrap()
                                    .child(name(kind)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.muted)
                                    .child(subtitle(kind)),
                            ),
                    )
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.set_kind(kind, window, cx)),
                    )
            }))
    }

    fn render_form(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = connection_color(self.color);
        v_flex()
            .id("connection-form")
            .test_support()
            .flex_1()
            // Shrink to the dialog instead of growing to the widest text.
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.form_scroll)
            .px_5()
            .py_4()
            .gap_4()
            // Name, with the icon it will carry.
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(
                        div()
                            .mt(px(20.))
                            .size(px(32.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(palette.border)
                            .bg(palette.elevated)
                            .child(lucide(&self.icon).size(px(16.)).text_color(accent)),
                    )
                    .child(field_block(
                        "Name",
                        Input::new(&self.name).id("field-name").aria_label("Name"),
                        self.error_for(Slot::Name),
                        palette,
                    )),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(row_label("Color", palette))
                    .children(ColorPreset::ALL.into_iter().map(|color| {
                        let selected = color == self.color;
                        div()
                            .id(SharedString::from(
                                format!("color-{color:?}").to_lowercase(),
                            ))
                            .test_support()
                            .role(Role::RadioButton)
                            .aria_label(format!("{color:?}"))
                            .aria_selected(selected)
                            .size(px(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .cursor_pointer()
                            .border_2()
                            .border_color(if selected {
                                palette.text
                            } else {
                                transparent_black()
                            })
                            .child(
                                div()
                                    .size(px(12.))
                                    .rounded_full()
                                    .bg(connection_color(color)),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.color = color;
                                cx.notify();
                            }))
                    })),
            )
            .child(h_flex().gap_1().child(row_label("Icon", palette)).children(
                ICONS.into_iter().map(|icon| {
                    let selected = self.icon.as_ref() == icon;
                    div()
                        .id(SharedString::from(format!("icon-{icon}")))
                        .test_support()
                        .role(Role::RadioButton)
                        .aria_label(icon)
                        .aria_selected(selected)
                        .size(px(28.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .border_1()
                        .border_color(if selected {
                            accent
                        } else {
                            transparent_black()
                        })
                        .when(selected, |cell| cell.bg(palette.elevated))
                        .hover(|cell| cell.bg(palette.elevated))
                        .child(lucide(icon).size(px(15.)).text_color(if selected {
                            accent
                        } else {
                            palette.muted
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.icon = icon.into();
                            cx.notify();
                        }))
                }),
            ))
            .child(section_heading("CONNECTION", palette))
            .children(form::rows(self.kind).iter().map(|row| {
                h_flex()
                    .gap_3()
                    .items_start()
                    .children(row.iter().map(|&field| {
                        let mut input = Input::new(&self.fields[&field])
                            .id(field.id())
                            .aria_label(field.label(self.kind));
                        if field == Field::Password {
                            input = input.mask_toggle();
                        }
                        let block = field_block(
                            field.label(self.kind),
                            input,
                            self.error_for(Slot::Field(field)),
                            palette,
                        );
                        let block = if field.is_narrow() {
                            div().w(px(120.)).child(block)
                        } else {
                            div().flex_1().min_w_0().child(block)
                        };
                        block.when(field == Field::Password, |block| {
                            block.child(
                                div()
                                    .mt_1()
                                    .text_size(px(11.))
                                    .text_color(palette.muted)
                                    .child("Stored in the OS keychain, never in the config file."),
                            )
                        })
                    }))
            }))
            .child(self.render_ssh(palette, cx))
            .child(self.render_transport(palette, cx))
            .when(
                matches!(self.kind, StoreKind::Postgres | StoreKind::MariaDb),
                |form| form.child(self.render_shown_schemas(palette, cx)),
            )
            .child(card(
                "production",
                lucide("flag").text_color(palette.danger),
                "Production",
                "Red tag everywhere. Asks before deletes, restores and other risky changes.",
                Switch::new("production-switch")
                    .checked(self.production)
                    .color(palette.danger)
                    .accessibility_label("Production")
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.production = *checked;
                        cx.notify();
                    }))
                    .into_any_element(),
                palette,
            ))
    }

    fn render_ssh(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        card(
            "ssh",
            lucide("lock").text_color(palette.muted),
            "Connect through SSH",
            "Reach a database that is only open inside a private network.",
            Switch::new("ssh-switch")
                .checked(self.ssh)
                .accessibility_label("Connect through SSH")
                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                    this.ssh = *checked;
                    this.footer = Footer::Idle;
                    cx.notify();
                }))
                .into_any_element(),
            palette,
        )
        .when(self.ssh, |card| {
            card.child(ssh_form::render_fields(
                self.ssh_auth,
                &self.ssh_fields,
                self.invalid.as_ref(),
                palette,
                move |auth, window, cx| {
                    this.update(cx, |this, cx| this.set_ssh_auth(auth, window, cx))
                        .ok();
                },
            ))
        })
    }

    /// TLS for SQL and Redis, path-style addressing for S3.
    fn render_transport(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        match self.kind {
            StoreKind::Postgres | StoreKind::MariaDb => {
                let modes = [
                    (TlsMode::Disable, "Off", "tls-off"),
                    (TlsMode::Prefer, "If available", "tls-prefer"),
                    (TlsMode::Require, "Required", "tls-require"),
                    (TlsMode::VerifyFull, "Verify", "tls-verify"),
                ];
                let control = segmented(
                    modes.into_iter().map(|(mode, label, id)| {
                        (
                            id,
                            label,
                            mode == self.tls,
                            cx.listener(
                                move |this: &mut Self,
                                      _: &ClickEvent,
                                      _: &mut Window,
                                      cx: &mut Context<Self>| {
                                    this.tls = mode;
                                    cx.notify();
                                },
                            ),
                        )
                    }),
                    palette,
                );
                card(
                    "tls",
                    lucide("shield").text_color(palette.muted),
                    "Encryption (TLS)",
                    "Encrypts traffic to the server. Verify also checks the server's \
                     certificate and host name.",
                    control.into_any_element(),
                    palette,
                )
                .when(self.tls == TlsMode::VerifyFull, |card| {
                    let field = Field::CaFile;
                    card.child(
                        div()
                            .pt_3()
                            .child(field_block(
                                field.label(self.kind),
                                Input::new(&self.fields[&field])
                                    .id(field.id())
                                    .aria_label(field.label(self.kind)),
                                self.error_for(Slot::Field(field)),
                                palette,
                            ))
                            .child(
                                div()
                                    .mt_1()
                                    .text_size(px(11.))
                                    .text_color(palette.muted)
                                    .child(
                                        "Optional: a PEM file of the authorities to trust. \
                                         Empty trusts the system's roots.",
                                    ),
                            ),
                    )
                })
                .into_any_element()
            }
            StoreKind::Redis => card(
                "tls",
                lucide("shield").text_color(palette.muted),
                "Encryption (TLS)",
                "Encrypts traffic to the server.",
                Switch::new("redis-tls-switch")
                    .checked(self.redis_tls)
                    .accessibility_label("Encryption (TLS)")
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.redis_tls = *checked;
                        cx.notify();
                    }))
                    .into_any_element(),
                palette,
            )
            .into_any_element(),
            StoreKind::S3 => card(
                "path-style",
                lucide("folder-tree").text_color(palette.muted),
                "Path-style addressing",
                "Address buckets as endpoint/bucket. MinIO needs this.",
                Switch::new("path-style-switch")
                    .checked(self.path_style)
                    .accessibility_label("Path-style addressing")
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.path_style = *checked;
                        cx.notify();
                    }))
                    .into_any_element(),
                palette,
            )
            .into_any_element(),
        }
    }

    /// "Databases to show" ("Schemas to show" on Postgres): All, or Only
    /// these with a checkbox per schema on the server.
    fn render_shown_schemas(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, description, noun) = match self.kind {
            StoreKind::MariaDb => (
                "Databases to show",
                "The sidebar lists only the databases you pick.",
                "databases",
            ),
            _ => (
                "Schemas to show",
                "The sidebar lists only the schemas you pick.",
                "schemas",
            ),
        };
        let control = segmented(
            [
                ("shown-schemas-all", "All", false),
                ("shown-schemas-only", "Only these", true),
            ]
            .into_iter()
            .map(|(id, label, only)| {
                (
                    id,
                    label,
                    only == self.shown_schemas.is_some(),
                    cx.listener(
                        move |this: &mut Self,
                              _: &ClickEvent,
                              window: &mut Window,
                              cx: &mut Context<Self>| {
                            this.set_shown_only(only, window, cx)
                        },
                    ),
                )
            }),
            palette,
        );
        let shown_card = card(
            "shown-schemas",
            lucide("list-filter").text_color(palette.muted),
            title,
            description,
            control.into_any_element(),
            palette,
        );
        let Some(picked) = &self.shown_schemas else {
            return shown_card;
        };
        let status = match &self.schema_load {
            SchemaLoad::NotLoaded => format!("Load the server's {noun} to pick from."),
            SchemaLoad::Loading { .. } => format!("Loading {noun}…"),
            SchemaLoad::Loaded => format!("Tick the {noun} to show."),
        };
        let loading = matches!(self.schema_load, SchemaLoad::Loading { .. });
        let loaded = matches!(self.schema_load, SchemaLoad::Loaded);
        shown_card.child(
            v_flex()
                .pt_3()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .id("shown-schemas-status")
                                .test_support()
                                .role(Role::Status)
                                .aria_label(SharedString::from(status.clone()))
                                .flex_1()
                                .text_size(px(11.))
                                .text_color(palette.muted)
                                .child(status),
                        )
                        .child(
                            Button::new("shown-schemas-load")
                                .label(if loaded { "Reload list" } else { "Load list" })
                                .icon(lucide("refresh-cw"))
                                .xsmall()
                                .ghost()
                                .disabled(loading)
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.load_schemas(window, cx)
                                    }),
                                ),
                        ),
                )
                .when(!self.schema_names.is_empty(), |body| {
                    let listed = self.listed_schemas(cx);
                    let count = SharedString::from(format!(
                        "{} of {} shown",
                        picked.len(),
                        self.schema_names.len()
                    ));
                    body.child(
                        Input::new(&self.schema_search)
                            .id("shown-schemas-search")
                            .small()
                            .suffix(
                                div()
                                    .id("shown-schemas-count")
                                    .test_support()
                                    .role(Role::Status)
                                    .aria_label(count.clone())
                                    .text_size(px(11.))
                                    .text_color(palette.muted)
                                    .child(count),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("shown-schemas-list")
                            .test_support()
                            .max_h(px(196.))
                            .overflow_y_scroll()
                            .gap_1()
                            .when(listed.is_empty(), |list| {
                                list.child(Label::new("No matches").text_color(palette.muted))
                            })
                            .children(listed.iter().map(|name| {
                                let owned = name.clone();
                                Checkbox::new(SharedString::from(format!("shown-schema:{name}")))
                                    .checked(picked.contains(name))
                                    .label(name.clone())
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        this.set_shown_schema(&owned, *checked, cx)
                                    }))
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("shown-schemas-select-all")
                                    .ghost()
                                    .xsmall()
                                    .label(format!("Select all {}", listed.len()))
                                    .disabled(listed.iter().all(|name| picked.contains(name)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_listed_schemas(true, cx)
                                    })),
                            )
                            .child(
                                Button::new("shown-schemas-clear")
                                    .ghost()
                                    .xsmall()
                                    .label("Clear")
                                    .disabled(!listed.iter().any(|name| picked.contains(name)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_listed_schemas(false, cx)
                                    })),
                            ),
                    )
                })
                .when_some(self.error_for(Slot::ShownSchemas), |body, error| {
                    body.child(field_error(error, palette))
                }),
        )
    }

    fn render_footer(&self, palette: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let (status, color, icon): (SharedString, Hsla, Option<&str>) = match &self.footer {
            Footer::Idle => ("".into(), palette.muted, None),
            Footer::Testing { .. } => ("Testing…".into(), palette.muted, Some("loader")),
            Footer::Passed(text) => (text.clone(), palette.success, Some("check")),
            Footer::Problem(text) => (text.clone(), palette.danger, Some("circle-alert")),
            Footer::TrustHostKey(_) => (
                "Trust the SSH host key above to continue.".into(),
                palette.warning,
                Some("shield-alert"),
            ),
            Footer::ConfirmDelete => (
                "Delete this connection and its saved password?".into(),
                palette.danger,
                None,
            ),
        };
        let confirming = matches!(self.footer, Footer::ConfirmDelete);
        let quiet = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(palette.muted)
            .hover(palette.hover)
            .hover_foreground(palette.danger)
            .active(palette.elevated);
        h_flex()
            .px_5()
            .py_3()
            .min_h(px(56.))
            .gap_2()
            .border_t_1()
            .border_color(palette.border)
            .child(
                // Long errors wrap instead of being cut off; very long ones
                // scroll.
                h_flex()
                    .id("footer-status")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .flex_1()
                    .min_w_0()
                    .max_h(px(96.))
                    .overflow_y_scroll()
                    .items_start()
                    .gap_2()
                    .text_size(px(12.))
                    .text_color(color)
                    .when_some(icon, |row, icon| {
                        row.child(lucide(icon).size(px(14.)).flex_none().mt(px(2.)))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(status).text_color(color)),
                    ),
            )
            .when(confirming, |footer| {
                footer
                    .child(
                        Button::new("delete-keep")
                            .label("Keep")
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.footer = Footer::Idle;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("delete-confirm")
                            .label("Delete")
                            .danger()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(id) = this.editing.clone() {
                                    cx.emit(DialogEvent::Delete(id));
                                }
                            })),
                    )
            })
            .when(!confirming, |footer| {
                footer
                    .when(self.editing.is_some(), |footer| {
                        footer.child(
                            Button::new("delete")
                                .label("Delete")
                                .small()
                                .custom(quiet)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.footer = Footer::ConfirmDelete;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new("test")
                            .label("Test connection")
                            .small()
                            .disabled(matches!(self.footer, Footer::Testing { .. }))
                            .on_click(cx.listener(|this, _, window, cx| this.test(window, cx))),
                    )
                    .child(
                        Button::new("cancel")
                            .label("Cancel")
                            .small()
                            .ghost()
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("save")
                            .label(if self.editing.is_some() {
                                "Save"
                            } else {
                                "Save and connect"
                            })
                            .small()
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    )
            })
    }
}

fn row_label(text: &'static str, palette: &Palette) -> Div {
    div()
        .w(px(44.))
        .text_size(px(12.))
        .text_color(palette.muted)
        .child(text)
}

fn section_heading(text: &'static str, palette: &Palette) -> Div {
    div()
        .text_size(px(11.))
        .text_color(palette.muted)
        .child(text)
}

fn ssh_field_placeholder(
    field: SshField,
    has_saved_ssh_secret: bool,
    saved_ssh_auth: Option<SshAuthKind>,
) -> &'static str {
    match field {
        SshField::Password
            if has_saved_ssh_secret && saved_ssh_auth == Some(SshAuthKind::Password) =>
        {
            "Saved in the OS keychain. Type to replace it."
        }
        SshField::Passphrase
            if has_saved_ssh_secret && saved_ssh_auth == Some(SshAuthKind::KeyFile) =>
        {
            "Saved in the OS keychain. Type to replace it."
        }
        _ => field.placeholder(),
    }
}

/// A label above an input, and the input's problem, if any, below it.
pub(super) fn field_block(
    label: &'static str,
    input: impl IntoElement,
    error: Option<&str>,
    palette: &Palette,
) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_size(px(12.))
                .text_color(palette.muted)
                .child(label),
        )
        .child(input)
        .when_some(error, |block, error| {
            block.child(field_error(error, palette))
        })
}

/// A field's problem, shown under it.
fn field_error(error: &str, palette: &Palette) -> impl IntoElement {
    div()
        .id("field-error")
        .test_support()
        .role(Role::Alert)
        .aria_label(SharedString::from(error.to_owned()))
        .text_size(px(11.))
        .child(Label::new(error.to_owned()).text_color(palette.danger))
}

/// A bordered row with an icon, a title, a description, and a control on the
/// right. Extra children go below.
fn card(
    id: &'static str,
    icon: gpui_kit::component::Icon,
    title: &'static str,
    description: &'static str,
    control: AnyElement,
    palette: &Palette,
) -> Stateful<Div> {
    v_flex()
        .id(id)
        .px_4()
        .py_3()
        .rounded(px(8.))
        .border_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .gap_3()
                .child(icon.size(px(16.)))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_size(px(13.)).child(title))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.muted)
                                .child(description),
                        ),
                )
                .child(control),
        )
}

/// A row of mutually exclusive options.
pub(super) fn segmented(
    options: impl Iterator<
        Item = (
            &'static str,
            &'static str,
            bool,
            impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        ),
    >,
    palette: &Palette,
) -> impl IntoElement {
    h_flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border)
        .children(options.map(|(id, label, selected, on_click)| {
            div()
                .id(id)
                .test_support()
                .role(Role::RadioButton)
                .aria_label(label)
                .aria_selected(selected)
                .px_2()
                .py(px(3.))
                .rounded(px(4.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(if selected {
                    palette.text
                } else {
                    palette.muted
                })
                .when(selected, |option| option.bg(palette.elevated))
                .hover(|option| option.text_color(palette.text))
                .child(label)
                .on_click(on_click)
        }))
}
