//! Tab-owned GPUI Cloud page: Overview, Activity/Transfers, and per-Account Folders & Settings.

use arke_ui::components::{Button, ButtonVariant, Card, ProgressBar, Switch};
use drivecraft_core::{
    Account, ChangeKind, Command, KeepState, provider_label,
};
use gpui::{
    AnyElement, ClickEvent, Context, FocusHandle, ScrollHandle, SharedString, Window, div,
    prelude::*, svg,
};
use rust_i18n::t;

use super::Workspace;
use crate::assets::Icon;
use crate::cloud_dialog::CloudDialogKind;
use crate::cloud_store::{
    CloudEntry, CloudEntryKind, CloudStatus, CloudStore, DirNode, format_cloud_bytes, open_web_url,
};
use crate::theme::{self, UiFont as _};

/// Which sub-tab is shown on an Account page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CloudAccountTab {
    /// Selective-sync folder tree.
    Folders,
    /// Account storage, local path, resync, re-auth, sign-out.
    Account,
}

/// Which view is currently active inside [`CloudPage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CloudView {
    /// Global status, new local folders, accounts summary, recent activity.
    Overview,
    /// Live transfers and full activity feed.
    Activity,
    /// One account's selective sync and account management.
    Account {
        /// Account id.
        id: String,
        /// Active sub-tab.
        tab: CloudAccountTab,
    },
}

/// Tab-owned Cloud page state.
pub(super) struct CloudPage {
    pub(super) owner: super::pages::Owner,
    pub(super) focus: FocusHandle,
    pub(super) view: CloudView,
    scroll: ScrollHandle,
}

impl Workspace {
    /// Whether the active tab is currently showing the Cloud page.
    pub(super) fn cloud_open(&self) -> bool {
        self.pages
            .cloud
            .as_ref()
            .is_some_and(|p| self.shows(&p.owner))
    }

    /// Focus handle of the open Cloud page, if shown.
    pub(super) fn cloud_focus(&self) -> Option<FocusHandle> {
        self.pages.cloud.as_ref().map(|p| p.focus.clone())
    }

    /// Opens or focuses the Cloud Overview page.
    pub(super) fn open_cloud_overview(
        &mut self,
        own_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_cloud_view(CloudView::Overview, own_tab, window, cx);
    }

    /// Opens or focuses the Cloud Activity page.
    pub(super) fn open_cloud_activity(
        &mut self,
        own_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_cloud_view(CloudView::Activity, own_tab, window, cx);
    }

    /// Opens or focuses a specific Cloud Account's page (Folders tab by default).
    pub(super) fn open_cloud_account(
        &mut self,
        id: String,
        own_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_cloud_view(
            CloudView::Account {
                id,
                tab: CloudAccountTab::Folders,
            },
            own_tab,
            window,
            cx,
        );
    }

    /// Opens or focuses a specific Cloud Account's Account/Virtual Drive settings tab.
    pub(super) fn open_cloud_account_settings(
        &mut self,
        id: String,
        own_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_cloud_view(
            CloudView::Account {
                id,
                tab: CloudAccountTab::Account,
            },
            own_tab,
            window,
            cx,
        );
    }

    fn open_cloud_view(
        &mut self,
        view: CloudView,
        own_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(page) = &mut self.pages.cloud {
            page.view = view.clone();
            let owner = page.owner.clone();
            if self.go_to_page(Some(&owner), window, cx) {
                cx.notify();
                return;
            }
        }
        self.clear_pages_here();
        let owner = self.owner_here(own_tab, cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.pages.cloud = Some(CloudPage {
            owner,
            focus,
            view,
            scroll: ScrollHandle::new(),
        });
        cx.notify();
    }

    /// Renders the Cloud page inside the active tab's paper.
    pub(super) fn render_cloud_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(page) = self.pages.cloud.as_ref() else {
            return div().into_any_element();
        };
        let view = page.view.clone();
        let focus = page.focus.clone();
        let scroll = page.scroll.clone();

        let Some(store_entity) = CloudStore::global(cx) else {
            return div().into_any_element();
        };

        // Ensure root directory is requested lazily when viewing an account's Folders tab.
        if let CloudView::Account {
            id,
            tab: CloudAccountTab::Folders,
        } = &view
        {
            let id_clone = id.clone();
            store_entity.update(cx, |s, cx| s.ensure_dir_loaded(&id_clone, "", cx));
        }

        let header = self.render_cloud_header(&view, cx);
        let content = match &view {
            CloudView::Overview => self.render_cloud_overview(&store_entity, cx),
            CloudView::Activity => self.render_cloud_activity(&store_entity, cx),
            CloudView::Account { id, tab } => {
                self.render_cloud_account(&store_entity, id, *tab, window, cx)
            }
        };

        div()
            .id("cloud-page")
            .key_context("CloudPage")
            .track_focus(&focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::paper())
            .ui_font()
            .child(header)
            .child(
                div()
                    .id("cloud-page-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .px(theme::s_24())
                    .pb(theme::s_24())
                    .child(
                        div()
                            .w_full()
                            .max_w(theme::scaled_px(960.))
                            .mx_auto()
                            .flex()
                            .flex_col()
                            .gap(theme::s_16())
                            .child(content),
                    ),
            )
            .into_any_element()
    }

    fn render_cloud_header(&self, view: &CloudView, cx: &mut Context<Self>) -> gpui::Div {
        let is_overview = matches!(view, CloudView::Overview);
        let is_activity = matches!(view, CloudView::Activity);
        div()
            .flex_none()
            .px(theme::s_24())
            .py(theme::s_16())
            .flex()
            .items_center()
            .justify_between()
            .gap(theme::s_12())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_12())
                    .child(
                        svg()
                            .path(Icon::Cloud.path())
                            .size(theme::icon_lg())
                            .text_color(theme::signal()),
                    )
                    .child(
                        div()
                            .text_size(theme::fs_20())
                            .font_weight(theme::FW_STRONG)
                            .text_color(theme::text())
                            .child(t!("cloud.title").into_owned()),
                    )
                    .child(
                        Button::new("cloud-tab-overview", t!("cloud.overview").into_owned())
                            .variant(if is_overview {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Subtle
                            })
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_cloud_overview(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("cloud-tab-activity", t!("cloud.activity").into_owned())
                            .variant(if is_activity {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Subtle
                            })
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_cloud_activity(false, window, cx);
                            })),
                    ),
            )
            .child(
                Button::new("cloud-add-btn", t!("cloud.add_account").into_owned())
                    .icon(Icon::Plus)
                    .variant(ButtonVariant::Primary)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_cloud_dialog(CloudDialogKind::AddAccount, window, cx);
                    })),
            )
    }

    fn render_cloud_overview(
        &self,
        store_entity: &gpui::Entity<CloudStore>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let store = store_entity.read(cx);
        let status = store.overall_status();
        let accounts: Vec<Account> = store.accounts().to_vec();
        let update = store.update.clone();
        let fatal = store.fatal.clone();
        let recent: Vec<CloudEntry> = store.activity.iter().take(4).cloned().collect();
        let new_folders = store.new_folders.clone();
        let storage = store.storage.clone();
        let syncing = store.syncing.clone();
        let winfsp_installed = store.winfsp_installed;
        let mounts = store.mounts.clone();

        let mut col = div().flex().flex_col().gap(theme::s_16());

        if let Some(err) = fatal {
            col = col.child(
                Card::new()
                    .title(t!("cloud.status_error").into_owned())
                    .icon(Icon::CloudError)
                    .child(
                        div()
                            .p(theme::s_12())
                            .text_size(theme::fs_13())
                            .text_color(theme::danger())
                            .child(err),
                    ),
            );
        }

        // Global status card
        let (status_icon, status_color, status_label) = match &status {
            CloudStatus::Starting => (
                Icon::Cloud,
                theme::text_muted(),
                t!("cloud.status_starting").into_owned(),
            ),
            CloudStatus::Syncing { text, .. } => (
                Icon::CloudSyncing,
                theme::syncing(),
                format!("{} · {text}", t!("cloud.status_syncing")),
            ),
            CloudStatus::Error(err) => (Icon::CloudError, theme::danger(), err.clone()),
            CloudStatus::ChooseFolders => (
                Icon::Folder,
                theme::diff_changed(),
                t!("cloud.status_choose_folders").into_owned(),
            ),
            CloudStatus::SignIn => (
                Icon::CloudError,
                theme::danger(),
                t!("cloud.status_sign_in").into_owned(),
            ),
            CloudStatus::UpToDate => (
                Icon::CloudPinned,
                theme::synced(),
                t!("cloud.status_up_to_date").into_owned(),
            ),
        };

        let is_syncing = matches!(status, CloudStatus::Syncing { .. });
        let mut status_card = Card::new()
            .title(t!("cloud.overview").into_owned())
            .icon(status_icon)
            .child(
                div()
                    .p(theme::s_12())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(theme::s_12())
                    .child(
                        div()
                            .text_size(theme::fs_14())
                            .text_color(status_color)
                            .child(status_label),
                    )
                    .child(
                        Button::new("cloud-sync-all", t!("cloud.sync_now").into_owned())
                            .icon(Icon::Refresh)
                            .variant(ButtonVariant::Primary)
                            .disabled(is_syncing || accounts.is_empty())
                            .on_click(|_, _, cx| {
                                if let Some(s) = CloudStore::global(cx) {
                                    s.read(cx).send(Command::SyncNow);
                                }
                            }),
                    ),
            );
        if let Some(s) = &syncing {
            status_card = status_card.child(
                div()
                    .px(theme::s_12())
                    .pb(theme::s_12())
                    .child(ProgressBar::new(s.fraction)),
            );
        }
        col = col.child(status_card);

        // Update available banner
        if let Some(upd) = update {
            let url = upd.url.clone();
            col = col.child(
                Card::new()
                    .title(format!("Cloud backend {} available", upd.version))
                    .icon(Icon::Update)
                    .child(
                        div()
                            .p(theme::s_12())
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(theme::s_8())
                            .child(
                                Button::new("cloud-upd-dismiss", t!("confirm.cancel").into_owned())
                                    .on_click(|_, _, cx| {
                                        if let Some(s) = CloudStore::global(cx) {
                                            s.update(cx, CloudStore::dismiss_update);
                                        }
                                    }),
                            )
                            .child(
                                Button::new(
                                    "cloud-upd-open",
                                    t!("cloud.open_in_browser").into_owned(),
                                )
                                .variant(ButtonVariant::Primary)
                                .on_click(move |_, _, _| open_web_url(&url)),
                            ),
                    ),
            );
        }

        // New local folders prompts
        for account in &accounts {
            if let Some(names) = new_folders.get(&account.id)
                && !names.is_empty()
            {
                let mut nf_card = Card::new()
                    .title(format!("{} — {}", account.name, t!("cloud.folders")))
                    .icon(Icon::FolderPlus);
                for name in names {
                    let aid1 = account.id.clone();
                    let aid2 = account.id.clone();
                    let n1 = name.clone();
                    let n2 = name.clone();
                    nf_card = nf_card.child(
                        div()
                            .p(theme::s_12())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(theme::s_8())
                            .child(
                                div()
                                    .text_size(theme::fs_13())
                                    .text_color(theme::text())
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(theme::s_8())
                                    .child(
                                        Button::new(
                                            SharedString::from(format!("nf-sync-{aid1}-{n1}")),
                                            t!("cloud.new_folder_sync").into_owned(),
                                        )
                                        .variant(ButtonVariant::Primary)
                                        .on_click(move |_, _, cx| {
                                            if let Some(s) = CloudStore::global(cx) {
                                                s.read(cx).send(Command::SetKeep {
                                                    account: aid1.clone(),
                                                    path: n1.clone(),
                                                    keep: true,
                                                });
                                            }
                                        }),
                                    )
                                    .child(
                                        Button::new(
                                            SharedString::from(format!("nf-skip-{aid2}-{n2}")),
                                            t!("cloud.new_folder_skip").into_owned(),
                                        )
                                        .on_click(move |_, _, cx| {
                                            if let Some(s) = CloudStore::global(cx) {
                                                s.read(cx).send(Command::KeepLocalOnly {
                                                    account: aid2.clone(),
                                                    name: n2.clone(),
                                                });
                                            }
                                        }),
                                    ),
                            ),
                    );
                }
                col = col.child(nf_card);
            }
        }

        // Accounts list card
        let mut acc_card = Card::new()
            .title(t!("cloud.account").into_owned())
            .icon(Icon::Cloud);
        if accounts.is_empty() {
            acc_card = acc_card.child(
                div()
                    .p(theme::s_12())
                    .text_size(theme::fs_13())
                    .text_color(theme::text_muted())
                    .child(t!("cloud.select_provider").into_owned()),
            );
        } else {
            for account in &accounts {
                let id_manage = account.id.clone();
                let id_online = account.id.clone();
                let id_mount = account.id.clone();
                let local_dir = account.local_dir.clone();
                let pref_letter = account.mount_letter;
                let mounted_letter = mounts
                    .get(&account.id)
                    .filter(|m| m.mounted)
                    .and_then(|m| m.letter);
                let quota = storage.get(&account.id).copied();
                let mut left = div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(
                        div()
                            .text_size(theme::fs_14())
                            .font_weight(theme::FW_STRONG)
                            .text_color(theme::text())
                            .child(format!(
                                "{} · {}",
                                account.name,
                                provider_label(&account.provider)
                            )),
                    )
                    .child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(account.local_dir.display().to_string()),
                    );
                if let Some((used, total)) = quota {
                    let frac = if total > 0 {
                        used as f32 / total as f32
                    } else {
                        0.0
                    };
                    left = left.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_8())
                            .w(theme::scaled_px(240.))
                            .child(ProgressBar::new(Some(frac)).height(theme::s_4()).storage(true))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(theme::fs_11())
                                    .text_color(theme::text_subtle())
                                    .child(format!(
                                        "{} / {}",
                                        format_cloud_bytes(used),
                                        format_cloud_bytes(total)
                                    )),
                            ),
                    );
                }

                let mount_btn = if let Some(letter) = mounted_letter {
                    let drive_path = std::path::PathBuf::from(format!("{letter}:\\"));
                    Button::new(
                        SharedString::from(format!("acc-drive-{}", account.id)),
                        format!("{} ({letter}:)", t!("cloud.mount_open_drive")),
                    )
                    .icon(Icon::Drive)
                    .variant(ButtonVariant::Primary)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.open_path_in_active_tab(drive_path.clone(), window, cx);
                    }))
                } else {
                    Button::new(
                        SharedString::from(format!("acc-mount-{}", account.id)),
                        t!("cloud.mount_short").into_owned(),
                    )
                    .icon(Icon::Drive)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if winfsp_installed {
                            if let Some(s) = CloudStore::global(cx) {
                                s.read(cx).set_mount(id_mount.clone(), true, pref_letter);
                            }
                        } else {
                            this.open_cloud_account_settings(id_mount.clone(), false, window, cx);
                        }
                    }))
                };

                acc_card = acc_card.child(
                    div()
                        .p(theme::s_12())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(theme::s_12())
                        .child(left)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(theme::s_8())
                                .child(mount_btn)
                                .child(
                                    Button::new(
                                        SharedString::from(format!("acc-online-{}", account.id)),
                                        t!("cloud.browse_online").into_owned(),
                                    )
                                    .icon(Icon::Globe)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.open_path_in_active_tab(
                                            CloudStore::cloud_url(&id_online, ""),
                                            window,
                                            cx,
                                        );
                                    })),
                                )
                                .child(
                                    Button::new(
                                        SharedString::from(format!("acc-local-{}", account.id)),
                                        t!("cloud.open_local").into_owned(),
                                    )
                                    .icon(Icon::Folder)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        let _ = std::fs::create_dir_all(&local_dir);
                                        this.open_path_in_active_tab(local_dir.clone(), window, cx);
                                    })),
                                )
                                .child(
                                    Button::new(
                                        SharedString::from(format!("acc-folders-{}", account.id)),
                                        t!("cloud.folders").into_owned(),
                                    )
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.open_cloud_account(id_manage.clone(), false, window, cx);
                                    })),
                                ),
                        ),
                );
            }
            if !winfsp_installed {
                acc_card = acc_card.child(
                    div()
                        .px(theme::s_12())
                        .pb(theme::s_12())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(theme::s_12())
                        .child(
                            div()
                                .text_size(theme::fs_12())
                                .text_color(theme::diff_changed())
                                .child(t!("cloud.mount_winfsp_missing").into_owned()),
                        )
                        .child(
                            Button::new(
                                "overview-install-winfsp",
                                t!("cloud.mount_install_winfsp").into_owned(),
                            )
                            .icon(Icon::External)
                            .on_click(|_, _, _| {
                                open_web_url(drivecraft_core::WINFSP_URL);
                            }),
                        ),
                );
            }
        }
        col = col.child(acc_card);

        // Recent activity preview
        let mut act_card = Card::new()
            .title(t!("cloud.activity").into_owned())
            .icon(Icon::History);
        if recent.is_empty() {
            act_card = act_card.child(
                div()
                    .p(theme::s_12())
                    .text_size(theme::fs_13())
                    .text_color(theme::text_muted())
                    .child(t!("cloud.nothing_yet").into_owned()),
            );
        } else {
            for entry in &recent {
                act_card = act_card.child(render_activity_row(entry));
            }
        }
        col.child(act_card)
    }

    fn render_cloud_activity(
        &self,
        store_entity: &gpui::Entity<CloudStore>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let store = store_entity.read(cx);
        let syncing = store.syncing.clone();
        let entries: Vec<CloudEntry> = store.activity.iter().cloned().collect();

        let mut col = div().flex().flex_col().gap(theme::s_16());

        if let Some(s) = syncing {
            let mut live_card = Card::new()
                .title(format!("{} · {}", t!("cloud.status_syncing"), s.account))
                .icon(Icon::CloudSyncing)
                .child(
                    div()
                        .p(theme::s_12())
                        .flex()
                        .flex_col()
                        .gap(theme::s_8())
                        .child(
                            div()
                                .text_size(theme::fs_13())
                                .text_color(theme::text_muted())
                                .child(s.text),
                        )
                        .child(ProgressBar::new(s.fraction)),
                );
            for tr in s.current.iter().take(8) {
                let pct = tr
                    .fraction
                    .map_or_else(String::new, |f| format!("{:.0}%", f * 100.0));
                live_card = live_card.child(
                    div()
                        .px(theme::s_12())
                        .py(theme::s_6())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(theme::s_8())
                        .child(
                            div()
                                .text_size(theme::fs_12())
                                .text_color(theme::text())
                                .truncate()
                                .child(tr.path.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_subtle())
                                .child(pct),
                        ),
                );
            }
            col = col.child(live_card);
        }

        let mut log_card = Card::new()
            .title(t!("cloud.activity").into_owned())
            .icon(Icon::History)
            .child(
                div()
                    .p(theme::s_12())
                    .flex()
                    .justify_end()
                    .child(
                        Button::new("cloud-open-log", t!("cloud.open_log").into_owned())
                            .icon(Icon::External)
                            .on_click(|_, _, _| {
                                let log = drivecraft_core::Settings::log_file();
                                let _ = std::process::Command::new("explorer").arg(log).spawn();
                            }),
                    ),
            );
        if entries.is_empty() {
            log_card = log_card.child(
                div()
                    .p(theme::s_12())
                    .text_size(theme::fs_13())
                    .text_color(theme::text_muted())
                    .child(t!("cloud.nothing_yet").into_owned()),
            );
        } else {
            for entry in &entries {
                log_card = log_card.child(render_activity_row(entry));
            }
        }
        col.child(log_card)
    }

    fn render_cloud_account(
        &self,
        store_entity: &gpui::Entity<CloudStore>,
        account_id: &str,
        tab: CloudAccountTab,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let store = store_entity.read(cx);
        let Some(account) = store.account(account_id).cloned() else {
            return self.render_cloud_overview(store_entity, cx);
        };
        let storage = store.storage.get(account_id).copied();
        let busy = store
            .syncing
            .as_ref()
            .is_some_and(|s| s.account == account_id);

        let id_f = account.id.clone();
        let id_a = account.id.clone();
        let id_reload = account.id.clone();
        let id_reauth = account.id.clone();
        let prov_reauth = account.provider.clone();

        let mut col = div()
            .flex()
            .flex_col()
            .gap(theme::s_16())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_8())
                            .child(
                                div()
                                    .text_size(theme::fs_15())
                                    .font_weight(theme::FW_STRONG)
                                    .text_color(theme::text())
                                    .child(format!(
                                        "{} · {}",
                                        account.name,
                                        provider_label(&account.provider)
                                    )),
                            )
                            .child(
                                Button::new("acc-tab-folders", t!("cloud.folders").into_owned())
                                    .variant(if tab == CloudAccountTab::Folders {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Standard
                                    })
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        if let Some(p) = &mut this.pages.cloud {
                                            p.view = CloudView::Account {
                                                id: id_f.clone(),
                                                tab: CloudAccountTab::Folders,
                                            };
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("acc-tab-account", t!("cloud.account").into_owned())
                                    .variant(if tab == CloudAccountTab::Account {
                                        ButtonVariant::Primary
                                    } else {
                                        ButtonVariant::Standard
                                    })
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        if let Some(p) = &mut this.pages.cloud {
                                            p.view = CloudView::Account {
                                                id: id_a.clone(),
                                                tab: CloudAccountTab::Account,
                                            };
                                            cx.notify();
                                        }
                                    })),
                            ),
                    )
                    .when(tab == CloudAccountTab::Folders, |d| {
                        d.child(
                            Button::new("acc-reload-tree", t!("cloud.sync_now").into_owned())
                                .icon(Icon::Refresh)
                                .on_click(move |_, _, cx| {
                                    if let Some(s) = CloudStore::global(cx) {
                                        s.update(cx, |s, cx| s.reload_tree(&id_reload, cx));
                                    }
                                }),
                        )
                    }),
            );

        if account.needs_sign_in {
            col = col.child(
                Card::new()
                    .title(t!("cloud.status_sign_in").into_owned())
                    .icon(Icon::CloudError)
                    .child(
                        div().p(theme::s_12()).flex().justify_end().child(
                            Button::new("acc-reauth", t!("cloud.status_sign_in").into_owned())
                                .variant(ButtonVariant::Primary)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.open_cloud_dialog(
                                        CloudDialogKind::SignInAgain {
                                            account_id: id_reauth.clone(),
                                            provider_id: prov_reauth.clone(),
                                        },
                                        window,
                                        cx,
                                    );
                                })),
                        ),
                    ),
            );
        }

        match tab {
            CloudAccountTab::Folders => {
                if account.awaiting_selection {
                    let aid = account.id.clone();
                    col = col.child(
                        Card::new()
                            .title(t!("cloud.status_choose_folders").into_owned())
                            .icon(Icon::Folder)
                            .child(
                                div().p(theme::s_12()).flex().justify_end().child(
                                    Button::new(
                                        "acc-confirm-sel",
                                        t!("cloud.start_sync").into_owned(),
                                    )
                                    .variant(ButtonVariant::Primary)
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            if let Some(s) = CloudStore::global(cx) {
                                                s.read(cx)
                                                    .send(Command::ConfirmSelection(aid.clone()));
                                            }
                                            this.open_cloud_overview(false, window, cx);
                                        },
                                    )),
                                ),
                            ),
                    );
                }

                let mut tree_card = Card::new()
                    .title(t!("cloud.folders").into_owned())
                    .icon(Icon::Folder);
                if let Some(tree) = store.trees.get(&account.id) {
                    let mut rows = Vec::new();
                    collect_folder_rows(&account, tree, "", 0, &mut rows);
                    for row in rows {
                        tree_card = tree_card.child(row);
                    }
                }
                col.child(tree_card)
            }
            CloudAccountTab::Account => {
                let id_resync = account.id.clone();
                let id_signout = account.id.clone();
                let id_reauth2 = account.id.clone();
                let prov_reauth2 = account.provider.clone();
                let local_dir = account.local_dir.clone();
                let id_mount_toggle = account.id.clone();
                let mount_enabled = account.mount_enabled;
                let mount_letter = account.mount_letter;
                let winfsp_installed = store.winfsp_installed;
                let mount_info = store.mounts.get(&account.id).cloned();

                let mut info_card = Card::new()
                    .title(t!("cloud.account").into_owned())
                    .icon(Icon::Cloud)
                    .child(
                        div()
                            .p(theme::s_12())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(theme::fs_13())
                                    .text_color(theme::text())
                                    .child(account.local_dir.display().to_string()),
                            )
                            .child(
                                Button::new("acc-open-dir", t!("cloud.open_local").into_owned())
                                    .icon(Icon::Folder)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        let _ = std::fs::create_dir_all(&local_dir);
                                        this.open_path_in_active_tab(local_dir.clone(), window, cx);
                                    })),
                            ),
                    );
                if let Some((used, total)) = storage {
                    let frac = if total > 0 {
                        used as f32 / total as f32
                    } else {
                        0.0
                    };
                    info_card = info_card.child(
                        div()
                            .p(theme::s_12())
                            .flex()
                            .flex_col()
                            .gap(theme::s_6())
                            .child(
                                div()
                                    .text_size(theme::fs_12())
                                    .text_color(theme::text_muted())
                                    .child(format!(
                                        "{} / {}",
                                        format_cloud_bytes(used),
                                        format_cloud_bytes(total)
                                    )),
                            )
                            .child(ProgressBar::new(Some(frac)).storage(true)),
                    );
                }

                let mut mount_card = Card::new()
                    .title(t!("cloud.mount_title").into_owned())
                    .icon(Icon::Drive)
                    .child(
                        div()
                            .p(theme::s_12())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(theme::s_12())
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(theme::s_2())
                                    .child(
                                        div()
                                            .text_size(theme::fs_13())
                                            .font_weight(theme::FW_STRONG)
                                            .text_color(theme::text())
                                            .child(t!("cloud.mount_enable").into_owned()),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme::fs_12())
                                            .text_color(theme::text_muted())
                                            .child(t!("cloud.mount_enable_desc").into_owned()),
                                    ),
                            )
                            .child(
                                Switch::new("acc-mount-toggle", mount_enabled).on_toggle(
                                    move |next, _, cx| {
                                        if let Some(s) = CloudStore::global(cx) {
                                            s.read(cx).set_mount(
                                                id_mount_toggle.clone(),
                                                next,
                                                mount_letter,
                                            );
                                        }
                                    },
                                ),
                            ),
                    );

                if !winfsp_installed {
                    mount_card = mount_card.child(
                        div()
                            .px(theme::s_12())
                            .pb(theme::s_12())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(theme::s_12())
                            .child(
                                div()
                                    .text_size(theme::fs_12())
                                    .text_color(theme::diff_changed())
                                    .child(t!("cloud.mount_winfsp_missing").into_owned()),
                            )
                            .child(
                                Button::new(
                                    "acc-install-winfsp",
                                    t!("cloud.mount_install_winfsp").into_owned(),
                                )
                                .icon(Icon::Globe)
                                .on_click(|_, _, _| {
                                    crate::cloud_store::open_web_url(drivecraft_core::WINFSP_URL);
                                }),
                            ),
                    );
                } else {
                    // Drive letter selector: Auto + currently mounted letter + free letters (Z..=D)
                    let mut choices: Vec<Option<char>> = vec![None];
                    let current_letter = mount_info
                        .as_ref()
                        .and_then(|m| m.letter)
                        .or(mount_letter);
                    if let Some(c) = current_letter {
                        choices.push(Some(c));
                    }
                    for c in drivecraft_core::free_drive_letters() {
                        if !choices.contains(&Some(c)) {
                            choices.push(Some(c));
                        }
                    }

                    let mut letter_row = div()
                        .px(theme::s_12())
                        .pb(theme::s_12())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(theme::s_6())
                        .child(
                            div()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_muted())
                                .mr(theme::s_4())
                                .child(t!("cloud.mount_letter").into_owned()),
                        );

                    for choice in choices.into_iter().take(12) {
                        let id_letter = account.id.clone();
                        let selected = mount_letter == choice;
                        let label = match choice {
                            None => t!("cloud.mount_auto").into_owned(),
                            Some(c) => format!("{c}:"),
                        };
                        let btn_id = match choice {
                            None => "acc-mount-letter-auto".to_string(),
                            Some(c) => format!("acc-mount-letter-{c}"),
                        };
                        letter_row = letter_row.child(
                            Button::new(SharedString::from(btn_id), label)
                                .variant(if selected {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Standard
                                })
                                .on_click(move |_, _, cx| {
                                    if let Some(s) = CloudStore::global(cx) {
                                        s.read(cx).set_mount(id_letter.clone(), true, choice);
                                    }
                                }),
                        );
                    }
                    mount_card = mount_card.child(letter_row);

                    if let Some(info) = mount_info {
                        if info.mounted
                            && let Some(letter) = info.letter
                        {
                            let drive_path = std::path::PathBuf::from(format!("{letter}:\\"));
                            let drive_label = format!("{} ({letter}:)", info.volume_name);
                            let id_unmount = account.id.clone();
                            mount_card = mount_card.child(
                                div()
                                    .px(theme::s_12())
                                    .pb(theme::s_12())
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(theme::s_12())
                                    .child(
                                        div()
                                            .text_size(theme::fs_12())
                                            .font_weight(theme::FW_STRONG)
                                            .text_color(theme::synced())
                                            .child(drive_label),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(theme::s_8())
                                            .child(
                                                Button::new(
                                                    "acc-open-mount",
                                                    t!("cloud.mount_open_drive").into_owned(),
                                                )
                                                .icon(Icon::Drive)
                                                .variant(ButtonVariant::Primary)
                                                .on_click(cx.listener(
                                                    move |this, _: &ClickEvent, window, cx| {
                                                        this.open_path_in_active_tab(
                                                            drive_path.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                            )
                                            .child(
                                                Button::new(
                                                    "acc-unmount-drive",
                                                    t!("cloud.unmount_short").into_owned(),
                                                )
                                                .icon(Icon::Power)
                                                .on_click(move |_, _, cx| {
                                                    if let Some(s) = CloudStore::global(cx) {
                                                        s.read(cx).set_mount(
                                                            id_unmount.clone(),
                                                            false,
                                                            mount_letter,
                                                        );
                                                    }
                                                }),
                                            ),
                                    ),
                            );
                        } else if let Some(err) = info.error {
                            mount_card = mount_card.child(
                                div()
                                    .px(theme::s_12())
                                    .pb(theme::s_12())
                                    .text_size(theme::fs_12())
                                    .text_color(theme::danger())
                                    .child(err),
                            );
                        }
                    }
                }

                let actions_card = Card::new()
                    .title(t!("cloud.sync_now").into_owned())
                    .icon(Icon::Refresh)
                    .child(
                        div()
                            .p(theme::s_12())
                            .flex()
                            .items_center()
                            .gap(theme::s_8())
                            .child(
                                Button::new("acc-resync", t!("cloud.full_resync").into_owned())
                                    .disabled(busy)
                                    .on_click(move |_, _, cx| {
                                        if let Some(s) = CloudStore::global(cx) {
                                            s.read(cx)
                                                .send(Command::ForceResync(id_resync.clone()));
                                        }
                                    }),
                            )
                            .child(
                                Button::new(
                                    "acc-signin-again",
                                    t!("cloud.status_sign_in").into_owned(),
                                )
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| {
                                        this.open_cloud_dialog(
                                            CloudDialogKind::SignInAgain {
                                                account_id: id_reauth2.clone(),
                                                provider_id: prov_reauth2.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                Button::new("acc-signout", t!("cloud.sign_out").into_owned())
                                    .variant(ButtonVariant::DangerOutline)
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.open_cloud_dialog(
                                                CloudDialogKind::SignOut {
                                                    account_id: id_signout.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                            ),
                    );

                col.child(info_card).child(mount_card).child(actions_card)
            }
        }
    }

    fn open_path_in_active_tab(
        &mut self,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_pages_here();
        if let Some(store) = CloudStore::global(cx) {
            store.update(cx, |s, _| s.evict_trees());
        }
        let view = self.active_view().clone();
        view.update(cx, |e, cx| {
            e.navigate(path, arke_core::NavKind::New, cx);
        });
        self.focus_active(window, cx);
        cx.notify();
    }
}

fn collect_folder_rows(
    account: &Account,
    tree: &crate::cloud_store::FolderTree,
    path: &str,
    depth: usize,
    out: &mut Vec<AnyElement>,
) {
    let indent = theme::scaled_px(12. + depth as f32 * 20.);
    match tree.nodes.get(path) {
        None | Some(DirNode::Loading) => {
            out.push(
                div()
                    .pl(indent)
                    .py(theme::s_8())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(t!("cloud.status_starting").into_owned())
                    .into_any_element(),
            );
        }
        Some(DirNode::Failed(err)) => {
            out.push(
                div()
                    .pl(indent)
                    .py(theme::s_8())
                    .text_size(theme::fs_12())
                    .text_color(theme::danger())
                    .child(err.clone())
                    .into_any_element(),
            );
        }
        Some(DirNode::Loaded(children)) => {
            for name in children {
                let child_path = if path.is_empty() {
                    name.clone()
                } else {
                    format!("{path}/{name}")
                };
                let keep = account.keep_state(&child_path);
                let (pill_text, pill_color) = match keep {
                    KeepState::Kept => (t!("cloud.keep_synced").into_owned(), theme::synced()),
                    KeepState::Inherited => {
                        (t!("cloud.keep_included").into_owned(), theme::text_muted())
                    }
                    KeepState::Pending { keep: true } => (
                        t!("cloud.keep_pending_add").into_owned(),
                        theme::diff_changed(),
                    ),
                    KeepState::Pending { keep: false } => (
                        t!("cloud.keep_pending_remove").into_owned(),
                        theme::diff_changed(),
                    ),
                    KeepState::NotKept => (
                        t!("cloud.keep_online_only").into_owned(),
                        theme::text_subtle(),
                    ),
                };
                let aid_exp = account.id.clone();
                let path_exp = child_path.clone();
                let aid_sw = account.id.clone();
                let path_sw = child_path.clone();
                let is_on = keep.is_on();
                let enabled = keep != KeepState::Inherited;

                out.push(
                    div()
                        .id(SharedString::from(format!("cf-row-{child_path}")))
                        .pl(indent)
                        .pr(theme::s_12())
                        .py(theme::s_6())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(theme::s_8())
                        .child(
                            div()
                                .id(SharedString::from(format!("cf-exp-{child_path}")))
                                .flex()
                                .items_center()
                                .gap(theme::s_6())
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    if let Some(s) = CloudStore::global(cx) {
                                        s.update(cx, |s, cx| {
                                            s.toggle_tree_expand(&aid_exp, &path_exp, cx);
                                        });
                                    }
                                })
                                .child(
                                    svg()
                                        .path(Icon::ChevronRight.path())
                                        .size(theme::icon_sm())
                                        .text_color(theme::text_subtle()),
                                )
                                .child(
                                    svg()
                                        .path(Icon::Folder.path())
                                        .size(theme::icon())
                                        .text_color(if is_on {
                                            theme::signal()
                                        } else {
                                            theme::text_muted()
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(theme::fs_13())
                                        .text_color(theme::text())
                                        .child(name.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(theme::s_12())
                                .child(
                                    div()
                                        .text_size(theme::fs_11())
                                        .text_color(pill_color)
                                        .child(pill_text),
                                )
                                .child(
                                    Switch::new(
                                        SharedString::from(format!("cf-sw-{child_path}")),
                                        is_on,
                                    )
                                    .disabled(!enabled)
                                    .label(name.clone())
                                    .on_toggle(move |next, _, cx| {
                                        if let Some(s) = CloudStore::global(cx) {
                                            s.read(cx).send(Command::SetKeep {
                                                account: aid_sw.clone(),
                                                path: path_sw.clone(),
                                                keep: next,
                                            });
                                        }
                                    }),
                                ),
                        )
                        .into_any_element(),
                );
                if tree.expanded.contains(&child_path) {
                    collect_folder_rows(account, tree, &child_path, depth + 1, out);
                }
            }
        }
    }
}

fn render_activity_row(entry: &CloudEntry) -> gpui::Div {
    let (icon, color) = match entry.kind {
        CloudEntryKind::Success => (Icon::CloudPinned, theme::synced()),
        CloudEntryKind::Info => (Icon::Info, theme::text_subtle()),
        CloudEntryKind::Error => (Icon::CloudError, theme::danger()),
        CloudEntryKind::File(ChangeKind::Downloaded | ChangeKind::Uploaded) => {
            (Icon::CloudSyncing, theme::signal())
        }
        CloudEntryKind::File(ChangeKind::Conflict) => (Icon::Copy, theme::diff_changed()),
        CloudEntryKind::File(ChangeKind::DeletedHere | ChangeKind::DeletedOnline) => {
            (Icon::Trash, theme::text_muted())
        }
    };
    div()
        .px(theme::s_12())
        .py(theme::s_8())
        .flex()
        .items_center()
        .justify_between()
        .gap(theme::s_8())
        .child(
            div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .min_w_0()
                .child(svg().path(icon.path()).size(theme::icon()).text_color(color))
                .child(
                    div()
                        .text_size(theme::fs_13())
                        .text_color(theme::text())
                        .truncate()
                        .child(entry.text.clone()),
                ),
        )
        .child(
            div()
                .flex_none()
                .text_size(theme::fs_11())
                .text_color(theme::text_subtle())
                .child(entry.time.clone()),
        )
}
