//! Method group extracted from `root.rs` so `AceApp` stays the GPUI entity.

use crate::gui::root::{
    new_input, read_input_val, refresh_draft_placeholders, set_input_val, AceApp,
};
use crate::gui::runtime::expand_home;
use crate::gui::state::{ConfirmAction, ModalState};
use crate::i18n::{t, t_str, tf, Msg};
use ace_core::{ConnectionInfo, EngineKind, FavoriteNode, TimeZoneMode};
use ace_store::{
    export_favorites_plist, import_favorites_plist, load_password, save_favorites, save_password,
};
use gpui_kit::*;
use uuid::Uuid;

impl AceApp {
    pub(crate) fn load_favorite(
        &mut self,
        info: &ConnectionInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Retrieve saved passwords from local credential store (falling back to in-struct password)
        let saved_pwd = load_password(&info.id.to_string()).ok().flatten();
        let resolved_pwd = saved_pwd.or_else(|| info.password.clone());
        let saved_ssh_pwd = load_password(&format!("{}:ssh", info.id)).ok().flatten();

        let (
            name_in,
            host_in,
            port_in,
            user_in,
            pwd_in,
            db_in,
            sock_in,
            ssh_host_in,
            ssh_user_in,
            ssh_port_in,
            ssh_key_in,
            ssh_remote_in,
            ssh_pwd_in,
            aws_prof_in,
            aws_reg_in,
            v_host_in,
            v_port_in,
            v_oidc_in,
            v_mount_in,
            v_role_in,
            ssl_key_in,
            ssl_cert_in,
            ssl_ca_in,
            tz_in,
        ) = {
            let d = &mut self.active_tab_mut().draft;
            d.selected_favorite = Some(info.id);
            d.selected_group = None;
            d.engine = info.engine;
            d.method = info.method;
            d.color_index = info.color_index;
            d.timezone = info.timezone.clone();
            d.use_ssl = info.ssl.enabled;
            d.verify_server_cert = info.ssl.verify_server_cert;
            d.request_rsa_key = info.ssl.request_rsa_key;
            d.allow_data_local_infile = info.allow_data_local_infile;
            d.enable_cleartext_plugin = info.enable_cleartext_plugin;
            d.use_compression = info.use_compression;
            d.retained_password = resolved_pwd.clone();
            d.form_error = None;
            d.test_status = None;
            (
                d.inputs.name.clone(),
                d.inputs.host.clone(),
                d.inputs.port.clone(),
                d.inputs.user.clone(),
                d.inputs.password.clone(),
                d.inputs.database.clone(),
                d.inputs.socket.clone(),
                d.inputs.ssh_host.clone(),
                d.inputs.ssh_user.clone(),
                d.inputs.ssh_port.clone(),
                d.inputs.ssh_key.clone(),
                d.inputs.ssh_remote_socket.clone(),
                d.inputs.ssh_password.clone(),
                d.inputs.aws_profile.clone(),
                d.inputs.aws_region.clone(),
                d.inputs.vault_host.clone(),
                d.inputs.vault_port.clone(),
                d.inputs.vault_oidc.clone(),
                d.inputs.vault_mount.clone(),
                d.inputs.vault_role.clone(),
                d.inputs.ssl_key.clone(),
                d.inputs.ssl_cert.clone(),
                d.inputs.ssl_ca.clone(),
                d.inputs.timezone_fixed.clone(),
            )
        };

        set_input_val(&name_in, info.name.clone(), window, cx);
        set_input_val(&host_in, info.host.clone(), window, cx);
        set_input_val(
            &port_in,
            if info.port == 0 {
                ConnectionInfo::default_port_for_engine(info.engine).to_string()
            } else {
                info.port.to_string()
            },
            window,
            cx,
        );
        set_input_val(&user_in, info.user.clone(), window, cx);
        set_input_val(&pwd_in, resolved_pwd.unwrap_or_default(), window, cx);
        set_input_val(
            &db_in,
            info.database.clone().unwrap_or_default(),
            window,
            cx,
        );
        set_input_val(
            &sock_in,
            info.socket_path.clone().unwrap_or_default(),
            window,
            cx,
        );

        if let Some(ssh) = &info.ssh {
            set_input_val(&ssh_host_in, ssh.host.clone(), window, cx);
            set_input_val(&ssh_user_in, ssh.user.clone(), window, cx);
            set_input_val(&ssh_port_in, ssh.port.to_string(), window, cx);
            set_input_val(
                &ssh_key_in,
                ssh.private_key_path.clone().unwrap_or_default(),
                window,
                cx,
            );
            set_input_val(
                &ssh_remote_in,
                ssh.remote_socket_path.clone().unwrap_or_default(),
                window,
                cx,
            );
            set_input_val(
                &ssh_pwd_in,
                saved_ssh_pwd
                    .or_else(|| ssh.password.clone())
                    .unwrap_or_default(),
                window,
                cx,
            );
        }

        set_input_val(
            &aws_prof_in,
            info.aws.profile.clone().unwrap_or_else(|| "default".into()),
            window,
            cx,
        );
        set_input_val(
            &aws_reg_in,
            info.aws.region.clone().unwrap_or_default(),
            window,
            cx,
        );
        set_input_val(
            &v_host_in,
            info.vault.host.clone().unwrap_or_default(),
            window,
            cx,
        );
        set_input_val(&v_port_in, info.vault.port.to_string(), window, cx);
        set_input_val(
            &v_oidc_in,
            info.vault
                .oidc_mount
                .clone()
                .unwrap_or_else(|| "oidc".into()),
            window,
            cx,
        );
        set_input_val(
            &v_mount_in,
            info.vault
                .mount_path
                .clone()
                .unwrap_or_else(|| "databases_credentials".into()),
            window,
            cx,
        );
        set_input_val(
            &v_role_in,
            info.vault.role.clone().unwrap_or_default(),
            window,
            cx,
        );
        set_input_val(
            &ssl_key_in,
            info.ssl.client_key_path.clone().unwrap_or_default(),
            window,
            cx,
        );
        set_input_val(
            &ssl_cert_in,
            info.ssl.client_cert_path.clone().unwrap_or_default(),
            window,
            cx,
        );
        set_input_val(
            &ssl_ca_in,
            info.ssl.ca_cert_path.clone().unwrap_or_default(),
            window,
            cx,
        );

        if let TimeZoneMode::Fixed(id) = &info.timezone {
            set_input_val(&tz_in, id.clone(), window, cx);
        }

        refresh_draft_placeholders(&self.active_tab().draft, window, cx);
        cx.notify();
    }

    pub(crate) fn quick_connect_blank(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let blank = ConnectionInfo::mysql_local();
        self.load_favorite(&blank, window, cx);
        let d = &mut self.active_tab_mut().draft;
        d.selected_favorite = None;
        d.selected_group = None;
        d.retained_password = None;
        let name_in = d.inputs.name.clone();
        set_input_val(&name_in, "", window, cx);
        cx.notify();
    }

    pub(crate) fn toggle_favorite_group(&mut self, group_id: Uuid, cx: &mut Context<Self>) {
        if let Some(FavoriteNode::Group { expanded, .. }) = self.favorites.find_mut(group_id) {
            *expanded = !*expanded;
        }
        let d = &mut self.active_tab_mut().draft;
        d.selected_group = Some(group_id);
        d.selected_favorite = None;
        let _ = save_favorites(&self.favorites);
        cx.notify();
    }

    pub(crate) fn save_current_favorite(&mut self, cx: &mut Context<Self>) {
        let mut info = self.build_form_info(cx);
        if info.name.trim().is_empty() {
            info.name = if info.engine == EngineKind::Sqlite {
                "SQLite DB".into()
            } else {
                format!("{}@{}", info.user, info.display_host())
            };
        }
        let secret_pwd = info.password.clone();
        let selected_fav = self.active_tab().draft.selected_favorite;
        let selected_group = self.active_tab().draft.selected_group;

        let target_id = if let Some(id) = selected_fav {
            if let Some(FavoriteNode::Connection { info: existing }) = self.favorites.find_mut(id) {
                info.id = existing.id;
                let mut stored = info.without_secrets();
                stored.keychain_id = Some(existing.id.to_string());
                *existing = stored;
                existing.id
            } else {
                info.id = Uuid::new_v4();
                let mut stored = info.without_secrets();
                stored.keychain_id = Some(info.id.to_string());
                self.insert_favorite_node(selected_group, FavoriteNode::connection(stored));
                info.id
            }
        } else {
            info.id = Uuid::new_v4();
            let mut stored = info.without_secrets();
            stored.keychain_id = Some(info.id.to_string());
            self.insert_favorite_node(selected_group, FavoriteNode::connection(stored));
            info.id
        };

        let passwords_saved = save_favorite_passwords(target_id, &info);
        let favorite_saved = save_favorites(&self.favorites).is_ok();
        let d = &mut self.active_tab_mut().draft;
        d.selected_favorite = Some(target_id);
        d.retained_password = secret_pwd;
        d.test_status = Some((
            passwords_saved && favorite_saved,
            t_str(if !favorite_saved {
                Msg::FavoriteSaveFailed
            } else if !passwords_saved {
                Msg::FavoritePasswordSaveFailed
            } else {
                Msg::FavoriteSaved
            })
            .to_owned(),
        ));
        cx.notify();
    }

    pub(crate) fn insert_favorite_node(&mut self, group_id: Option<Uuid>, node: FavoriteNode) {
        if let Some(gid) = group_id {
            if let Some(FavoriteNode::Group {
                children, expanded, ..
            }) = self.favorites.find_mut(gid)
            {
                *expanded = true;
                children.push(node);
                return;
            }
        }
        if let Some(FavoriteNode::Group { children, .. }) = self.favorites.roots.first_mut() {
            children.push(node);
        } else {
            self.favorites.add_root(node);
        }
    }

    pub(crate) fn duplicate_selected_favorite(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.active_tab().draft.selected_favorite {
            if let Some(new_id) = self.favorites.duplicate_connection(id) {
                let _ = save_favorites(&self.favorites);
                if let Some(info) = self
                    .favorites
                    .all_connections()
                    .into_iter()
                    .find(|c| c.id == new_id)
                    .cloned()
                {
                    self.load_favorite(&info, window, cx);
                }
            }
        }
    }

    pub(crate) fn request_delete_selected_favorite(&mut self, cx: &mut Context<Self>) {
        let target = self
            .active_tab()
            .draft
            .selected_favorite
            .or(self.active_tab().draft.selected_group);
        if let Some(id) = target {
            self.modal = Some(ModalState::Confirm {
                title: t_str(Msg::DeleteFavorite).to_string(),
                message: t_str(Msg::DeleteFavoriteMessage).to_string(),
                confirm_label: t_str(Msg::Delete).to_string(),
                sql: None,
                action: ConfirmAction::DeleteFavorite(id),
            });
            cx.notify();
        }
    }

    pub(crate) fn open_new_group_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.modal = Some(ModalState::NewGroup {
            name: new_input(window, cx, "", t(Msg::GroupName), false),
        });
        cx.notify();
    }

    pub(crate) fn commit_new_group(&mut self, cx: &mut Context<Self>) {
        if let Some(ModalState::NewGroup { name }) = self.modal.take() {
            let group_name = read_input_val(&name, cx);
            let group_name = group_name.trim();
            if !group_name.is_empty() {
                self.favorites.add_root(FavoriteNode::group(group_name));
                let _ = save_favorites(&self.favorites);
            }
            cx.notify();
        }
    }

    pub(crate) fn open_favorites_plist_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.modal = Some(ModalState::FavoritesPlist {
            path: new_input(
                window,
                cx,
                expand_home("~/Documents/AceFavorites.plist"),
                "~/Documents/AceFavorites.plist",
                false,
            ),
            status: None,
        });
        cx.notify();
    }

    pub(crate) fn commit_export_plist(&mut self, cx: &mut Context<Self>) {
        let path_str = match &self.modal {
            Some(ModalState::FavoritesPlist { path, .. }) => expand_home(&read_input_val(path, cx)),
            _ => return,
        };
        let msg = match export_favorites_plist(&self.favorites, std::path::Path::new(&path_str)) {
            Ok(()) => tf(Msg::ExportedFavoritesTo, &[("path", &path_str)]),
            Err(e) => tf(Msg::ExportFailed, &[("error", &e.to_string())]),
        };
        if let Some(ModalState::FavoritesPlist { status, .. }) = self.modal.as_mut() {
            *status = Some(msg);
        }
        cx.notify();
    }

    pub(crate) fn commit_import_plist(&mut self, cx: &mut Context<Self>) {
        let path_str = match &self.modal {
            Some(ModalState::FavoritesPlist { path, .. }) => expand_home(&read_input_val(path, cx)),
            _ => return,
        };
        let msg = match import_favorites_plist(std::path::Path::new(&path_str)) {
            Ok(tree) => {
                let count = tree.all_connections().len();
                for root in tree.roots {
                    self.favorites.add_root(root);
                }
                let _ = save_favorites(&self.favorites);
                tf(
                    Msg::ImportedConnectionsFrom,
                    &[("count", &count.to_string()), ("path", &path_str)],
                )
            }
            Err(e) => tf(Msg::ImportFailed, &[("error", &e.to_string())]),
        };
        if let Some(ModalState::FavoritesPlist { status, .. }) = self.modal.as_mut() {
            *status = Some(msg);
        }
        cx.notify();
    }

    // ─── Test Connection & Connect ──────────────────────────────────────────
}


pub(crate) fn save_favorite_passwords(id: Uuid, info: &ConnectionInfo) -> bool {
    let database = info.password.as_deref().filter(|password| !password.is_empty());
    let ssh = info.ssh.as_ref().and_then(|ssh| ssh.password.as_deref()).filter(|password| !password.is_empty());
    let database_saved = database.is_none_or(|password| save_password(&id.to_string(), password).is_ok());
    let ssh_saved = ssh.is_none_or(|password| save_password(&format!("{id}:ssh"), password).is_ok());
    database_saved && ssh_saved
}
