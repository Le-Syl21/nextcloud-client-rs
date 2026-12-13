// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The libcloudproviders protocol over zbus, as
//! `CloudProvidersProviderExporter` and `CloudProvidersAccountExporter`
//! export it: an object manager at [`OBJECT_PATH`], the provider at
//! `<path>/Provider`, each folder at `<path>/Folder<n>` with the
//! `Account` interface, its menu (`org.gtk.Menus`, as
//! `g_dbus_connection_export_menu_model`) and its actions
//! (`org.gtk.Actions`, as `g_dbus_connection_export_action_group`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Signature, Value};

use super::{ACTIONS, AccountView, BUS_NAME, ICON_NAME, MenuItem, OBJECT_PATH, RECENT_MENU, menus};
use crate::tray::Action;

type OnAction = Arc<dyn Fn(Action) + Send + Sync>;

/// The views by object path, shared with the interfaces.
type Views = Arc<Mutex<HashMap<String, AccountView>>>;

fn owned(v: Value<'_>) -> OwnedValue {
    // Only values without file descriptors are built here.
    v.try_to_owned().expect("a value without file descriptors")
}

struct Provider;

#[zbus::interface(name = "org.freedesktop.CloudProviders.Provider")]
impl Provider {
    /// `cloud_providers_provider_exporter_set_name (APPLICATION_NAME)`.
    #[zbus(property)]
    fn name(&self) -> String {
        crate::autostart::APP_NAME.to_owned()
    }
}

struct Account {
    path: String,
    views: Views,
}

impl Account {
    fn view<T>(&self, f: impl FnOnce(&AccountView) -> T) -> T
    where
        T: Default,
    {
        self.views
            .lock()
            .unwrap()
            .get(&self.path)
            .map(f)
            .unwrap_or_default()
    }
}

#[zbus::interface(name = "org.freedesktop.CloudProviders.Account")]
impl Account {
    #[zbus(property)]
    fn name(&self) -> String {
        self.view(|v| v.name.clone())
    }
    #[zbus(property)]
    fn path(&self) -> String {
        self.view(|v| v.path.clone())
    }
    /// `g_icon_to_string` of a themed icon: its name.
    #[zbus(property)]
    fn icon(&self) -> String {
        ICON_NAME.to_owned()
    }
    #[zbus(property)]
    fn status(&self) -> i32 {
        self.view(|v| v.status)
    }
    #[zbus(property)]
    fn status_details(&self) -> String {
        self.view(|v| v.status_details.clone())
    }
}

/// The attributes and links of a menu item.
type ItemAttributes = HashMap<String, OwnedValue>;

/// One `(group, menu, items)` entry of `Start`.
type MenuEntry = (u32, u32, Vec<ItemAttributes>);

/// One `(group, menu, position, removed, added)` change of `Changed`.
type MenuChange = (u32, u32, u32, u32, Vec<ItemAttributes>);

fn menu_items(items: &[MenuItem]) -> Vec<HashMap<String, OwnedValue>> {
    items
        .iter()
        .map(|i| {
            let mut m = HashMap::new();
            match i {
                MenuItem::Item {
                    label,
                    action,
                    target,
                } => {
                    m.insert("label".to_owned(), owned(Value::from(label.as_str())));
                    if let Some(a) = action {
                        m.insert("action".to_owned(), owned(Value::from(a.as_str())));
                    }
                    if let Some(t) = target {
                        m.insert("target".to_owned(), owned(Value::from(t.as_str())));
                    }
                }
                MenuItem::Section(n) => {
                    m.insert(":section".to_owned(), owned(Value::from((0u32, *n))));
                }
                MenuItem::Submenu(label, n) => {
                    m.insert("label".to_owned(), owned(Value::from(label.as_str())));
                    m.insert(":submenu".to_owned(), owned(Value::from((0u32, *n))));
                }
            }
            m
        })
        .collect()
}

struct Menus {
    path: String,
    views: Views,
}

#[zbus::interface(name = "org.gtk.Menus")]
impl Menus {
    /// All the menus are in group 0.
    fn start(&self, subscriptions: Vec<u32>) -> Vec<MenuEntry> {
        if !subscriptions.contains(&0) {
            return Vec::new();
        }
        let recent = self
            .views
            .lock()
            .unwrap()
            .get(&self.path)
            .map(|v| v.recent.clone())
            .unwrap_or_default();
        menus(&recent)
            .iter()
            .enumerate()
            .map(|(n, items)| (0, n as u32, menu_items(items)))
            .collect()
    }

    fn end(&self, _subscriptions: Vec<u32>) {}

    /// `(group, menu, position, removed, added)`.
    #[zbus(signal)]
    async fn changed(emitter: &SignalEmitter<'_>, changes: Vec<MenuChange>) -> zbus::Result<()>;
}

/// `(enabled, parameter type, state)` of `Describe`.
type ActionDescription = (bool, Signature, Vec<OwnedValue>);

struct Actions {
    path: String,
    views: Views,
    on_action: OnAction,
}

impl Actions {
    fn describe_one(&self, name: &str, takes_string: bool) -> ActionDescription {
        let parameter = if takes_string {
            Signature::Str
        } else {
            Signature::Unit
        };
        let state = if name == "pause" {
            let paused = self
                .views
                .lock()
                .unwrap()
                .get(&self.path)
                .is_some_and(|v| v.paused);
            vec![owned(Value::from(paused))]
        } else {
            Vec::new()
        };
        (true, parameter, state)
    }
}

#[zbus::interface(name = "org.gtk.Actions")]
impl Actions {
    fn list(&self) -> Vec<String> {
        ACTIONS.iter().map(|(n, _)| (*n).to_owned()).collect()
    }

    fn describe(&self, action: String) -> zbus::fdo::Result<ActionDescription> {
        ACTIONS
            .iter()
            .find(|(n, _)| *n == action)
            .map(|(n, s)| self.describe_one(n, *s))
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no action {action}")))
    }

    fn describe_all(&self) -> HashMap<String, ActionDescription> {
        ACTIONS
            .iter()
            .map(|(n, s)| ((*n).to_owned(), self.describe_one(n, *s)))
            .collect()
    }

    fn activate(
        &self,
        action: String,
        parameter: Vec<OwnedValue>,
        _platform_data: HashMap<String, OwnedValue>,
    ) {
        let parameter = parameter
            .first()
            .and_then(|v| <&str>::try_from(v).ok().map(str::to_owned));
        let view = self.views.lock().unwrap().get(&self.path).cloned();
        if let Some(view) = view
            && let Some(a) = super::action_for(&action, parameter.as_deref(), &view)
        {
            (self.on_action)(a);
        }
    }

    /// `pause` is the only stateful action: setting its state activates it
    /// when the state differs.
    fn set_state(
        &self,
        action: String,
        value: OwnedValue,
        _platform_data: HashMap<String, OwnedValue>,
    ) {
        let Ok(paused) = bool::try_from(&value) else {
            return;
        };
        let view = self.views.lock().unwrap().get(&self.path).cloned();
        if action == "pause"
            && let Some(view) = view
            && view.paused != paused
        {
            (self.on_action)(Action::SetFolderPaused(view.alias, paused));
        }
    }

    /// `(removed, enabled changes, state changes, added)`.
    #[zbus(signal)]
    async fn changed(
        emitter: &SignalEmitter<'_>,
        removals: Vec<String>,
        enable_changes: HashMap<String, bool>,
        state_changes: HashMap<String, OwnedValue>,
        additions: HashMap<String, ActionDescription>,
    ) -> zbus::Result<()>;
}

/// The export: owns the bus name while it lives.
pub struct Exporter {
    conn: zbus::blocking::Connection,
    views: Views,
    on_action: OnAction,
}

fn account_path(object: &str) -> String {
    format!("{OBJECT_PATH}/{object}")
}

impl Exporter {
    /// `g_bus_own_name` on the session bus, then the provider object.
    pub fn new(on_action: impl Fn(Action) + Send + Sync + 'static) -> zbus::Result<Self> {
        Self::with_connection(zbus::blocking::connection::Builder::session()?, on_action)
    }

    /// The same on another bus (tests).
    pub fn with_connection(
        builder: zbus::blocking::connection::Builder<'_>,
        on_action: impl Fn(Action) + Send + Sync + 'static,
    ) -> zbus::Result<Self> {
        let conn = builder
            .name(BUS_NAME)?
            .serve_at(OBJECT_PATH, zbus::fdo::ObjectManager)?
            .serve_at(format!("{OBJECT_PATH}/Provider"), Provider)?
            .build()?;
        Ok(Self {
            conn,
            views: Default::default(),
            on_action: Arc::new(on_action),
        })
    }

    /// `slotFolderListChanged` and the wrappers' updates: exports the new
    /// folders, removes the gone ones, and tells what changed.
    pub fn update(&mut self, views: &[AccountView]) {
        if let Err(e) = self.try_update(views) {
            log::warn!(target: "nextcloud.cloudprovider.integration", "cloud providers export: {e}");
        }
    }

    fn try_update(&mut self, views: &[AccountView]) -> zbus::Result<()> {
        let server = self.conn.object_server();
        let wanted: HashMap<String, &AccountView> =
            views.iter().map(|v| (account_path(&v.object), v)).collect();
        let current: Vec<String> = self.views.lock().unwrap().keys().cloned().collect();
        for path in current.iter().filter(|p| !wanted.contains_key(*p)) {
            server.remove::<Actions, _>(path.as_str())?;
            server.remove::<Menus, _>(path.as_str())?;
            server.remove::<Account, _>(path.as_str())?;
            self.views.lock().unwrap().remove(path);
        }
        for (path, view) in wanted {
            let old = self
                .views
                .lock()
                .unwrap()
                .insert(path.clone(), view.clone());
            let Some(old) = old else {
                // The menu and actions first: the object manager announces
                // the account with all its interfaces.
                server.at(
                    path.as_str(),
                    Menus {
                        path: path.clone(),
                        views: self.views.clone(),
                    },
                )?;
                server.at(
                    path.as_str(),
                    Actions {
                        path: path.clone(),
                        views: self.views.clone(),
                        on_action: self.on_action.clone(),
                    },
                )?;
                server.at(
                    path.as_str(),
                    Account {
                        path: path.clone(),
                        views: self.views.clone(),
                    },
                )?;
                continue;
            };
            let account = server.interface::<_, Account>(path.as_str())?;
            let emitter = account.signal_emitter();
            let a = account.get();
            zbus::block_on(async {
                if old.name != view.name {
                    a.name_changed(emitter).await?;
                }
                if old.path != view.path {
                    a.path_changed(emitter).await?;
                }
                if old.status != view.status {
                    a.status_changed(emitter).await?;
                }
                if old.status_details != view.status_details {
                    a.status_details_changed(emitter).await?;
                }
                zbus::Result::Ok(())
            })?;
            if old.recent != view.recent {
                let removed = super::menus(&old.recent)[RECENT_MENU as usize].len() as u32;
                let added = menu_items(&super::menus(&view.recent)[RECENT_MENU as usize]);
                let menus = server.interface::<_, Menus>(path.as_str())?;
                zbus::block_on(Menus::changed(
                    menus.signal_emitter(),
                    vec![(0, RECENT_MENU, 0, removed, added)],
                ))?;
            }
            if old.paused != view.paused {
                let actions = server.interface::<_, Actions>(path.as_str())?;
                let state = HashMap::from([("pause".to_owned(), owned(Value::from(view.paused)))]);
                zbus::block_on(Actions::changed(
                    actions.signal_emitter(),
                    Vec::new(),
                    HashMap::new(),
                    state,
                    HashMap::new(),
                ))?;
            }
        }
        Ok(())
    }
}
