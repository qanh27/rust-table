//! The editable connection form. Text lives in inputs; popups and checkboxes write
//! the [`ConnectionForm`] model directly; Save reads the inputs into the
//! model and asks it to check and build the config.

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::input::InputEvent;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

use rt_core::{
    DbError, Engine, EnvTag, MEMORY, SafeMode, SecretRef, ServerInfo, SshError, TlsMode,
};
use rt_service::SecretFor;

use crate::backend::Backend;
use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::form::{Cell, checkbox, field, grid, section};
use crate::components::{ButtonKind, button, env_plate, note, popup};
use crate::model::connections::connect_result::{self, Note};
use crate::model::connections::connection_form::{
    ConnectionForm, Field, FieldError, Saved, SshLogin,
};
use crate::model::connections::connection_list::safe_mode_label;
use crate::shell::actions::{Cancel, Confirm, Connect, FORM, SaveConnection, TestConnection};
use crate::shell::fonts;
use crate::shell::theme::{Palette, Theme, color, metrics, radius, type_scale};

/// What the form tells the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormEvent {
    Cancelled,
    /// Checked and ready to store; `connect` when Connect was pressed.
    Saved {
        saved: Box<Saved>,
        connect: bool,
    },
}

/// The text fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Text {
    Url,
    Name,
    Group,
    Host,
    Port,
    Socket,
    File,
    User,
    Password,
    Database,
    CaFile,
    ClientCert,
    ClientKey,
    SshHost,
    SshPort,
    SshUser,
    SshKey,
    SshPassword,
    StartupSql,
}

const TEXTS: [Text; 19] = [
    Text::Url,
    Text::Name,
    Text::Group,
    Text::Host,
    Text::Port,
    Text::Socket,
    Text::File,
    Text::User,
    Text::Password,
    Text::Database,
    Text::CaFile,
    Text::ClientCert,
    Text::ClientKey,
    Text::SshHost,
    Text::SshPort,
    Text::SshUser,
    Text::SshKey,
    Text::SshPassword,
    Text::StartupSql,
];

/// A popup's option: what it shows, whether it is the current one, and
/// what picking it does to the form.
type MenuOption = (AnyElement, bool, Box<dyn Fn(&mut FormView)>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Popup {
    Engine,
    Env,
    SafeMode,
    Secret,
    Tls,
    SshLogin,
    SshSecret,
}

pub struct FormView {
    form: ConnectionForm,
    /// Editing a saved connection (its name is the heading).
    existing: bool,
    inputs: HashMap<Text, Entity<InputState>>,
    errors: Vec<FieldError>,
    url_error: Option<String>,
    open: Option<Popup>,
    focus: FocusHandle,
    /// A Test is running.
    testing: bool,
    /// The last Test's result.
    note: Option<Note>,
    /// An unknown SSH host key, asked about in a sheet.
    trust: Option<UnknownHost>,
    sheet_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

/// `SshError::UnknownHost`'s fields.
struct UnknownHost {
    host: String,
    port: u16,
    fingerprint: String,
    key: String,
}

impl UnknownHost {
    fn error(&self) -> DbError {
        DbError::Ssh(SshError::UnknownHost {
            host: self.host.clone(),
            port: self.port,
            fingerprint: self.fingerprint.clone(),
            key: self.key.clone(),
        })
    }
}

impl EventEmitter<FormEvent> for FormView {}

impl FormView {
    pub fn new(
        form: ConnectionForm,
        existing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut inputs = HashMap::new();
        for t in TEXTS {
            let placeholder = match t {
                Text::Url => "Paste a URL: postgres://user@host:5432/db",
                Text::Group => "No group",
                Text::Password | Text::SshPassword if existing => "••••••••",
                Text::Database => "Server default",
                Text::File => "/path/to/database.sqlite",
                _ => "",
            };
            let masked = matches!(t, Text::Password | Text::SshPassword);
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(masked)
                    .default_value(text_of(&form, t))
            });
            inputs.insert(t, input);
        }
        let mut subscriptions = Vec::new();
        if let Some(url) = inputs.get(&Text::Url).cloned() {
            subscriptions.push(cx.subscribe_in(&url, window, Self::on_url));
        }
        let focus = cx.focus_handle();
        let this = FormView {
            form,
            existing,
            inputs,
            errors: Vec::new(),
            url_error: None,
            open: None,
            focus,
            testing: false,
            note: None,
            trust: None,
            sheet_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.sync_disabled(cx);
        let first = if existing { Text::Name } else { Text::Url };
        this.focus_text(first, window, cx);
        this
    }

    /// The model with the inputs' current text.
    pub fn form(&self, cx: &App) -> ConnectionForm {
        let mut f = self.form.clone();
        for t in TEXTS {
            if let Some(input) = self.inputs.get(&t) {
                set_text(&mut f, t, input.read(cx).value().to_string());
            }
        }
        f
    }

    /// Types into a field (snapshots and tests; the keyboard does the same).
    pub fn type_text(
        &mut self,
        field: Field,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = match field {
            Field::Name => Text::Name,
            Field::Host => Text::Host,
            Field::Port => Text::Port,
            Field::Socket => Text::Socket,
            Field::File => Text::File,
            Field::SshHost => Text::SshHost,
            Field::SshPort => Text::SshPort,
            Field::SshKey | Field::SshLogin => Text::SshKey,
        };
        self.set_input(t, text.to_string(), window, cx);
    }

    /// Pastes a URL into the URL field.
    pub fn paste_url(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.set_input(Text::Url, url.to_string(), window, cx);
        self.apply_url(true, window, cx);
    }

    fn set_input(&mut self, t: Text, value: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.inputs.get(&t) {
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
    }

    fn focus_text(&self, t: Text, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.inputs.get(&t) {
            input.update(cx, |s, cx| s.focus(window, cx));
        }
    }

    /// Model → inputs, after a popup or URL changed the model.
    fn push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for t in TEXTS {
            if t == Text::Url {
                continue;
            }
            let value = text_of(&self.form, t);
            if let Some(input) = self.inputs.get(&t)
                && input.read(cx).value().as_ref() != value
            {
                input.update(cx, |s, cx| s.set_value(value, window, cx));
            }
        }
        self.sync_disabled(cx);
    }

    fn sync_disabled(&self, cx: &mut Context<Self>) {
        let disabled = [
            (Text::Password, self.form.secret != SecretRef::Keychain),
            (
                Text::SshPassword,
                self.form.ssh_secret != SecretRef::Keychain,
            ),
        ];
        for (t, off) in disabled {
            if let Some(input) = self.inputs.get(&t) {
                input.update(cx, |s, cx| s.set_disabled(off, cx));
            }
        }
    }

    fn on_url(
        &mut self,
        _: &Entity<InputState>,
        ev: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            InputEvent::Change => self.apply_url(false, window, cx),
            InputEvent::PressEnter { .. } => self.apply_url(true, window, cx),
            _ => {}
        }
    }

    /// Fills the form from the URL field. While typing, only a URL that reads
    /// is applied; ↵ also reports why one doesn't.
    fn apply_url(&mut self, explain: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self
            .inputs
            .get(&Text::Url)
            .map(|i| i.read(cx).value().to_string())
        else {
            return;
        };
        if text.trim().is_empty() {
            self.url_error = None;
            cx.notify();
            return;
        }
        match rt_core::url::parse(&text) {
            Ok(parts) => {
                self.form = self.form(cx);
                self.form.apply_url(parts);
                self.url_error = None;
                self.push(window, cx);
            }
            Err(e) if explain => self.url_error = Some(e.to_string()),
            Err(_) => {}
        }
        cx.notify();
    }

    fn submit(&mut self, connect: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(saved) = self.checked(window, cx) {
            cx.emit(FormEvent::Saved {
                saved: Box::new(saved),
                connect,
            });
        }
    }

    /// The form as a connection, or its errors shown (the first focused).
    fn checked(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Saved> {
        self.form = self.form(cx);
        cx.notify();
        match self.form.save() {
            Ok(saved) => {
                self.errors.clear();
                Some(saved)
            }
            Err(errors) => {
                if let Some(first) = errors.first() {
                    let t = match first.field {
                        Field::Name => Text::Name,
                        Field::Host => Text::Host,
                        Field::Port => Text::Port,
                        Field::Socket => Text::Socket,
                        Field::File => Text::File,
                        Field::SshHost => Text::SshHost,
                        Field::SshPort => Text::SshPort,
                        Field::SshKey | Field::SshLogin => Text::SshKey,
                    };
                    self.focus_text(t, window, cx);
                }
                self.errors = errors;
                None
            }
        }
    }

    /// Test: connects with the form as it is (passwords typed but
    /// not saved included), runs the ping and closes; the result is the note.
    fn test(&mut self, _: &TestConnection, window: &mut Window, cx: &mut Context<Self>) {
        if self.testing {
            return;
        }
        let Some(saved) = self.checked(window, cx) else {
            return;
        };
        let Some(backend) = cx.try_global::<Backend>() else {
            self.note = Some(Note::Failed {
                title: "Can't test here.".into(),
                hint: "The session service didn't start.".into(),
                detail: None,
            });
            return;
        };
        let (id, tunnel) = (saved.config.id, saved.config.ssh.is_some());
        if let Some(secrets) = &backend.secrets {
            if let Some(p) = saved.password {
                secrets.hold(id, SecretFor::Database, p);
            }
            if let Some(p) = saved.ssh_password {
                secrets.hold(id, SecretFor::Ssh, p);
            }
        }
        let held = backend.secrets.clone();
        let check = backend.check(saved.config);
        self.testing = true;
        self.note = None;
        cx.spawn_in(window, async move |this, cx| {
            let result = check.await;
            // Let go of the typed secrets even when the form has gone
            // (cancelled while testing): held, they would be what every
            // later Connect used, over the Keychain and "Ask every time".
            if let Some(secrets) = held {
                secrets.unhold(id);
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_test(
                    result.map(|(server, took)| (server, took, tunnel)),
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    /// Shows a Test's outcome: the note, or the trust sheet for a new SSH
    /// host (snapshots call it directly).
    pub fn finish_test(
        &mut self,
        result: Result<(ServerInfo, Duration, bool), DbError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.testing = false;
        self.note = match result {
            Ok((server, took, tunnel)) => Some(connect_result::connected(&server, took, tunnel)),
            Err(DbError::Ssh(SshError::UnknownHost {
                host,
                port,
                fingerprint,
                key,
            })) => {
                self.trust = Some(UnknownHost {
                    host,
                    port,
                    fingerprint,
                    key,
                });
                self.sheet_focus.focus(window, cx);
                None
            }
            Err(e) => Some(connect_result::failed(&e)),
        };
        cx.notify();
    }

    /// Test, as the button does (tests).
    pub fn press_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.test(&TestConnection, window, cx);
    }

    pub fn note(&self) -> Option<&Note> {
        self.note.as_ref()
    }

    pub fn testing(&self) -> bool {
        self.testing
    }

    /// The fingerprint the trust sheet shows, while it is open.
    pub fn asking_trust(&self) -> Option<&str> {
        self.trust.as_ref().map(|t| t.fingerprint.as_str())
    }

    /// Trust and test: records the key, then tests again.
    fn trust_action(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.trust.take() else {
            return;
        };
        self.focus.focus(window, cx);
        let trusted = cx
            .try_global::<Backend>()
            .map(|b| b.drivers.trust_host(&t.host, t.port, &t.key));
        match trusted {
            Some(Ok(())) => self.test(&TestConnection, window, cx),
            Some(Err(e)) => self.note = Some(connect_result::failed(&e)),
            None => {}
        }
        cx.notify();
    }

    /// Save, as the button does (snapshots and tests).
    pub fn press_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(false, window, cx);
    }

    pub fn errors(&self) -> &[FieldError] {
        &self.errors
    }

    fn save_action(&mut self, _: &SaveConnection, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(false, window, cx);
    }

    fn connect_action(&mut self, _: &Connect, window: &mut Window, cx: &mut Context<Self>) {
        self.submit(true, window, cx);
    }

    fn cancel_action(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.trust.take() {
            self.note = Some(connect_result::failed(&t.error()));
            self.focus.focus(window, cx);
            cx.notify();
        } else if self.open.take().is_some() {
            cx.notify();
        } else {
            cx.emit(FormEvent::Cancelled);
        }
    }

    fn choose_file(&mut self, t: Text, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.set_input(t, path.display().to_string(), window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // Drawing.

    fn error(&self, f: Field) -> Option<&'static str> {
        self.errors.iter().find(|e| e.field == f).map(|e| e.message)
    }

    fn text(&self, t: Text, bad: Option<&'static str>, p: &Palette) -> Div {
        let input = self.inputs.get(&t).cloned();
        field(p)
            .when(bad.is_some(), |d| d.border_color(color(p.err)))
            .when(t == Text::StartupSql, |d| {
                d.font(fonts::mono(FontWeight::NORMAL))
            })
            .when_some(input, |d, input| {
                d.child(Input::new(&input).appearance(false).with_size(Size::XSmall))
            })
    }

    fn text_cell(&self, label: &str, t: Text, f: Option<Field>, p: &Palette) -> Cell {
        let bad = f.and_then(|f| self.error(f));
        Cell::new(label.to_string(), self.text(t, bad, p)).error(bad)
    }

    fn file_cell(
        &self,
        label: &str,
        t: Text,
        f: Option<Field>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Cell {
        let bad = f.and_then(|f| self.error(f));
        let field = self.text(t, bad, p).child(
            div()
                .id(SharedString::from(format!("choose-{t:?}")))
                .flex_none()
                .text_color(color(p.muted))
                .cursor_pointer()
                .child("Choose…")
                .on_click(cx.listener(move |this, _, window, cx| this.choose_file(t, window, cx))),
        );
        Cell::new(label.to_string(), field).error(bad)
    }

    /// A popup field (`components::popup`) and, when open, its menu.
    fn popup(
        &self,
        which: Popup,
        current: AnyElement,
        options: Vec<MenuOption>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let choices = self.choices(options);
        let steps = popup::steps(&choices, cx);
        let menu = (self.open == Some(which))
            .then(|| popup::menu(choices, |this: &mut Self| this.open = None, p, cx));
        div().relative().child(
            popup::trigger(SharedString::from(format!("popup-{which:?}")), current, p)
                .on_key_down(steps)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_popup(which, cx)))
                .when_some(menu, |d, menu| d.child(menu)),
        )
    }

    fn toggle_popup(&mut self, which: Popup, cx: &mut Context<Self>) {
        self.open = if self.open == Some(which) {
            None
        } else {
            Some(which)
        };
        cx.notify();
    }

    /// The popup's choices; a choice updates the form and redraws it.
    fn choices(&self, options: Vec<MenuOption>) -> Vec<popup::Choice<Self>> {
        options
            .into_iter()
            .map(|(label, chosen, pick)| popup::Choice {
                label,
                chosen,
                pick: std::rc::Rc::new(
                    move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                        pick(this);
                        this.push(window, cx);
                    },
                ),
                rule_above: false,
                info: false,
            })
            .collect()
    }

    fn engine_popup(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.form.engine;
        let options = Engine::ALL
            .into_iter()
            .map(|e| {
                let pick: Box<dyn Fn(&mut Self)> =
                    Box::new(move |this: &mut Self| this.form.set_engine(e));
                (super::connections::text(e.info().name), e == current, pick)
            })
            .collect();
        self.popup(
            Popup::Engine,
            super::connections::text(current.info().name),
            options,
            p,
            cx,
        )
    }

    fn env_popup(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.form.env;
        let options = EnvTag::ALL
            .into_iter()
            .map(|e| {
                let pick: Box<dyn Fn(&mut Self)> =
                    Box::new(move |this: &mut Self| this.form.set_env(e));
                (
                    div().flex().child(env_plate(e, p)).into_any_element(),
                    e == current,
                    pick,
                )
            })
            .collect();
        let shown = div().flex().child(env_plate(current, p)).into_any_element();
        self.popup(Popup::Env, shown, options, p, cx)
    }

    fn safe_mode_popup(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.form.safe_mode;
        let options = [SafeMode::Off, SafeMode::ConfirmWrites, SafeMode::ReadOnly]
            .into_iter()
            .map(|m| {
                let pick: Box<dyn Fn(&mut Self)> =
                    Box::new(move |this: &mut Self| this.form.set_safe_mode(m));
                (
                    super::connections::text(safe_mode_label(m)),
                    m == current,
                    pick,
                )
            })
            .collect();
        self.popup(
            Popup::SafeMode,
            super::connections::text(safe_mode_label(current)),
            options,
            p,
            cx,
        )
    }

    fn tls_popup(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.form.tls_mode;
        let all = [
            TlsMode::Disable,
            TlsMode::Prefer,
            TlsMode::Require,
            TlsMode::VerifyCa,
            TlsMode::VerifyFull,
        ];
        let options = all
            .into_iter()
            .map(|m| {
                let pick: Box<dyn Fn(&mut Self)> =
                    Box::new(move |this: &mut Self| this.form.tls_mode = m);
                (super::connections::text(m.name()), m == current, pick)
            })
            .collect();
        self.popup(
            Popup::Tls,
            super::connections::text(current.name()),
            options,
            p,
            cx,
        )
    }

    fn ssh_login_popup(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.form.ssh_login;
        let name = |l| match l {
            SshLogin::Agent => "ssh-agent",
            SshLogin::KeyFile => "Key file",
            SshLogin::Password => "Password",
        };
        let options = [SshLogin::Agent, SshLogin::KeyFile, SshLogin::Password]
            .into_iter()
            .map(|l| {
                let pick: Box<dyn Fn(&mut Self)> = Box::new(move |this: &mut Self| {
                    this.form.ssh_login = l;
                    if l != SshLogin::Agent && this.form.ssh_secret == SecretRef::None {
                        this.form.ssh_secret = SecretRef::Keychain;
                    }
                });
                (super::connections::text(name(l)), l == current, pick)
            })
            .collect();
        let bad = self.error(Field::SshLogin);
        div()
            .child(self.popup(
                Popup::SshLogin,
                super::connections::text(name(current)),
                options,
                p,
                cx,
            ))
            .when_some(bad, |d, _| {
                d.border_1().border_color(color(p.err)).rounded(radius())
            })
    }

    /// The secure field with its storage popup at the right.
    fn secret_field(&self, ssh: bool, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let (t, which, current) = if ssh {
            (Text::SshPassword, Popup::SshSecret, self.form.ssh_secret)
        } else {
            (Text::Password, Popup::Secret, self.form.secret)
        };
        let name = |s| match s {
            SecretRef::Keychain => "Keychain",
            SecretRef::AskEveryTime => "Ask every time",
            SecretRef::None => "None",
        };
        let options = [
            SecretRef::Keychain,
            SecretRef::AskEveryTime,
            SecretRef::None,
        ]
        .into_iter()
        .map(|s| {
            let pick: Box<dyn Fn(&mut Self)> = Box::new(move |this: &mut Self| {
                if ssh {
                    this.form.ssh_secret = s;
                } else {
                    this.form.secret = s;
                }
            });
            (super::connections::text(name(s)), s == current, pick)
        })
        .collect();
        let choices = self.choices(options);
        let steps = popup::steps(&choices, cx);
        let menu = (self.open == Some(which))
            .then(|| popup::menu(choices, |this: &mut Self| this.open = None, p, cx));
        let trigger = crate::components::tab_stop(
            div().id(SharedString::from(format!("popup-{which:?}"))),
            p,
        )
        .on_key_down(steps)
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[0]))
        .text_size(px(type_scale::META))
        .text_color(color(p.muted))
        .cursor_pointer()
        .when(current == SecretRef::Keychain, |d| {
            d.child(Icon::new(IconName::KeyRound).size_3())
        })
        .child(name(current))
        .child(Icon::new(IconName::ChevronsUpDown).size_3())
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_popup(which, cx)))
        .when_some(menu, |d, menu| d.child(menu));
        self.text(t, None, p)
            .when(current != SecretRef::Keychain, |d| {
                d.text_color(color(p.faint))
            })
            .child(trigger)
    }

    fn toggle(
        &self,
        id: &'static str,
        checked: bool,
        label: &str,
        flip: fn(&mut ConnectionForm),
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        checkbox(id, checked, label, p).on_click(cx.listener(move |this, _, window, cx| {
            this.form = this.form(cx);
            flip(&mut this.form);
            this.push(window, cx);
            cx.notify();
        }))
    }
}

/// A text field's value in the model.
fn text_of(f: &ConnectionForm, t: Text) -> String {
    let secret = |s: &Option<rt_core::Secret>| {
        s.as_ref()
            .map(|s| s.expose().to_string())
            .unwrap_or_default()
    };
    match t {
        Text::Url => String::new(),
        Text::Name => f.name.clone(),
        Text::Group => f.group.clone(),
        Text::Host => f.host.clone(),
        Text::Port => f.port.clone(),
        Text::Socket => f.socket.clone(),
        Text::File => f.file.clone(),
        Text::User => f.user.clone(),
        Text::Password => secret(&f.password),
        Text::Database => f.database.clone(),
        Text::CaFile => f.ca_file.clone(),
        Text::ClientCert => f.client_cert.clone(),
        Text::ClientKey => f.client_key.clone(),
        Text::SshHost => f.ssh_host.clone(),
        Text::SshPort => f.ssh_port.clone(),
        Text::SshUser => f.ssh_user.clone(),
        Text::SshKey => f.ssh_key.clone(),
        Text::SshPassword => secret(&f.ssh_password),
        Text::StartupSql => f.startup_sql.clone(),
    }
}

fn set_text(f: &mut ConnectionForm, t: Text, v: String) {
    let secret = |v: String| (!v.is_empty()).then(|| rt_core::Secret::new(v));
    match t {
        Text::Url => {}
        Text::Name => f.name = v,
        Text::Group => f.group = v,
        Text::Host => f.host = v,
        Text::Port => f.port = v,
        Text::Socket => f.socket = v,
        Text::File => f.file = v,
        Text::User => f.user = v,
        Text::Password => f.password = secret(v),
        Text::Database => f.database = v,
        Text::CaFile => f.ca_file = v,
        Text::ClientCert => f.client_cert = v,
        Text::ClientKey => f.client_key = v,
        Text::SshHost => f.ssh_host = v,
        Text::SshPort => f.ssh_port = v,
        Text::SshUser => f.ssh_user = v,
        Text::SshKey => f.ssh_key = v,
        Text::SshPassword => f.ssh_password = secret(v),
        Text::StartupSql => f.startup_sql = v,
    }
}

impl Focusable for FormView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FormView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *Theme::get(cx);
        let p = theme.palette();
        let f = self.form.clone();
        let network = f.engine.info().default_port.is_some();
        let heading = if self.existing || !f.name.trim().is_empty() {
            f.name.clone()
        } else {
            "New connection".to_string()
        };

        let mut cells = vec![
            Cell::new("Engine", self.engine_popup(p, cx)),
            Cell::new("Environment", self.env_popup(p, cx)),
            self.text_cell("Name", Text::Name, Some(Field::Name), p),
            self.text_cell("Group", Text::Group, None, p),
        ];
        if network {
            if f.use_socket {
                cells.push(self.file_cell("Socket", Text::Socket, Some(Field::Socket), p, cx));
                cells.push(Cell::new(
                    "",
                    self.toggle(
                        "socket",
                        true,
                        "Unix socket",
                        |f| f.use_socket = !f.use_socket,
                        p,
                        cx,
                    ),
                ));
            } else {
                cells.push(self.text_cell("Host", Text::Host, Some(Field::Host), p));
                cells.push(self.text_cell("Port", Text::Port, Some(Field::Port), p));
                cells.push(Cell::new(
                    "",
                    self.toggle(
                        "socket",
                        false,
                        "Unix socket",
                        |f| f.use_socket = !f.use_socket,
                        p,
                        cx,
                    ),
                ));
                cells.push(Cell::new("", div()));
            }
            cells.push(self.text_cell("User", Text::User, None, p));
            cells.push(Cell::new("Password", self.secret_field(false, p, cx)));
            cells.push(self.text_cell("Database", Text::Database, None, p));
        } else {
            cells.push(self.file_cell("File", Text::File, Some(Field::File), p, cx));
            if f.engine.info().in_memory {
                cells.push(Cell::new(
                    "",
                    self.toggle(
                        "in-memory",
                        f.file.trim() == MEMORY,
                        "In memory, no file",
                        |f| {
                            f.file = if f.file.trim() == MEMORY {
                                String::new()
                            } else {
                                MEMORY.into()
                            }
                        },
                        p,
                        cx,
                    ),
                ));
            }
        }
        cells.push(Cell::new("Safe mode", self.safe_mode_popup(p, cx)));
        // A document connection runs no SQL.
        if f.engine.info().family == rt_core::Family::Sql {
            cells.push(self.text_cell("Startup SQL", Text::StartupSql, None, p));
        }
        cells.push(Cell::new(
            "Audit log",
            self.toggle(
                "keep-audit-values",
                f.keep_audit_values,
                "Keep values",
                |f| f.keep_audit_values = !f.keep_audit_values,
                p,
                cx,
            ),
        ));
        cells.push(Cell::new(
            "",
            div()
                .text_color(color(p.muted))
                .child(if f.keep_audit_values {
                    "Each change's values are stored on this Mac, so it can be undone by hand."
                } else {
                    "Statements and row counts only. Values make undo possible."
                }),
        ));

        if f.engine.info().reads_files {
            cells.push(Cell::new(
                "Files",
                self.toggle(
                    "file-access",
                    !f.deny_file_access,
                    "SQL can read and write files",
                    |f| f.deny_file_access = !f.deny_file_access,
                    p,
                    cx,
                ),
            ));
            cells.push(Cell::new(
                "",
                div()
                    .text_color(color(p.muted))
                    .child(if f.deny_file_access {
                        "Only this database: no other files, no extensions."
                    } else {
                        "read_csv, Parquet and other files on this Mac. COPY TO and extensions always ask first."
                    }),
            ));
        }

        let mut body = div()
            .flex()
            .flex_col()
            .child(
                div()
                    .font(fonts::ui(FontWeight::BOLD))
                    .text_size(px(type_scale::SHEET_TITLE))
                    .mb(px(metrics::SPACE[5]))
                    .child(heading),
            )
            .child(grid(
                vec![
                    Cell::new(
                        "URL",
                        field(p)
                            .when(self.url_error.is_some(), |d| d.border_color(color(p.err)))
                            .font(fonts::mono(FontWeight::NORMAL))
                            .child(
                                Icon::new(IconName::Link)
                                    .size_3p5()
                                    .text_color(color(p.muted)),
                            )
                            .when_some(self.inputs.get(&Text::Url).cloned(), |d, input| {
                                d.child(
                                    Input::new(&input).appearance(false).with_size(Size::XSmall),
                                )
                            }),
                    )
                    .error(self.url_error.clone()),
                ],
                p,
            ))
            .child(grid(cells, p));
        if network {
            let mut tls = vec![Cell::new("Mode", self.tls_popup(p, cx))];
            if f.tls_mode != TlsMode::Disable {
                tls.push(self.file_cell("CA certificate", Text::CaFile, None, p, cx));
                tls.push(self.file_cell("Client certificate", Text::ClientCert, None, p, cx));
                tls.push(self.file_cell("Client key", Text::ClientKey, None, p, cx));
            }
            body = body
                .child(section("TLS", IconName::ShieldCheck, p))
                .child(grid(tls, p));
            let mut ssh = vec![Cell::new(
                "",
                self.toggle("ssh", f.ssh, "Use an SSH tunnel", |f| f.ssh = !f.ssh, p, cx),
            )];
            if f.ssh {
                ssh.push(Cell::new("", div()));
                ssh.push(self.text_cell("SSH host", Text::SshHost, Some(Field::SshHost), p));
                ssh.push(self.text_cell("Port", Text::SshPort, Some(Field::SshPort), p));
                ssh.push(self.text_cell("SSH user", Text::SshUser, None, p));
                ssh.push(
                    Cell::new("Auth", self.ssh_login_popup(p, cx))
                        .error(self.error(Field::SshLogin)),
                );
                match f.ssh_login {
                    SshLogin::KeyFile => {
                        ssh.push(self.file_cell(
                            "Key file",
                            Text::SshKey,
                            Some(Field::SshKey),
                            p,
                            cx,
                        ));
                        ssh.push(Cell::new("Passphrase", self.secret_field(true, p, cx)));
                    }
                    SshLogin::Password => {
                        ssh.push(Cell::new("SSH password", self.secret_field(true, p, cx)))
                    }
                    SshLogin::Agent => {}
                }
                if f.ssh_login != SshLogin::Password {
                    if ssh.len() % 2 == 1 {
                        ssh.push(Cell::new("", div()));
                    }
                    ssh.push(Cell::new(
                        "",
                        self.toggle(
                            "system-ssh",
                            f.use_system_ssh,
                            "Use system ssh",
                            |f| f.use_system_ssh = !f.use_system_ssh,
                            p,
                            cx,
                        ),
                    ));
                }
            }
            body = body
                .child(section("SSH tunnel", IconName::KeyRound, p))
                .child(grid(ssh, p));
        }
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap(px(metrics::SPACE[3]))
                .mt(px(metrics::SPACE[6]))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when_some(self.note.as_ref(), |d, n| d.child(note(n, p))),
                )
                .child(button(
                    "cancel",
                    "Cancel",
                    None,
                    ButtonKind::Normal,
                    Box::new(Cancel),
                    p,
                ))
                .child(div().when(self.testing, |d| d.opacity(0.45)).child(button(
                    "test",
                    if self.testing { "Testing…" } else { "Test" },
                    None,
                    ButtonKind::Normal,
                    Box::new(TestConnection),
                    p,
                )))
                .child(button(
                    "save",
                    "Save",
                    None,
                    ButtonKind::Normal,
                    Box::new(SaveConnection),
                    p,
                ))
                .child(button(
                    "connect",
                    "Connect",
                    None,
                    ButtonKind::Primary,
                    Box::new(Connect),
                    p,
                )),
        );
        div()
            .id("connection-form")
            .track_focus(&self.focus)
            .on_any_mouse_down(super::blank_click_keeps_focus(&self.focus))
            .key_context(FORM)
            .on_action(cx.listener(Self::save_action))
            .on_action(cx.listener(Self::connect_action))
            .on_action(cx.listener(Self::cancel_action))
            .on_action(cx.listener(Self::test))
            .on_action(cx.listener(Self::trust_action))
            .relative()
            .size_full()
            .child(
                div()
                    .id("connection-form-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .px(px(metrics::PANE_X))
                    .py(px(metrics::PANE_Y))
                    .child(body),
            )
            .when_some(self.trust.as_ref(), |d, t| {
                d.child(
                    ConfirmDialog {
                        width: 520.,
                        ..ConfirmDialog::new(
                            format!("Trust {}?", t.host).into(),
                            "SSH host key seen for the first time".into(),
                            div()
                            .flex()
                            .flex_col()
                            .gap(px(metrics::SPACE[2]))
                            .child("Its fingerprint is")
                            .child(
                                div()
                                    .font(fonts::mono(FontWeight::BOLD))
                                    .child(t.fingerprint.clone()),
                            )
                            .child("Check it with the server's administrator before trusting it. Trusted keys are saved for rust-table only.")
                            .into_any_element(),
                            "Trust and test".into(),
                        )
                    }
                    .render(&self.sheet_focus, p),
                )
            })
    }
}
