//! GPUI modal dialogs for Skylark Cloud: Add Account wizard (OAuth, Nextcloud LoginFlow v2,
//! iCloud/MEGA/Proton password + 2FA), Re-authentication, and Sign-out confirmation.

use arke_ui::components::{Button, ButtonSize, ButtonVariant, DialogButtons};
use drivecraft_core::{
    Command, SignIn, SignInStep, available_providers, is_valid_oauth_credential, provider,
    provider_label,
};
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    SharedString, Subscription, Window, actions, div, prelude::*, svg,
};
use rust_i18n::t;

use crate::assets::Icon;
use crate::cloud_store::{CloudStore, open_web_url};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};

actions!(cloud_dialog, [CloudDialogCancel]);

const CONTEXT: &str = "CloudDialog";

/// Binds Escape to dismiss [`CloudDialog`].
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CloudDialogCancel, Some(CONTEXT))]);
}

/// Which cloud modal is currently shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CloudDialogKind {
    /// Add a new cloud account (provider picker -> auth flow).
    AddAccount,
    /// Re-authenticate an existing account whose session expired.
    SignInAgain {
        /// Account id.
        account_id: String,
        /// Provider id.
        provider_id: String,
    },
    /// Confirm signing out of an account (keep local folder or move to Recycle Bin).
    SignOut {
        /// Account id.
        account_id: String,
    },
}

/// Events emitted by [`CloudDialog`] back to `Workspace`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CloudDialogEvent {
    /// Dialog was dismissed or re-auth completed.
    Closed,
    /// A new account was added; open its Folders tab so the user can pick folders.
    AccountAdded(String),
}

/// Internal form state when a provider requires a pre-auth field (Nextcloud URL, kDrive ID)
/// or password credentials (iCloud, MEGA, Proton).
#[derive(Clone, Debug, PartialEq, Eq)]
enum AuthSubStep {
    PickProvider,
    ProviderField { provider_id: String },
    OAuthClient { provider_id: String },
    Password {
        provider_id: String,
        account_id: Option<String>,
    },
}

/// Unified GPUI modal for cloud authentication and sign-out.
pub(crate) struct CloudDialog {
    kind: CloudDialogKind,
    sub_step: AuthSubStep,
    focus: FocusHandle,
    field_input: Entity<TextInput>,
    client_id_input: Entity<TextInput>,
    client_secret_input: Entity<TextInput>,
    user_input: Entity<TextInput>,
    password_input: Entity<TextInput>,
    code_input: Entity<TextInput>,
    answer_input: Entity<TextInput>,
    /// Sign-out choice: `true` moves the local folder to the Recycle Bin after a final sync.
    trash_folder: bool,
    /// True once a sign-in flow has entered a non-idle state while this dialog is open.
    sign_in_started: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CloudDialogEvent> for CloudDialog {}

impl Focusable for CloudDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl CloudDialog {
    /// Creates a new cloud modal for `kind`.
    pub(crate) fn new(
        kind: CloudDialogKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let field_input = cx.new(|cx| TextInput::new("https://cloud.example.com", cx));
        let client_id_input = cx.new(|cx| TextInput::new("123456.apps.googleusercontent.com", cx));
        let client_secret_input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_masked(true, cx);
            input
        });
        let user_input = cx.new(|cx| TextInput::new("", cx));
        let password_input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_masked(true, cx);
            input
        });
        let code_input = cx.new(|cx| TextInput::new("", cx));
        let answer_input = cx.new(|cx| TextInput::new("", cx));

        let mut subscriptions: Vec<Subscription> = [
            &field_input,
            &client_id_input,
            &client_secret_input,
            &user_input,
            &password_input,
            &code_input,
            &answer_input,
        ]
        .into_iter()
        .map(|input| cx.subscribe_in(input, window, Self::on_input))
        .collect();

        if let Some(store) = CloudStore::global(cx) {
            store.update(cx, |s, _| {
                s.clear_sign_in_error();
                let _ = s.take_last_added_account();
            });
            subscriptions.push(cx.observe(&store, |this, store, cx| {
                if matches!(
                    this.kind,
                    CloudDialogKind::AddAccount | CloudDialogKind::SignInAgain { .. }
                ) {
                    let idle = store.read(cx).sign_in.is_idle();
                    if !idle {
                        this.sign_in_started = true;
                    } else if this.sign_in_started {
                        this.sign_in_started = false;
                        let added = store.update(cx, |s, _| s.take_last_added_account());
                        let had_error = store.read(cx).last_sign_in_error.is_some();
                        if let Some(account_id) = added {
                            cx.emit(CloudDialogEvent::AccountAdded(account_id));
                            return;
                        }
                        if !had_error {
                            cx.emit(CloudDialogEvent::Closed);
                            return;
                        }
                    }
                }
                cx.notify();
            }));
        }

        let sub_step = match &kind {
            CloudDialogKind::SignInAgain {
                account_id,
                provider_id,
            } => {
                if provider(provider_id).is_some_and(|p| matches!(p.sign_in, SignIn::Password { .. }))
                {
                    AuthSubStep::Password {
                        provider_id: provider_id.clone(),
                        account_id: Some(account_id.clone()),
                    }
                } else {
                    if let Some(store) = CloudStore::global(cx) {
                        store
                            .read(cx)
                            .send(Command::SignInAgain(account_id.clone()));
                    }
                    AuthSubStep::PickProvider
                }
            }
            CloudDialogKind::AddAccount | CloudDialogKind::SignOut { .. } => {
                AuthSubStep::PickProvider
            }
        };

        window.focus(&focus, cx);

        Self {
            kind,
            sub_step,
            focus,
            field_input,
            client_id_input,
            client_secret_input,
            user_input,
            password_input,
            code_input,
            answer_input,
            trash_folder: false,
            sign_in_started: false,
            _subscriptions: subscriptions,
        }
    }

    fn on_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.submit_active_form(window, cx),
            InputEvent::Cancel => self.cancel(cx),
            InputEvent::Changed => cx.notify(),
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = CloudStore::global(cx)
            && !store.read(cx).sign_in.is_idle()
        {
            store.read(cx).send(Command::CancelSignIn);
        }
        cx.emit(CloudDialogEvent::Closed);
    }

    fn submit_active_form(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = CloudStore::global(cx) else {
            return;
        };
        if matches!(store.read(cx).sign_in, SignInStep::Question { .. }) {
            let answer = self.answer_input.read(cx).text().trim().to_owned();
            if !answer.is_empty() {
                self.answer_input.update(cx, |i, cx| i.set_text(String::new(), cx));
                store.read(cx).send(Command::SignInAnswer(answer));
            }
            return;
        }
        match self.sub_step.clone() {
            AuthSubStep::ProviderField { provider_id } => {
                let raw = self.field_input.read(cx).text().to_owned();
                if let Some(valid) = provider(&provider_id)
                    .and_then(|p| p.field.as_ref())
                    .and_then(|f| f.accept(&raw))
                {
                    store.read(cx).send(Command::AddAccount {
                        provider: provider_id,
                        value: Some(valid),
                    });
                    self.sub_step = AuthSubStep::PickProvider;
                }
            }
            AuthSubStep::OAuthClient { provider_id } => {
                let client_id = self.client_id_input.read(cx).text().trim().to_owned();
                let client_secret = self.client_secret_input.read(cx).text().trim().to_owned();
                if is_valid_oauth_credential(&client_id)
                    && is_valid_oauth_credential(&client_secret)
                {
                    self.client_secret_input
                        .update(cx, |i, cx| i.set_text(String::new(), cx));
                    store.read(cx).send(Command::AddAccountWithClient {
                        provider: provider_id,
                        client_id,
                        client_secret,
                    });
                    self.sub_step = AuthSubStep::PickProvider;
                }
            }
            AuthSubStep::Password {
                provider_id,
                account_id,
            } => {
                let user = self.user_input.read(cx).text().trim().to_owned();
                let password = self.password_input.read(cx).text().to_owned();
                let code = self.code_input.read(cx).text().trim().to_owned();
                let ready = (account_id.is_some() || !user.is_empty()) && !password.is_empty();
                if ready {
                    self.password_input
                        .update(cx, |i, cx| i.set_text(String::new(), cx));
                    self.code_input
                        .update(cx, |i, cx| i.set_text(String::new(), cx));
                    store.read(cx).send(Command::SignInWithPassword {
                        provider: provider_id,
                        account: account_id,
                        user,
                        password,
                        code,
                    });
                    self.sub_step = AuthSubStep::PickProvider;
                }
            }
            AuthSubStep::PickProvider => {}
        }
    }

    fn select_provider(
        &mut self,
        provider_id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = provider(provider_id) else {
            return;
        };
        if matches!(p.sign_in, SignIn::Password { .. }) {
            self.user_input.update(cx, |i, cx| i.set_text(String::new(), cx));
            self.password_input
                .update(cx, |i, cx| i.set_text(String::new(), cx));
            self.code_input.update(cx, |i, cx| i.set_text(String::new(), cx));
            self.sub_step = AuthSubStep::Password {
                provider_id: provider_id.to_owned(),
                account_id: None,
            };
            let handle = self.user_input.focus_handle(cx);
            window.focus(&handle, cx);
        } else if matches!(p.sign_in, SignIn::BrowserWithClient { .. }) {
            self.client_id_input
                .update(cx, |i, cx| i.set_text(String::new(), cx));
            self.client_secret_input
                .update(cx, |i, cx| i.set_text(String::new(), cx));
            self.sub_step = AuthSubStep::OAuthClient {
                provider_id: provider_id.to_owned(),
            };
            let handle = self.client_id_input.focus_handle(cx);
            window.focus(&handle, cx);
        } else if p.field.is_some() {
            self.field_input.update(cx, |i, cx| i.set_text(String::new(), cx));
            self.sub_step = AuthSubStep::ProviderField {
                provider_id: provider_id.to_owned(),
            };
            let handle = self.field_input.focus_handle(cx);
            window.focus(&handle, cx);
        } else if let Some(store) = CloudStore::global(cx) {
            store.read(cx).send(Command::AddAccount {
                provider: provider_id.to_owned(),
                value: None,
            });
        }
        cx.notify();
    }

    fn render_body(&self, cx: &mut Context<Self>) -> gpui::Div {
        match &self.kind {
            CloudDialogKind::SignOut { account_id } => self.render_sign_out(account_id, cx),
            CloudDialogKind::AddAccount | CloudDialogKind::SignInAgain { .. } => {
                self.render_auth(cx)
            }
        }
    }

    fn render_auth(&self, cx: &mut Context<Self>) -> gpui::Div {
        let sign_in = CloudStore::global(cx)
            .map_or(SignInStep::Idle, |s| s.read(cx).sign_in.clone());

        if !sign_in.is_idle() {
            return self.render_sign_in_step(&sign_in, cx);
        }

        match &self.sub_step {
            AuthSubStep::ProviderField { provider_id } => {
                self.render_provider_field(provider_id, cx)
            }
            AuthSubStep::OAuthClient { provider_id } => {
                self.render_oauth_client_form(provider_id, cx)
            }
            AuthSubStep::Password {
                provider_id,
                account_id,
            } => self.render_password_form(provider_id, account_id.is_some(), cx),
            AuthSubStep::PickProvider => self.render_provider_picker(cx),
        }
    }

    fn render_provider_picker(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut providers: Vec<_> = available_providers().collect();
        providers.sort_by_key(|p| p.label.to_lowercase());
        let last_error = CloudStore::global(cx)
            .and_then(|s| s.read(cx).last_sign_in_error.clone());

        let mut grid = div().flex().flex_wrap().gap(theme::s_8());
        for p in providers {
            let pid = p.id;
            let label: SharedString = p.label.into();
            grid = grid.child(
                Button::new(SharedString::from(format!("cloud-provider-{pid}")), label)
                    .icon(Icon::Cloud)
                    .size(ButtonSize::Regular)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.select_provider(pid, window, cx);
                    })),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(
                div()
                    .text_size(theme::fs_15())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text())
                    .child(t!("cloud.add_account").into_owned()),
            )
            .child(
                div()
                    .text_size(theme::fs_13())
                    .text_color(theme::text_muted())
                    .child(t!("cloud.select_provider").into_owned()),
            )
            .children(last_error.map(|err| {
                div()
                    .p(theme::s_8())
                    .rounded(theme::r_8())
                    .bg(theme::danger_surface())
                    .text_size(theme::fs_12())
                    .text_color(theme::danger())
                    .child(err)
            }))
            .child(grid)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .pt(theme::s_8())
                    .child(
                        Button::new("cloud-auth-close", t!("confirm.cancel").into_owned())
                            .size(ButtonSize::Regular)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
                    ),
            )
    }

    fn render_provider_field(&self, provider_id: &str, cx: &mut Context<Self>) -> gpui::Div {
        let Some(field) = provider(provider_id).and_then(|p| p.field.as_ref()) else {
            return self.render_provider_picker(cx);
        };
        let valid = field.accept(self.field_input.read(cx).text()).is_some();
        let title = format!("{} — {}", provider_label(provider_id), field.label);
        let hint: SharedString = field.hint.into();

        div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(
                div()
                    .text_size(theme::fs_15())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text())
                    .child(title),
            )
            .child(
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(hint),
            )
            .child(self.field_input.clone())
            .child(DialogButtons::new(
                Button::new("cloud-field-back", t!("confirm.cancel").into_owned()).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.sub_step = AuthSubStep::PickProvider;
                        cx.notify();
                    }),
                ),
                Button::new("cloud-field-ok", t!("cloud.sign_in_submit").into_owned())
                    .disabled(!valid)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.submit_active_form(window, cx);
                    })),
            ))
    }

    fn render_oauth_client_form(&self, provider_id: &str, cx: &mut Context<Self>) -> gpui::Div {
        let Some(SignIn::BrowserWithClient { console_url, .. }) =
            provider(provider_id).map(|p| &p.sign_in)
        else {
            return self.render_provider_picker(cx);
        };
        let console_url = *console_url;
        let id_ok = is_valid_oauth_credential(self.client_id_input.read(cx).text().trim());
        let secret_ok = is_valid_oauth_credential(self.client_secret_input.read(cx).text().trim());
        let ready = id_ok && secret_ok;

        div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(
                div()
                    .text_size(theme::fs_15())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text())
                    .child(t!("cloud.google_title").into_owned()),
            )
            .child(
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(t!("cloud.google_steps").into_owned()),
            )
            .child(
                div().flex().child(
                    Button::new(
                        "cloud-google-console",
                        t!("cloud.google_open_console").into_owned(),
                    )
                    .icon(Icon::External)
                    .on_click(move |_, _, _| open_web_url(console_url)),
                ),
            )
            .child(
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(t!("cloud.google_client_id").into_owned()),
            )
            .child(self.client_id_input.clone())
            .child(
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(t!("cloud.google_client_secret").into_owned()),
            )
            .child(self.client_secret_input.clone())
            .child(DialogButtons::new(
                Button::new("cloud-oauth-back", t!("confirm.cancel").into_owned()).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.sub_step = AuthSubStep::PickProvider;
                        cx.notify();
                    }),
                ),
                Button::new("cloud-oauth-submit", t!("cloud.sign_in_submit").into_owned())
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.submit_active_form(window, cx);
                    })),
            ))
    }

    fn render_password_form(
        &self,
        provider_id: &str,
        again: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let Some(SignIn::Password {
            user_label,
            hint,
            code: code_option,
            ..
        }) = provider(provider_id).map(|p| &p.sign_in)
        else {
            return self.render_provider_picker(cx);
        };
        let label = provider_label(provider_id);
        let ready = (again || !self.user_input.read(cx).text().trim().is_empty())
            && !self.password_input.read(cx).text().is_empty();

        let mut body = div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(
                div()
                    .text_size(theme::fs_15())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text())
                    .child(format!("{} — {label}", t!("cloud.sign_in_submit"))),
            )
            .child(
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(*hint),
            );

        if !again {
            body = body
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(*user_label),
                )
                .child(self.user_input.clone());
        }

        body = body
            .child(
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(t!("cloud.sign_in_password").into_owned()),
            )
            .child(self.password_input.clone());

        if let Some((_, code_label)) = code_option {
            body = body
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(*code_label),
                )
                .child(self.code_input.clone());
        }

        body.child(DialogButtons::new(
            Button::new("cloud-pw-cancel", t!("confirm.cancel").into_owned()).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    if again {
                        this.cancel(cx);
                    } else {
                        this.sub_step = AuthSubStep::PickProvider;
                        cx.notify();
                    }
                },
            )),
            Button::new("cloud-pw-submit", t!("cloud.sign_in_submit").into_owned())
                .disabled(!ready)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.submit_active_form(window, cx);
                })),
        ))
    }

    fn render_sign_in_step(&self, step: &SignInStep, cx: &mut Context<Self>) -> gpui::Div {
        match step {
            SignInStep::Browser { url, .. } => {
                let mut actions = div().flex().items_center().justify_end().gap(theme::s_8());
                if let Some(url) = url.clone() {
                    actions = actions.child(
                        Button::new("cloud-reopen-url", t!("cloud.open_page_again").into_owned())
                            .icon(Icon::External)
                            .size(ButtonSize::Regular)
                            .on_click(move |_, _, _| open_web_url(&url)),
                    );
                }
                actions = actions.child(
                    Button::new("cloud-signin-cancel", t!("confirm.cancel").into_owned())
                        .size(ButtonSize::Regular)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
                );
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_12())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_8())
                            .child(
                                svg()
                                    .path(Icon::CloudSyncing.path())
                                    .size(theme::icon_lg())
                                    .text_color(theme::signal()),
                            )
                            .child(
                                div()
                                    .text_size(theme::fs_14())
                                    .text_color(theme::text())
                                    .child(t!("cloud.sign_in_browser").into_owned()),
                            ),
                    )
                    .child(actions)
            }
            SignInStep::Working { .. } => div()
                .flex()
                .flex_col()
                .gap(theme::s_12())
                .child(
                    div()
                        .text_size(theme::fs_14())
                        .text_color(theme::text())
                        .child(t!("cloud.sign_in_working").into_owned()),
                )
                .child(
                    div().flex().justify_end().child(
                        Button::new("cloud-working-cancel", t!("confirm.cancel").into_owned())
                            .size(ButtonSize::Regular)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
                    ),
                ),
            SignInStep::Question { help, error, .. } => {
                let ready = !self.answer_input.read(cx).text().trim().is_empty();
                let mut box_el = div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_12())
                    .child(
                        div()
                            .text_size(theme::fs_14())
                            .font_weight(theme::FW_STRONG)
                            .text_color(theme::text())
                            .child(help.trim().to_owned()),
                    );
                if !error.is_empty() {
                    box_el = box_el.child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::danger())
                            .child(error.clone()),
                    );
                }
                box_el.child(self.answer_input.clone()).child(DialogButtons::new(
                    Button::new("cloud-q-cancel", t!("confirm.cancel").into_owned())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
                    Button::new("cloud-q-ok", t!("cloud.sign_in_continue").into_owned())
                        .disabled(!ready)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.submit_active_form(window, cx);
                        })),
                ))
            }
            SignInStep::Idle => self.render_provider_picker(cx),
        }
    }

    fn render_sign_out(&self, account_id: &str, cx: &mut Context<Self>) -> gpui::Div {
        let Some(store) = CloudStore::global(cx) else {
            return div();
        };
        let store_ref = store.read(cx);
        let name = store_ref.account_name(account_id);
        let busy = store_ref
            .syncing
            .as_ref()
            .is_some_and(|s| s.account == account_id);
        let trash = self.trash_folder;
        let id_owned = account_id.to_owned();

        div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(
                div()
                    .text_size(theme::fs_15())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text())
                    .child(t!("cloud.sign_out_title", name = name).into_owned()),
            )
            .child(
                Button::new("cloud-signout-keep", t!("cloud.sign_out_keep").into_owned())
                    .variant(if !trash {
                        ButtonVariant::Primary
                    } else {
                        ButtonVariant::Standard
                    })
                    .size(ButtonSize::Regular)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.trash_folder = false;
                        cx.notify();
                    })),
            )
            .child(
                Button::new(
                    "cloud-signout-trash",
                    t!("cloud.sign_out_trash").into_owned(),
                )
                .variant(if trash {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Standard
                })
                .size(ButtonSize::Regular)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.trash_folder = true;
                    cx.notify();
                })),
            )
            .child(
                DialogButtons::new(
                    Button::new("cloud-signout-cancel", t!("confirm.cancel").into_owned())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
                    Button::new("cloud-signout-confirm", t!("cloud.sign_out").into_owned())
                        .disabled(busy && !trash)
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            if let Some(store) = CloudStore::global(cx) {
                                store.read(cx).send(Command::RemoveAccount {
                                    account: id_owned.clone(),
                                    trash_folder: trash,
                                });
                            }
                            cx.emit(CloudDialogEvent::Closed);
                        })),
                )
                .danger(true),
            )
    }
}

impl Render for CloudDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CloudDialogCancel, _, cx| this.cancel(cx)))
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::scrim())
            .ui_font()
            .child(
                div()
                    .w(theme::scaled_px(460.))
                    .p(theme::s_20())
                    .rounded(theme::r_12())
                    .bg(theme::overlay())
                    .border_1()
                    .border_color(theme::line())
                    .shadow(theme::elev_3())
                    .child(self.render_body(cx)),
            )
    }
}
