// Copyright 2024 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use cosmic::iced::core::text::Wrapping;
use cosmic::iced::{Alignment, Length, Subscription, color, event, keyboard, mouse, touch, window};
use cosmic::widget::space::horizontal as horizontal_space;
use cosmic::widget::{self, settings, text};
use cosmic::{Apply, Element, Task, theme};
use cosmic_settings_bluetooth_subscription::*;
use cosmic_settings_page::{self as page, Section, section};
use futures::channel::oneshot;
use futures::{SinkExt, StreamExt};
use slotmap::SlotMap;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use zbus::OwnedObjectPath;

#[cfg(test)]
use crate::service_manager::MockServiceManager;
use crate::service_manager::ServiceManagerHandle;

static BLUETOOTH_PAGE_LABEL: LazyLock<String> = LazyLock::new(|| fl!("bluetooth"));

/// The search for devices stops after this time without input.
const IDLE_TIMEOUT: Duration = Duration::from_secs(180);
/// The search stops when another window had the focus for this long.
const UNFOCUSED_TIMEOUT: Duration = Duration::from_secs(10);

/// Decides when the search for devices has to stop, as it uses much power.
struct ScanTimer {
    last_input: Instant,
    unfocused: Option<Instant>,
    /// Only the last timer that was started counts.
    generation: u64,
}

impl Default for ScanTimer {
    fn default() -> Self {
        Self {
            last_input: Instant::now(),
            unfocused: None,
            generation: 0,
        }
    }
}

impl ScanTimer {
    fn deadline(&self) -> Instant {
        let idle = self.last_input + IDLE_TIMEOUT;
        self.unfocused
            .map_or(idle, |since| idle.min(since + UNFOCUSED_TIMEOUT))
    }

    /// Starts a timer that replaces the one before.
    fn start(&mut self, end: Instant) -> Task<Message> {
        self.generation += 1;
        let generation = self.generation;
        cosmic::task::future(async move {
            tokio::time::sleep_until(end.into()).await;
            Message::ScanTimer(generation)
        })
    }
}

enum Dialog {
    RequestConfirmation {
        device: String,
        passkey: u32,
        response: oneshot::Sender<bool>,
    },
    DisplayPasskey {
        device: String,
        passkey: u32,
        entered: u16,
    },
    DisplayPinCode {
        device: String,
        pincode: String,
    },
    RenameDevice {
        path: OwnedObjectPath,
        name: String,
    },
}

#[derive(Default)]
pub struct Model {
    active: Active,
    adapters: HashMap<OwnedObjectPath, Adapter>,
    selected_adapter: Option<OwnedObjectPath>,
    devices: HashMap<OwnedObjectPath, Device>,
    popup_device: Option<OwnedObjectPath>,
    popup_setting: bool,
    /// The search for devices was stopped to save power.
    scan_paused: bool,
}

impl Model {
    pub fn clear(&mut self) {
        self.scan_paused = false;
        self.adapters.clear();
        self.selected_adapter = None;
        self.devices.clear();
        self.popup_device = None;
        self.popup_setting = false;
    }

    /// Updates known adapters, and selects an adapter if no adapter was selected.
    pub fn set_adapters(
        &mut self,
        adapters: HashMap<OwnedObjectPath, Adapter>,
    ) -> Option<OwnedObjectPath> {
        self.adapters = adapters;
        self.update_status();

        if self.selected_adapter.is_none() && self.adapters.len() == 1 {
            return self.adapters.keys().next().cloned();
        }

        None
    }

    fn update_status(&mut self) {
        self.active = if let Some((_, adapter)) = self.get_selected_adapter() {
            adapter.enabled
        } else if self
            .adapters
            .values()
            .any(|adapter| matches!(adapter.enabled, Active::Enabled | Active::Enabling))
        {
            Active::Enabled
        } else {
            Active::Disabled
        }
    }

    // Updates an adapter, and initiates discovery if an existing adapter is enabled.
    fn updated_adapter(
        &mut self,
        path: OwnedObjectPath,
        update: Vec<AdapterUpdate>,
        connection: zbus::Connection,
    ) -> Option<impl Future<Output = Event> + Send + 'static> {
        if let Some(existing) = self.adapters.get_mut(&path) {
            tracing::debug!("Adapter {} updated: {update:#?}", existing.address);
            existing.update(update);
        }

        self.update_status();

        if !self.scan_paused
            && let Some((path, existing)) = self.get_selected_adapter_mut()
            && existing.enabled == Active::Enabled
            && existing.scanning == Active::Disabled
        {
            existing.scanning = Active::Enabling;
            return Some(start_discovery(connection, path));
        }

        None
    }

    fn adapter_connected(&self, adapter_path: &OwnedObjectPath) -> bool {
        self.devices
            .iter()
            .any(|(path, device)| path.starts_with(adapter_path.as_str()) && device.is_connected())
    }

    fn get_selected_adapter(&self) -> Option<(&'_ OwnedObjectPath, &'_ Adapter)> {
        if let Some(iface) = &self.selected_adapter {
            self.adapters.get_key_value(iface)
        } else {
            None
        }
    }

    fn devices_for_adapter<'a>(
        &'a self,
        adapter_path: &'a OwnedObjectPath,
    ) -> impl Iterator<Item = (&'a OwnedObjectPath, &'a Device)> {
        self.devices.iter().filter_map(|(path, device)| {
            if device.adapter.eq(adapter_path) {
                Some((path, device))
            } else {
                None
            }
        })
    }

    fn get_selected_adapter_mut(&mut self) -> Option<(OwnedObjectPath, &'_ mut Adapter)> {
        if let Some(path) = &self.selected_adapter {
            self.adapters
                .get_mut(path)
                .map(|adapter| (path.to_owned(), adapter))
        } else {
            None
        }
    }
}

#[derive(Default)]
pub struct Page {
    model: Model,

    connection: Option<zbus::Connection>,
    dialog: Option<Dialog>,
    heading: String,
    scan_timer: ScanTimer,
    /// Lets a start of the search wait for a stop that is still running.
    scan_lock: Arc<tokio::sync::Mutex<()>>,

    // Set to true when the org.bluez dbus service is unknown.
    bluez_service_unknown: bool,
    service_is_enabled: bool,
    service_is_active: bool,

    subscription: Option<tokio::sync::oneshot::Sender<()>>,

    service_manager: ServiceManagerHandle,
}

impl page::Page<crate::pages::Message> for Page {
    fn info(&self) -> page::Info {
        page::Info::new("bluetooth", "bluetooth-symbolic")
            .title(fl!("bluetooth"))
            .description(fl!("xdg-entry-bluetooth-comment"))
    }

    fn header(&self) -> Option<Element<'_, crate::pages::Message>> {
        if self.model.adapters.len() > 1 {
            let (_, adapter) = self.model.get_selected_adapter()?;
            return Some(crate::widget::sub_page_header(
                &adapter.alias,
                BLUETOOTH_PAGE_LABEL.as_str(),
                Message::SelectAdapter(None).into(),
            ));
        }

        None
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![
            sections.insert(status()),
            sections.insert(multiple_adapter()),
            sections.insert(connected_devices()),
            sections.insert(available_devices()),
        ])
    }

    fn on_enter(&mut self) -> cosmic::Task<crate::pages::Message> {
        self.model.scan_paused = false;
        self.scan_timer.last_input = Instant::now();
        self.scan_timer.unfocused = None;
        let deadline = self.scan_timer.deadline();
        let timer = self.scan_timer.start(deadline);

        // TODO start stream for new device
        let connect = cosmic::task::future(async move {
            match zbus::Connection::system().await {
                Ok(connection) => Message::DBusConnect(connection),
                Err(why) => Message::DBusConnectFailed(why),
            }
        })
        .chain(cosmic::Task::done(Message::SelectAdapter(None).into()));

        Task::batch([connect, timer.map(Into::into)])
    }

    fn subscription(&self, _core: &cosmic::Core) -> Subscription<crate::pages::Message> {
        event::listen_with(|event, _status, _id| {
            let message = match event {
                cosmic::iced::Event::Window(window::Event::Focused) => Message::Focused(true),
                cosmic::iced::Event::Window(window::Event::Unfocused) => Message::Focused(false),
                cosmic::iced::Event::Touch(touch::Event::FingerPressed { .. })
                | cosmic::iced::Event::Mouse(
                    mouse::Event::ButtonPressed(_) | mouse::Event::WheelScrolled { .. },
                )
                | cosmic::iced::Event::Keyboard(keyboard::Event::KeyPressed { .. }) => {
                    Message::Input
                }
                _ => return None,
            };
            Some(message.into())
        })
    }

    fn on_leave(&mut self) -> Task<crate::pages::Message> {
        let mut task = Task::none();
        // A timer that is still running has no effect.
        self.scan_timer.generation += 1;

        if let Some(cancel) = self.subscription.take() {
            _ = cancel.send(());
        }

        if let Some(connection) = self.connection.take() {
            let adapters = self.model.adapters.clone();

            // Execute within task to ensure it completes before the app exits.
            task = Task::future(async move {
                for (path, _) in adapters {
                    stop_discovery(connection.clone(), path.clone()).await;
                }
                _ = agent::unregister(connection).await;
            })
            .discard();
        }

        self.model.clear();

        task
    }

    fn back(&self) -> Option<crate::pages::Message> {
        let message = match self.dialog {
            Some(Dialog::RenameDevice { .. }) => Message::RenameDeviceCancel,
            Some(_) => Message::PinCancel,
            None if self.model.popup_device.is_some() => Message::PopupDevice(None),
            // The header leads back to the list of adapters
            None if self.header().is_some() => Message::SelectAdapter(None),
            None => return None,
        };
        Some(message.into())
    }

    fn dialog(&self) -> Option<Element<'_, crate::pages::Message>> {
        match self.dialog.as_ref()? {
            Dialog::RequestConfirmation {
                device, passkey, ..
            } => {
                let description = widget::text::body(fl!(
                    "bluetooth-confirm-pin",
                    "description",
                    device = device
                ))
                .wrapping(Wrapping::Word);

                let pin = widget::text::title1(itoa::Buffer::new().format(*passkey).to_owned())
                    .width(Length::Fill)
                    .align_x(Alignment::Center)
                    .wrapping(Wrapping::None);

                let control = widget::column::with_capacity(2)
                    .push(description)
                    .push(pin)
                    .spacing(theme::spacing().space_xxs);

                let confirm_button =
                    widget::button::suggested(fl!("confirm")).on_press(Message::PinConfirm);

                let cancel_button =
                    widget::button::standard(fl!("cancel")).on_press(Message::PinCancel);

                let dialog = widget::dialog()
                    .title(fl!("bluetooth-confirm-pin"))
                    .control(control)
                    .primary_action(confirm_button)
                    .secondary_action(cancel_button)
                    .apply(Element::from)
                    .map(Into::into);

                Some(dialog)
            }

            Dialog::DisplayPasskey {
                device,
                passkey,
                entered,
            } => {
                let description = widget::text::body(fl!(
                    "bluetooth-display-passkey",
                    "description",
                    device = device
                ))
                .wrapping(Wrapping::Word);

                let passkey_str = format!("{passkey:06}");
                let entered = *entered as usize;

                let pin = widget::text::title1(passkey_str)
                    .width(Length::Fill)
                    .align_x(Alignment::Center)
                    .wrapping(Wrapping::None);

                let mut control = widget::column::with_capacity(3).push(description).push(pin);

                // Only show the key progress counter when the device actually
                // reports keypress notifications. Most keyboards don't support
                // this, so entered stays at 0 for the entire pairing process.
                if entered > 0 {
                    let progress = widget::text::body(format!("{entered} / 6 keys entered"))
                        .width(Length::Fill)
                        .align_x(Alignment::Center)
                        .wrapping(Wrapping::None);
                    control = control.push(progress);
                }

                let control = control.spacing(theme::spacing().space_xxs);

                let cancel_button =
                    widget::button::standard(fl!("cancel")).on_press(Message::PinCancel);

                let dialog = widget::dialog()
                    .title(fl!("bluetooth-display-passkey"))
                    .control(control)
                    .secondary_action(cancel_button)
                    .apply(Element::from)
                    .map(Into::into);

                Some(dialog)
            }

            Dialog::DisplayPinCode { device, pincode } => {
                let description = widget::text::body(fl!(
                    "bluetooth-display-pin",
                    "description",
                    device = device
                ))
                .wrapping(Wrapping::Word);

                let pin = widget::text::title1(pincode.clone())
                    .width(Length::Fill)
                    .align_x(Alignment::Center)
                    .wrapping(Wrapping::None);

                let control = widget::column::with_capacity(2)
                    .push(description)
                    .push(pin)
                    .spacing(theme::spacing().space_xxs);

                let cancel_button =
                    widget::button::standard(fl!("cancel")).on_press(Message::PinCancel);

                let dialog = widget::dialog()
                    .title(fl!("bluetooth-display-pin"))
                    .control(control)
                    .secondary_action(cancel_button)
                    .apply(Element::from)
                    .map(Into::into);

                Some(dialog)
            }

            Dialog::RenameDevice { name, .. } => {
                let is_valid = is_valid_bluetooth_alias(name);
                let input = widget::text_input("", name)
                    .on_input(Message::RenameDeviceInput)
                    .on_submit(|_| Message::RenameDeviceConfirm);

                let rename_button = widget::button::suggested(fl!("rename"))
                    .on_press_maybe(is_valid.then_some(Message::RenameDeviceConfirm));

                let cancel_button =
                    widget::button::standard(fl!("cancel")).on_press(Message::RenameDeviceCancel);

                let dialog = widget::dialog()
                    .title(fl!("bluetooth-rename-device"))
                    .control(input)
                    .primary_action(rename_button)
                    .secondary_action(cancel_button)
                    .apply(Element::from)
                    .map(Into::into);

                Some(dialog)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum Message {
    BluetoothEvent(Event),
    ConnectDevice(OwnedObjectPath),
    DBusConnect(zbus::Connection),
    DBusConnectFailed(zbus::Error),
    DisconnectDevice(OwnedObjectPath),
    Focused(bool),
    ForgetDevice(OwnedObjectPath),
    /// The user did something.
    Input,
    PinCancel,
    PinConfirm,
    PopupDevice(Option<OwnedObjectPath>),
    PopupSetting(bool),
    RenameDevice(OwnedObjectPath),
    RenameDeviceInput(String),
    RenameDeviceConfirm,
    RenameDeviceCancel,
    Scan,
    ScanTimer(u64),
    SelectAdapter(Option<OwnedObjectPath>),
    ServiceActivate,
    ServiceEnable,
    SetActive(bool),
    UpdateStatus,
}

impl From<Message> for crate::app::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::Bluetooth(message).into()
    }
}

impl From<Message> for crate::pages::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::Bluetooth(message)
    }
}

impl From<Event> for crate::app::Message {
    fn from(event: Event) -> Self {
        crate::pages::Message::Bluetooth(Message::BluetoothEvent(event)).into()
    }
}

impl From<Event> for crate::pages::Message {
    fn from(event: Event) -> Self {
        crate::pages::Message::Bluetooth(Message::BluetoothEvent(event))
    }
}

impl From<Event> for Message {
    fn from(event: Event) -> Self {
        Message::BluetoothEvent(event)
    }
}

impl Page {
    fn update_heading(&mut self) {
        self.heading = if let Some((_, adapter)) = self.model.get_selected_adapter() {
            fl!(
                "bluetooth",
                "status",
                aliases = format!("“{}”", adapter.alias)
            )
        } else {
            fl!(
                "bluetooth",
                "status",
                aliases = self
                    .model
                    .adapters
                    .values()
                    .map(|adapter| format!("“{}”", adapter.alias))
                    .collect::<HashSet<String>>()
                    .into_iter()
                    .collect::<Vec<String>>()
                    .join(", ")
            )
        };
    }

    /// The search must not stop while a device is being paired or connected.
    fn is_pairing(&self) -> bool {
        matches!(
            self.dialog,
            Some(
                Dialog::RequestConfirmation { .. }
                    | Dialog::DisplayPasskey { .. }
                    | Dialog::DisplayPinCode { .. }
            )
        ) || self
            .model
            .devices
            .values()
            .any(|device| device.enabled == Active::Enabling)
    }

    fn pause_scan(&mut self) -> Task<crate::Message> {
        self.model.scan_paused = true;
        for adapter in self.model.adapters.values_mut() {
            // A start without an answer would keep the search from starting again.
            adapter.scanning = Active::Disabled;
        }
        let Some(connection) = self.connection.clone() else {
            return Task::none();
        };
        let adapters: Vec<_> = self.model.adapters.keys().cloned().collect();
        let lock = Arc::clone(&self.scan_lock);
        Task::future(async move {
            let _guard = lock.lock().await;
            for path in adapters {
                stop_discovery(connection.clone(), path).await;
            }
        })
        .discard()
    }

    /// Ends the pause, and starts the time without input again.
    fn resume_timer(&mut self) -> Task<crate::Message> {
        self.model.scan_paused = false;
        self.scan_timer.last_input = Instant::now();
        self.scan_timer.unfocused = None;
        let deadline = self.scan_timer.deadline();
        self.scan_timer.start(deadline).map(Into::into)
    }

    /// Starts the search on the selected adapter, if that is on.
    fn start_scan(&mut self) -> Option<impl Future<Output = Event> + Send + 'static> {
        let connection = self.connection.clone()?;
        let lock = Arc::clone(&self.scan_lock);
        let (path, adapter) = self.model.get_selected_adapter_mut()?;
        if adapter.enabled != Active::Enabled {
            return None;
        }
        adapter.scanning = Active::Enabling;
        Some(async move {
            let _guard = lock.lock().await;
            start_discovery(connection, path).await
        })
    }

    fn resume_scan(&mut self) -> Task<crate::Message> {
        let timer = self.resume_timer();
        match self.start_scan() {
            Some(scan) => Task::batch([timer, cosmic::task::future(scan)]),
            None => timer,
        }
    }

    pub fn update(&mut self, message: Message) -> cosmic::Task<crate::Message> {
        let span = tracing::span!(tracing::Level::INFO, "bluetooth::update");
        let _span = span.enter();

        match message {
            Message::BluetoothEvent(event) => match event {
                Event::DBusError(why) => {
                    tracing::debug!("bluetooth dbus error {why:?}");
                    tracing::error!(
                        "bluetooth service error {}",
                        fl!("bluetooth", "dbus-error", why = why.to_string())
                    );
                }

                Event::NameHasNoOwner => {
                    self.connection = None;
                    self.service_is_active = false;
                    self.service_is_enabled = false;
                    if let Some(abort_handle) = self.subscription.take() {
                        _ = abort_handle.send(());
                    }
                }

                Event::Ok => {}

                Event::SetDevices(devices) => {
                    self.model.devices = devices;
                }

                Event::DeviceFailed(path) => {
                    tracing::warn!("Failed operation on device {path}");
                    if let Some(device) = self.model.devices.get_mut(&path) {
                        if matches!(device.enabled, Active::Disabled | Active::Disabling) {
                            return cosmic::Task::none();
                        }
                        device.enabled = match device.enabled {
                            Active::Disabling => Active::Enabled,
                            Active::Enabling => Active::Disabled,
                            e => e,
                        };
                    }
                }

                Event::SetAdapters(adapters) => {
                    let select_adapter = self.model.set_adapters(adapters);
                    self.update_heading();

                    if let Some(adapter) = select_adapter {
                        return cosmic::task::message(Message::SelectAdapter(Some(adapter)));
                    }
                }

                Event::UpdatedAdapter(path, update) => {
                    if let Some(existing) = self.model.adapters.get_mut(&path) {
                        tracing::debug!("Adapter {} updated: {update:#?}", existing.address);
                        existing.update(update.clone());
                    }

                    self.model.update_status();
                    if let Some(connection) = self.connection.clone() {
                        if let Some(discovery_future) =
                            self.model.updated_adapter(path, update, connection)
                        {
                            return cosmic::task::future(discovery_future);
                        }
                    } else {
                        tracing::warn!("No DBus connection ready");
                    }
                }

                Event::UpdatedDevice(path, update) => {
                    // Dismiss passkey/pin display dialogs when pairing completes,
                    // since BlueZ may not always send Cancel after a successful pair.
                    if update
                        .iter()
                        .any(|u| matches!(u, DeviceUpdate::Paired(true)))
                        && matches!(
                            self.dialog,
                            Some(Dialog::DisplayPasskey { .. } | Dialog::DisplayPinCode { .. })
                        )
                    {
                        self.dialog = None;
                    }

                    if let Some(existing) = self.model.devices.get_mut(&path) {
                        tracing::debug!("Device {} updated", existing.address);
                        existing.update(update);
                    }
                }

                Event::RemovedAdapter(path) => {
                    tracing::debug!("Device {path} removed");
                    self.model.adapters.remove(&path);
                    if self.model.selected_adapter == Some(path) {
                        self.model.selected_adapter = None;
                    }
                }

                Event::RemovedDevice(path) => {
                    tracing::debug!("Device {path} removed");
                    self.model.devices.remove(&path);
                }

                Event::AddedDevice(path, device) => {
                    tracing::debug!("Device {} added", device.address);
                    self.model.devices.insert(path, device);
                }

                Event::AddedAdapter(path, adapter) => {
                    tracing::debug!("Adapter {} added", adapter.address);
                    self.model.adapters.insert(path.clone(), adapter);
                    if self.model.selected_adapter.is_none() {
                        return cosmic::task::message(Message::SelectAdapter(Some(path)));
                    }
                }

                Event::DBusServiceUnknown => {
                    // D-Bus activation for org.bluez is absent.  On systemd this usually
                    // means bluez isn't installed; on OpenRC it may be installed but lack
                    // the D-Bus service file.  Check the service manager to disambiguate.
                    if self.service_manager.is_installed() {
                        // Service manager confirms the service exists — query its real state.
                        self.bluez_service_unknown = false;
                        self.service_is_active = self.service_manager.is_active();
                        self.service_is_enabled = self.service_manager.is_enabled();
                    } else {
                        // Genuinely not installed — let status() show the unknown message.
                        self.bluez_service_unknown = true;
                    }
                }

                Event::Agent(message) => {
                    let Some(message) = Arc::into_inner(message) else {
                        return Task::none();
                    };

                    match message {
                        cosmic_bluez_zbus::agent1::Message::RequestAuthorization {
                            response,
                            ..
                        } => {
                            _ = response.send(true);
                        }

                        cosmic_bluez_zbus::agent1::Message::RequestConfirmation {
                            device,
                            passkey,
                            response,
                        } => {
                            let device = self.model.devices.get(&device).map_or_else(
                                || device.to_string(),
                                |device| device.alias_or_addr().to_owned(),
                            );

                            self.dialog = Some(Dialog::RequestConfirmation {
                                device,
                                passkey,
                                response,
                            });
                        }

                        cosmic_bluez_zbus::agent1::Message::DisplayPasskey {
                            device,
                            passkey,
                            entered,
                        } => {
                            let device = self.model.devices.get(&device).map_or_else(
                                || device.to_string(),
                                |device| device.alias_or_addr().to_owned(),
                            );

                            self.dialog = Some(Dialog::DisplayPasskey {
                                device,
                                passkey,
                                entered,
                            });
                        }

                        cosmic_bluez_zbus::agent1::Message::DisplayPinCode { device, pincode } => {
                            let device = self.model.devices.get(&device).map_or_else(
                                || device.to_string(),
                                |device| device.alias_or_addr().to_owned(),
                            );

                            self.dialog = Some(Dialog::DisplayPinCode { device, pincode });
                        }

                        cosmic_bluez_zbus::agent1::Message::RequestPasskey { response, .. } => {
                            _ = response.send(None);
                        }

                        cosmic_bluez_zbus::agent1::Message::RequestPinCode { response, .. } => {
                            _ = response.send(None);
                        }

                        cosmic_bluez_zbus::agent1::Message::Cancel => {
                            self.dialog = None;
                        }

                        cosmic_bluez_zbus::agent1::Message::AuthorizeService {
                            device,
                            response,
                            ..
                        } => {
                            let Some(connection) = self.connection.clone() else {
                                return Task::none();
                            };

                            return cosmic::task::future(async move {
                                _ = response.send(is_paired(connection, device).await);
                                Event::Ok
                            });
                        }

                        _ => (),
                    }
                }

                Event::DeviceRenameFailed(path) => {
                    tracing::warn!("Failed to rename device {path}");
                }
            },

            Message::PinCancel => {
                if let Some(Dialog::RequestConfirmation { response, .. }) = self.dialog.take() {
                    _ = response.send(false);
                }
            }

            Message::PinConfirm => {
                if let Some(Dialog::RequestConfirmation { response, .. }) = self.dialog.take() {
                    _ = response.send(true);
                }
            }

            Message::Input => {
                self.scan_timer.last_input = Instant::now();
                // Whoever touches the window uses it, also if the focus is elsewhere.
                self.scan_timer.unfocused = None;
            }

            Message::Focused(true) => {
                self.scan_timer.unfocused = None;
                if self.model.scan_paused {
                    return self.resume_scan();
                }
            }

            Message::Focused(false) => {
                self.scan_timer.unfocused = Some(Instant::now());
                if !self.model.scan_paused {
                    let deadline = self.scan_timer.deadline();
                    return self.scan_timer.start(deadline).map(Into::into);
                }
            }

            Message::Scan => return self.resume_scan(),

            Message::ScanTimer(generation) => {
                if generation != self.scan_timer.generation || self.model.scan_paused {
                    return Task::none();
                }
                let now = Instant::now();
                let deadline = self.scan_timer.deadline();
                if deadline > now {
                    return self.scan_timer.start(deadline).map(Into::into);
                }
                if self.is_pairing() {
                    return self
                        .scan_timer
                        .start(now + UNFOCUSED_TIMEOUT)
                        .map(Into::into);
                }
                return self.pause_scan();
            }

            Message::SetActive(active) => {
                if active && self.model.scan_paused {
                    // The search starts when the adapter reports that it is on.
                    let timer = self.resume_timer();
                    return Task::batch([timer, self.update(Message::SetActive(true))]);
                }
                if let Some(connection) = self.connection.clone() {
                    if let Some((path, adapter)) = self.model.get_selected_adapter_mut() {
                        adapter.enabled = if active {
                            Active::Enabling
                        } else {
                            Active::Disabling
                        };

                        return cosmic::task::future(change_adapter_status(
                            connection.clone(),
                            path,
                            active,
                        ))
                        .then(|event| {
                            if matches!(event, Event::Ok) {
                                Task::none()
                            } else {
                                Task::done(event.into())
                            }
                        })
                        .chain(Task::done(Message::UpdateStatus.into()));
                    }
                    let tasks: Vec<Task<Message>> = self
                        .model
                        .adapters
                        .iter_mut()
                        .map(|(path, adapter)| {
                            adapter.enabled = if active {
                                Active::Enabling
                            } else {
                                Active::Disabling
                            };
                            cosmic::task::future(change_adapter_status(
                                connection.clone(),
                                path.clone(),
                                active,
                            ))
                            .then(|event| {
                                if matches!(event, Event::Ok) {
                                    Task::none()
                                } else {
                                    Task::done(event.into())
                                }
                            })
                        })
                        .collect();

                    return cosmic::task::batch(tasks)
                        .chain(Task::done(Message::UpdateStatus.into()));
                }
                tracing::warn!("No DBus connection ready");
            }

            Message::UpdateStatus => {
                self.model.update_status();
            }

            Message::DBusConnect(connection) => {
                self.service_is_active = self.service_manager.is_active();
                self.service_is_enabled = self.service_manager.is_enabled();
                self.connection = Some(connection.clone());

                let get_adapters_fut = get_adapters(connection.clone());

                if self.subscription.is_none() {
                    let connection = connection.clone();

                    let (cancellation, task) =
                        crate::utils::forward_event_loop(move |mut sender| {
                            let connection = connection.clone();

                            async move {
                                let (tx, mut rx) = futures::channel::mpsc::channel(1);

                                let watchers = std::pin::pin!(async move {
                                    _ = futures::future::join(
                                        subscription::watch(connection.clone(), tx.clone()),
                                        agent::watch(connection, tx),
                                    )
                                    .await;
                                });

                                let forwarder = std::pin::pin!(async move {
                                    while let Some(message) = rx.next().await {
                                        _ = sender
                                            .send(crate::pages::Message::Bluetooth(
                                                Message::BluetoothEvent(message),
                                            ))
                                            .await;
                                    }
                                });

                                futures::future::select(watchers, forwarder).await;
                            }
                        });

                    self.subscription = Some(cancellation);
                    return cosmic::task::batch(vec![cosmic::task::future(get_adapters_fut), task]);
                } else {
                    return cosmic::task::future(get_adapters_fut);
                }
            }

            Message::PopupDevice(popup) => {
                self.model.popup_device = popup;
            }

            Message::PopupSetting(popup) => {
                self.model.popup_setting = popup;
            }

            Message::SelectAdapter(adapter_maybe) => {
                tracing::debug!("Adapter selected: {adapter_maybe:?}");
                self.model.selected_adapter = adapter_maybe;
                self.update_heading();
                self.model.update_status();
                let Some(connection) = self.connection.as_ref() else {
                    tracing::error!("No DBus connection ready");
                    return Task::none();
                };

                let connection = connection.clone();
                let scan_paused = self.model.scan_paused;
                if let Some((path, adapter)) = self.model.get_selected_adapter_mut() {
                    let mut fut: Vec<Task<Message>> = vec![cosmic::task::future(get_devices(
                        connection.clone(),
                        path.clone(),
                    ))];
                    if !scan_paused
                        && adapter.enabled == Active::Enabled
                        && adapter.scanning == Active::Disabled
                    {
                        fut.push(cosmic::task::future(start_discovery(
                            connection,
                            path.clone(),
                        )));
                    }

                    return cosmic::task::batch(fut);
                }
            }

            Message::ForgetDevice(path) => {
                tracing::debug!("Forgetting to device {path}");
                self.model.popup_device = None;
                if self.connection.is_none() {
                    return cosmic::Task::none();
                }
                if let Some(connection) = self.connection.as_ref() {
                    let connection = connection.clone();
                    if let Some(device) = self.model.devices.get_mut(&path) {
                        device.enabled = Active::Disabling;
                        return cosmic::task::future(forget_device(connection, path.clone()));
                    }
                } else {
                    tracing::warn!("No DBus connection ready");
                }
            }

            Message::ConnectDevice(path) => {
                tracing::debug!("Connecting device {path}");
                if self.connection.is_none() {
                    return cosmic::Task::none();
                }
                if let Some(connection) = self.connection.as_ref() {
                    let connection = connection.clone();
                    if let Some(device) = self.model.devices.get_mut(&path) {
                        if matches!(device.enabled, Active::Enabled | Active::Enabling) {
                            return cosmic::Task::none();
                        }
                        device.enabled = Active::Enabling;
                        if self.model.scan_paused {
                            // The pause also made the adapter not pairable, and then the keys of
                            // some devices are not kept. So the search has to start first.
                            let timer = self.resume_timer();
                            let scan = self.start_scan();
                            let connect = cosmic::task::future(async move {
                                if let Some(scan) = scan {
                                    scan.await;
                                }
                                connect_device(connection, path).await
                            });
                            return Task::batch([timer, connect]);
                        }
                        return cosmic::task::future(connect_device(connection, path));
                    }
                } else {
                    tracing::warn!("No DBus connection ready");
                }
            }

            Message::DisconnectDevice(path) => {
                tracing::debug!("Disconnecting device {path}");
                self.model.popup_device = None;
                if let Some(connection) = self.connection.as_ref() {
                    let connection = connection.clone();
                    if let Some(device) = self.model.devices.get_mut(&path) {
                        if matches!(device.enabled, Active::Disabled | Active::Disabling) {
                            return cosmic::Task::none();
                        }
                        device.enabled = Active::Disabling;
                        return cosmic::task::future(disconnect_device(connection, path));
                    }
                } else {
                    tracing::warn!("No DBus connection ready");
                }
            }

            Message::RenameDevice(path) => {
                self.model.popup_device = None;
                let name = self
                    .model
                    .devices
                    .get(&path)
                    .map_or_else(String::new, |d| d.alias_or_addr().to_owned());
                self.dialog = Some(Dialog::RenameDevice { path, name });
            }

            Message::RenameDeviceInput(new_name) => {
                if let Some(Dialog::RenameDevice { name, .. }) = &mut self.dialog {
                    *name = new_name;
                }
            }

            Message::RenameDeviceCancel => {
                if matches!(self.dialog, Some(Dialog::RenameDevice { .. })) {
                    self.dialog = None;
                }
            }

            Message::RenameDeviceConfirm => {
                if let Some(Dialog::RenameDevice { path, name }) = self.dialog.take() {
                    if let Some(connection) = self.connection.clone() {
                        return cosmic::task::future(rename_device(
                            connection,
                            path,
                            name.trim().into(),
                        ));
                    } else {
                        tracing::warn!("No DBus connection ready");
                    }
                }
            }

            Message::ServiceActivate => {
                let activate_future = self.service_manager.activate();
                return cosmic::task::future(async move {
                    activate_future.await;
                    tokio::time::sleep(Duration::from_secs(3)).await;

                    match zbus::Connection::system().await {
                        Ok(connection) => Message::DBusConnect(connection),
                        Err(why) => Message::DBusConnectFailed(why),
                    }
                });
            }

            Message::ServiceEnable => {
                let enable_future = self.service_manager.enable();
                return cosmic::task::future(async move {
                    enable_future.await;
                    tokio::time::sleep(Duration::from_secs(3)).await;

                    match zbus::Connection::system().await {
                        Ok(connection) => Message::DBusConnect(connection),
                        Err(why) => Message::DBusConnectFailed(why),
                    }
                });
            }

            Message::DBusConnectFailed(why) => {
                tracing::error!("dbus connection failed. {why:?}");
                self.connection = None;
                self.service_is_active = false;
                self.service_is_enabled = false;
                if let Some(abort_handle) = self.subscription.take() {
                    _ = abort_handle.send(());
                }
            }
        };

        cosmic::Task::none()
    }
}

fn status() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        bluetooth = fl!("bluetooth");
        scan = fl!("bluetooth", "scan");
        scan_paused = fl!("bluetooth", "scan-paused");
    });

    Section::default()
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;

            fn bluetooth_service_issue<'a>(
                description: String,
                label: String,
                message: Message,
            ) -> Element<'a, crate::pages::Message> {
                widget::settings::item::builder(description)
                    .control(widget::button::suggested(label).on_press(message.into()))
                    .apply(|control| Element::from(widget::settings::section().add(control)))
            }

            if page.bluez_service_unknown {
                let control = widget::text::body(fl!("bluetooth", "unknown"));

                return Element::from(widget::settings::section().add(control));
            } else if !page.service_is_enabled {
                return bluetooth_service_issue(
                    fl!("bluetooth", "disabled"),
                    fl!("enable"),
                    Message::ServiceEnable,
                );
            } else if !page.service_is_active {
                return bluetooth_service_issue(
                    fl!("bluetooth", "inactive"),
                    fl!("activate"),
                    Message::ServiceActivate,
                );
            }

            let status = page
                .model
                .get_selected_adapter()
                .map_or(page.model.active, |(_, adapter)| adapter.enabled);

            let mut bluetooth_toggle = settings::item::builder(&descriptions[bluetooth]);
            // The system is only visible to others during the search.
            if matches!(status, Active::Enabling | Active::Enabled) && !page.model.scan_paused {
                bluetooth_toggle = bluetooth_toggle.description(&page.heading);
            }

            let mut list = widget::list_column().add(bluetooth_toggle.toggler(
                matches!(status, Active::Enabling | Active::Enabled),
                |active| Message::SetActive(active).into(),
            ));
            if page.model.scan_paused
                && page.model.selected_adapter.is_some()
                && status == Active::Enabled
            {
                list = list.add(settings::item::builder(&descriptions[scan_paused]).control(
                    widget::button::standard(&descriptions[scan]).on_press(Message::Scan.into()),
                ));
            }
            list.apply(Element::from)
        })
}

fn is_valid_bluetooth_alias(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && trimmed.len() <= 248
}

fn popup_button(message: Option<Message>, text: &str) -> Element<'_, Message> {
    let spacing = theme::spacing();
    widget::text::body(text)
        .align_y(Alignment::Center)
        .apply(widget::button::custom)
        .padding([spacing.space_xxxs, spacing.space_xs])
        .width(Length::Fill)
        .class(theme::Button::MenuItem)
        .on_press_maybe(message)
        .into()
}

fn connected_devices() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        device_connected = fl!("bluetooth", "connected");
        device_connecting = fl!("bluetooth", "connecting");
        device_disconnecting = fl!("bluetooth", "disconnecting");
        device_connect = fl!("bluetooth", "connect");
        device_disconnect = fl!("bluetooth", "disconnect");
        device_forget = fl!("bluetooth", "forget");
        device_rename = fl!("rename");
    });

    Section::default()
        .title(fl!("bluetooth-paired"))
        .descriptions(descriptions)
        .show_while::<Page>(|page| {
            page.model.selected_adapter.as_ref().map(|adapter| {
                page.model
                    .devices_for_adapter(adapter)
                    .any(|(_, device)| device.paired || device.is_connected())
            }) == Some(true)
                && page.model.active != Active::Disabled
        })
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let section = settings::section().title(&section.title);

            page.model
                .devices_for_adapter(page.model.selected_adapter.as_ref().unwrap())
                .filter_map(|(path, device)| {
                    if !(device.paired || device.is_connected()) {
                        return None;
                    }

                    let device_menu: Element<_> = if page
                        .model
                        .popup_device
                        .as_deref()
                        .is_some_and(|p| path.as_str() == p.as_str())
                    {
                        widget::popover(
                            widget::button::icon(widget::icon::from_name("view-more-symbolic"))
                                .on_press(Message::PopupDevice(None)),
                        )
                        .position(widget::popover::Position::Bottom)
                        .on_close(Message::PopupDevice(None))
                        .popup(
                            widget::column::with_capacity(3)
                                .push_maybe(device.is_connected().then(|| {
                                    popup_button(
                                        Some(Message::DisconnectDevice(path.clone())),
                                        &descriptions[device_disconnect],
                                    )
                                }))
                                .push(popup_button(
                                    Some(Message::RenameDevice(path.clone())),
                                    &descriptions[device_rename],
                                ))
                                .push_maybe(device.paired.then(|| {
                                    popup_button(
                                        Some(Message::ForgetDevice(path.clone())),
                                        &descriptions[device_forget],
                                    )
                                }))
                                .width(Length::Fixed(200.0))
                                .apply(widget::container)
                                .padding(theme::spacing().space_xxs)
                                .class(theme::Container::Dropdown),
                        )
                        .into()
                    } else {
                        widget::button::icon(widget::icon::from_name("view-more-symbolic"))
                            .on_press(Message::PopupDevice(Some(path.clone())))
                            .into()
                    };

                    Some(settings::item_row(vec![
                        widget::icon::from_name(device.icon).size(16).into(),
                        if let Some(battery) = &device.battery {
                            widget::column::with_capacity(2)
                                .push(text::body(device.alias_or_addr()))
                                .push(text::caption(fl!(
                                    "bluetooth-paired",
                                    "battery",
                                    percentage = battery
                                )))
                                .into()
                        } else {
                            widget::text(device.alias_or_addr())
                                .wrapping(Wrapping::Word)
                                .into()
                        },
                        horizontal_space().into(),
                        match device.enabled {
                            Active::Enabled => widget::text(&descriptions[device_connected]).into(),
                            Active::Enabling => widget::text(&descriptions[device_connecting])
                                .class(theme::Text::Color(color!(128, 128, 128)))
                                .into(),
                            Active::Disabling => widget::text(&descriptions[device_disconnecting])
                                .class(theme::Text::Color(color!(128, 128, 128)))
                                .into(),
                            Active::Disabled => widget::button::text(&descriptions[device_connect])
                                .on_press(Message::ConnectDevice(path.clone()))
                                .class(widget::button::ButtonClass::Text)
                                .into(),
                        },
                        device_menu,
                    ]))
                })
                .fold(section, settings::Section::add)
                .apply(Element::from)
                .map(crate::pages::Message::Bluetooth)
        })
}

fn available_devices() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        device_connect = fl!("bluetooth", "connect");
        device_connecting = fl!("bluetooth", "connecting");
    });

    Section::default()
        .title(fl!("bluetooth-available"))
        .descriptions(descriptions)
        .show_while::<Page>(|page| {
            page.model.selected_adapter.as_ref().map(|adapter| {
                page.model
                    .devices_for_adapter(adapter)
                    .any(|(_, device)| !device.paired || !device.is_connected())
            }) == Some(true)
                && page.model.active != Active::Disabled
        })
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let section = settings::section().title(&section.title);

            page.model
                .devices_for_adapter(page.model.selected_adapter.as_ref().unwrap())
                .filter_map(|(path, device)| {
                    if device.paired || device.is_connected() {
                        return None::<Element<'_, Message>>;
                    }

                    if !device.is_known_device_type() && !device.has_alias() {
                        return None::<Element<'_, Message>>;
                    }

                    let mut items = vec![
                        widget::icon::from_name(device.icon).size(16).into(),
                        text(device.alias_or_addr()).wrapping(Wrapping::Word).into(),
                        horizontal_space().into(),
                    ];

                    if device.enabled == Active::Disabled {
                        items.push(
                            widget::button::text(&descriptions[device_connect])
                                .on_press(Message::ConnectDevice(path.clone()))
                                .into(),
                        )
                    }

                    if device.enabled == Active::Enabling || device.enabled == Active::Enabled {
                        items.push(
                            text(&descriptions[device_connecting])
                                .class(theme::Text::Color(color!(128, 128, 128)))
                                .into(),
                        );
                    }

                    Some(widget::mouse_area(settings::item_row(items)).into())
                })
                .fold(section, settings::Section::add)
                .apply(Element::from)
                .map(crate::pages::Message::Bluetooth)
        })
}

fn multiple_adapter() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        device_connected = fl!("bluetooth", "connected");
    });

    Section::default()
        .title(fl!("bluetooth-adapters"))
        .descriptions(descriptions)
        .show_while::<Page>(|page| {
            page.model.adapters.len() > 1 && page.model.selected_adapter.is_none()
        })
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let section = settings::section().title(&section.title);

            page.model
                .adapters
                .iter()
                .map(|(path, adapter)| {
                    let mut items = vec![
                        widget::icon::from_name("bluetooth-symbolic")
                            .size(20)
                            .into(),
                        horizontal_space().width(theme::spacing().space_xxs).into(),
                        text(&adapter.alias).wrapping(Wrapping::Word).into(),
                        horizontal_space().into(),
                        widget::icon::from_name("go-next-symbolic").into(),
                    ];
                    if page.model.adapter_connected(path) {
                        items.insert(
                            4,
                            text(&descriptions[device_connected])
                                .wrapping(Wrapping::Word)
                                .into(),
                        );
                    }
                    widget::mouse_area(settings::item_row(items))
                        .on_press(Message::SelectAdapter(Some(path.clone())))
                })
                .fold(section, settings::Section::add)
                .apply(Element::from)
                .map(crate::pages::Message::Bluetooth)
        })
}

impl page::AutoBind<crate::pages::Message> for Page {}

impl Page {
    #[cfg(test)]
    fn with_service_manager(service_manager: ServiceManagerHandle) -> Self {
        Self {
            service_manager,
            ..Page::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic_settings_page::Page as _;

    fn adapter(path: &str, alias: &str) -> (OwnedObjectPath, Adapter) {
        (
            OwnedObjectPath::try_from(path).unwrap(),
            Adapter {
                alias: alias.to_owned(),
                ..Adapter::default()
            },
        )
    }

    fn page_with_two_adapters() -> Page {
        let mut page = Page::default();
        let adapters = [
            adapter("/org/bluez/hci0", "Adapter 0"),
            adapter("/org/bluez/hci1", "Adapter 1"),
        ]
        .into_iter()
        .collect();
        let _task = page.update(Message::BluetoothEvent(Event::SetAdapters(adapters)));
        page
    }

    #[test]
    fn bluetooth_header_is_absent_at_adapter_chooser() {
        let page = page_with_two_adapters();

        assert!(page.header().is_none());
    }

    #[test]
    fn bluetooth_header_tracks_adapter_selection_and_clearing() {
        let mut page = page_with_two_adapters();
        let selected = OwnedObjectPath::try_from("/org/bluez/hci1").unwrap();

        let _task = page.update(Message::SelectAdapter(Some(selected)));
        assert!(page.header().is_some());
        assert!(page.heading.contains("Adapter 1"));

        let _task = page.update(Message::SelectAdapter(None));
        assert!(page.header().is_none());
        assert!(page.heading.contains("Adapter 0"));
        assert!(page.heading.contains("Adapter 1"));
    }

    #[test]
    fn test_dbus_service_unknown_with_installed_service_queries_manager() {
        let bluetooth = MockServiceManager::new(true, false);
        let mut page = Page::with_service_manager(ServiceManagerHandle::new(Box::new(bluetooth)));
        let _task = page.update(Message::BluetoothEvent(Event::DBusServiceUnknown));

        assert!(page.service_is_enabled);
        assert!(!page.service_is_active);
        assert!(!page.bluez_service_unknown);
    }

    #[test]
    fn test_dbus_service_unknown_with_uninstalled_service_sets_bluez_unknown() {
        let bluetooth = MockServiceManager::new(true, true).with_installed(false);
        let mut page = Page::with_service_manager(ServiceManagerHandle::new(Box::new(bluetooth)));
        let _task = page.update(Message::BluetoothEvent(Event::DBusServiceUnknown));

        assert!(page.bluez_service_unknown);
        assert!(!page.service_is_enabled);
        assert!(!page.service_is_active);
    }

    #[test]
    fn test_dbus_service_unknown_clears_previously_set_bluez_service_unknown() {
        // Simulate a stale state and verify the handler re-checks via is_installed().
        let bluetooth = MockServiceManager::new(true, true);
        let mut page = Page::with_service_manager(ServiceManagerHandle::new(Box::new(bluetooth)));
        page.bluez_service_unknown = true;

        let _task = page.update(Message::BluetoothEvent(Event::DBusServiceUnknown));

        assert!(!page.bluez_service_unknown);
    }

    #[test]
    fn scan_stops_after_the_first_timeout() {
        let now = Instant::now();
        let mut timer = ScanTimer {
            last_input: now,
            ..ScanTimer::default()
        };
        assert_eq!(timer.deadline(), now + IDLE_TIMEOUT);

        timer.unfocused = Some(now + Duration::from_secs(5));
        assert_eq!(
            timer.deadline(),
            now + Duration::from_secs(5) + UNFOCUSED_TIMEOUT
        );

        timer.unfocused = Some(now + IDLE_TIMEOUT);
        assert_eq!(timer.deadline(), now + IDLE_TIMEOUT);
    }

    /// Makes the current timer of the page end after a long time without input.
    fn end_scan_timer(page: &mut Page) {
        page.scan_timer.last_input = Instant::now()
            .checked_sub(IDLE_TIMEOUT)
            .expect("the system runs for longer");
        let generation = page.scan_timer.generation;
        let _task = page.update(Message::ScanTimer(generation));
    }

    #[tokio::test]
    async fn scan_pauses_when_idle_and_resumes_on_request() {
        let mut page = Page::default();
        let _task = page.on_enter();

        // The timer ends, but there was input since it was started.
        let generation = page.scan_timer.generation;
        let _task = page.update(Message::ScanTimer(generation));
        assert!(!page.model.scan_paused);

        end_scan_timer(&mut page);
        assert!(page.model.scan_paused);
        let _task = page.update(Message::Scan);
        assert!(!page.model.scan_paused);

        end_scan_timer(&mut page);
        assert!(page.model.scan_paused);
        let _task = page.update(Message::Focused(true));
        assert!(!page.model.scan_paused);

        end_scan_timer(&mut page);
        let _task = page.update(Message::SetActive(true));
        assert!(!page.model.scan_paused);
    }

    #[tokio::test]
    async fn scan_resumes_for_long_enough() {
        let mut page = Page::default();
        let _task = page.on_enter();
        let long_ago = Instant::now().checked_sub(IDLE_TIMEOUT).unwrap();

        // The focus is not always reported when it comes back.
        page.scan_timer.unfocused = Some(long_ago);
        let generation = page.scan_timer.generation;
        let _task = page.update(Message::ScanTimer(generation));
        assert!(page.model.scan_paused);
        let _task = page.update(Message::Scan);
        let generation = page.scan_timer.generation;
        let _task = page.update(Message::ScanTimer(generation));
        assert!(!page.model.scan_paused);

        page.scan_timer.unfocused = Some(long_ago);
        let _task = page.update(Message::Input);
        let generation = page.scan_timer.generation;
        let _task = page.update(Message::ScanTimer(generation));
        assert!(!page.model.scan_paused);
    }

    #[tokio::test]
    async fn pause_resets_an_unanswered_start() {
        let mut page = page_with_two_adapters();
        let path = OwnedObjectPath::try_from("/org/bluez/hci1").unwrap();
        page.model.selected_adapter = Some(path.clone());
        page.model.adapters.get_mut(&path).unwrap().scanning = Active::Enabling;

        end_scan_timer(&mut page);
        assert!(page.model.scan_paused);
        assert_eq!(page.model.adapters[&path].scanning, Active::Disabled);
    }

    #[tokio::test]
    async fn scan_does_not_pause_during_pairing_or_for_an_old_timer() {
        let mut page = Page::default();
        let _task = page.on_enter();
        page.dialog = Some(Dialog::DisplayPinCode {
            device: String::new(),
            pincode: String::new(),
        });
        end_scan_timer(&mut page);
        assert!(!page.model.scan_paused);

        page.dialog = None;
        let old = page.scan_timer.generation;
        let _task = page.update(Message::Focused(false));
        page.scan_timer.last_input = Instant::now().checked_sub(IDLE_TIMEOUT).unwrap();
        let _task = page.update(Message::ScanTimer(old));
        assert!(!page.model.scan_paused);
    }

    #[tokio::test]
    async fn test_service_activate_calls_through_to_service_manager() {
        let bluetooth = MockServiceManager::new(false, false);
        let mut page = Page::with_service_manager(ServiceManagerHandle::new(Box::new(bluetooth)));
        let _task = page.update(Message::ServiceActivate);
    }

    #[tokio::test]
    async fn test_service_enable_calls_through_to_service_manager() {
        let bluetooth = MockServiceManager::new(false, false);
        let mut page = Page::with_service_manager(ServiceManagerHandle::new(Box::new(bluetooth)));
        let _task = page.update(Message::ServiceEnable);
    }
}
