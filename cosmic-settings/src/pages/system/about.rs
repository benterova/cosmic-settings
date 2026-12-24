// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

use cosmic::iced::{Alignment, Length};
use cosmic_settings_page::{self as page, Section, section};

use super::info::Info;
use cosmic::widget::{column, editable_input, icon, list_column, settings, text};
use cosmic::{Apply, Task};
use slotmap::SlotMap;

const LOGO_SIZE: u16 = 112;

#[derive(Clone, Debug)]
pub enum Message {
    Error(String),
    HostnameEdit(bool),
    HostnameInput(String),
    HostnameSubmit,
    HostnameSuccess(String),
    Info(Box<Info>),
    Logo(Option<Logo>),
}

/// The logo of the operating system, and its name.
#[derive(Clone, Debug)]
pub struct Logo {
    icon: icon::Handle,
    name: String,
}

impl From<Message> for crate::app::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::About(message).into()
    }
}

impl From<Message> for crate::pages::Message {
    fn from(message: Message) -> Self {
        crate::pages::Message::About(message)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    entity: page::Entity,
    editing_device_name: bool,
    hostname_input: String,
    info: Info,
    logo: Option<Logo>,
    on_enter_handle: Option<cosmic::iced::task::Handle>,
}

impl page::AutoBind<crate::pages::Message> for Page {}

impl page::Page<crate::pages::Message> for Page {
    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
    }

    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![
            sections.insert(logo()),
            sections.insert(device()),
            sections.insert(hardware()),
            sections.insert(os()),
        ])
    }

    fn info(&self) -> page::Info {
        page::Info::new("about", "help-about-symbolic")
            .title(fl!("about"))
            .description(fl!("xdg-entry-about-comment"))
    }

    fn on_enter(&mut self) -> Task<crate::pages::Message> {
        // The logo does not wait for the slower queries about the hardware.
        let logo = Task::future(async move {
            let logo = tokio::task::spawn_blocking(load_logo).await;
            crate::pages::Message::About(Message::Logo(logo.ok().flatten()))
        });
        let info = Task::future(async move {
            let info = Info::load().await;
            crate::pages::Message::About(Message::Info(Box::new(info)))
        });
        let (task, handle) = Task::batch([logo, info]).abortable();

        self.on_enter_handle = Some(handle);
        task
    }

    fn on_leave(&mut self) -> Task<crate::pages::Message> {
        if let Some(handle) = self.on_enter_handle.take() {
            handle.abort();
        }

        Task::none()
    }
}

impl Page {
    pub fn update(&mut self, message: Message) -> cosmic::app::Task<crate::Message> {
        match message {
            Message::HostnameEdit(editing) => {
                self.editing_device_name = editing;
            }

            Message::HostnameInput(hostname) => {
                self.hostname_input = hostname;
            }

            Message::HostnameSubmit => return self.hostname_submit(),

            Message::Info(info) => {
                self.info = *info;
                self.hostname_input = self.info.device_name.clone();
            }

            Message::Logo(logo) => {
                self.logo = logo;
            }

            Message::Error(_why) => {
                self.hostname_input = self.info.device_name.clone();
                // TODO: display errors
            }

            Message::HostnameSuccess(name) => {
                self.info.device_name = name;
            }
        }

        Task::none()
    }

    fn hostname_submit(&mut self) -> cosmic::app::Task<crate::app::Message> {
        if self.hostname_input == self.info.device_name {
            return Task::none();
        }

        if !hostname_validator::is_valid(&self.hostname_input) {
            return Task::none();
        }

        self.editing_device_name = false;
        let hostname = self.hostname_input.clone();

        cosmic::Task::future(async move { set_hostname(hostname).await })
            .map(crate::app::Message::from)
            .map(Into::into)
    }
}

/// Sets the system hostname via D-Bus.
async fn set_hostname(hostname: String) -> Message {
    match set_hostname_impl(&hostname).await {
        Ok(()) => Message::HostnameSuccess(hostname),
        Err(err) => {
            tracing::error!("failed to set hostname: {}", err);
            Message::Error(err)
        }
    }
}

/// Implementation of hostname setting that uses Result for cleaner error handling.
async fn set_hostname_impl(hostname: &str) -> Result<(), String> {
    let connection = zbus::Connection::system()
        .await
        .map_err(|e| format!("failed to establish connection to dbus: {}", e))?;

    let hostname1 = hostname1_zbus::Hostname1Proxy::new(&connection)
        .await
        .map_err(|e| format!("failed to connect to org.freedesktop.hostname1: {}", e))?;

    hostname1
        .set_static_hostname(hostname, false)
        .await
        .map_err(|e| format!("failed to set static hostname: {}", e))?;

    Ok(())
}

/// Finds the logo that `/etc/os-release` names. This reads files.
fn load_logo() -> Option<Logo> {
    let os_release = std::fs::read_to_string("/etc/os-release").ok()?;
    let name = os_release_value(&os_release, "LOGO")?;
    let path = icon::from_name(name)
        .size(LOGO_SIZE)
        .prefer_svg(true)
        .fallback(None)
        .path()?;

    let icon = if path.extension().is_some_and(|extension| extension == "svg") {
        icon::from_svg_bytes(std::fs::read(path).ok()?)
    } else {
        icon::from_path(path)
    };

    Some(Logo {
        icon,
        name: os_release_value(&os_release, "PRETTY_NAME").unwrap_or_default(),
    })
}

/// Returns a value of an os-release file that is not empty, without its quotes.
fn os_release_value(content: &str, key: &str) -> Option<String> {
    let value = content
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))?
        .trim()
        .trim_matches(['"', '\'']);

    (!value.is_empty()).then(|| value.to_owned())
}

fn logo() -> Section<crate::pages::Message> {
    Section::default()
        .search_ignore()
        .show_while::<Page>(|page| page.logo.is_some())
        .view::<Page>(|_binder, page, _section| {
            let Some(logo) = page.logo.as_ref() else {
                return column::with_capacity(0).into();
            };
            let spacing = cosmic::theme::spacing();

            column::with_capacity(2)
                .push(icon::icon(logo.icon.clone()).size(LOGO_SIZE))
                .push(text::title3(&logo.name))
                .spacing(spacing.space_s)
                .padding([spacing.space_xs, 0])
                .align_x(Alignment::Center)
                .width(Length::Fill)
                .into()
        })
}

fn device() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        device = fl!("about-device");
        device_desc = fl!("about-device", "desc");
    });

    Section::default()
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let desc = &section.descriptions;

            let hostname_input = editable_input(
                "",
                &page.hostname_input,
                page.editing_device_name,
                Message::HostnameEdit,
            )
            .width(250.)
            .on_input(Message::HostnameInput)
            .on_unfocus(Message::HostnameSubmit)
            .on_submit(|_| Message::HostnameSubmit);

            let device_name = settings::item::builder(&*desc[device])
                .description(&*desc[device_desc])
                .flex_control(hostname_input);

            list_column()
                .add(device_name)
                .apply(cosmic::Element::from)
                .map(crate::pages::Message::About)
        })
}

fn hardware() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        model = fl!("about-hardware", "model");
        memory = fl!("about-hardware", "memory");
        processor = fl!("about-hardware", "processor");
        graphics = fl!("about-hardware", "graphics");
        disk_capacity = fl!("about-hardware", "disk-capacity");
    });

    Section::default()
        .title(fl!("about-hardware"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let desc = &section.descriptions;

            let mut section_builder = settings::section()
                .title(&section.title)
                .add(
                    settings::flex_item(&*desc[model], text::body(&page.info.hardware_model))
                        .align_items(Alignment::Center),
                )
                .add(
                    settings::flex_item(&*desc[memory], text::body(&page.info.memory))
                        .align_items(Alignment::Center),
                )
                .add(
                    settings::flex_item(&*desc[processor], text::body(&page.info.processor))
                        .align_items(Alignment::Center),
                );

            for card in &page.info.graphics {
                section_builder = section_builder.add(
                    settings::flex_item(&*desc[graphics], text::body(card.as_str()))
                        .align_items(Alignment::Center),
                );
            }

            section_builder
                .add(
                    settings::flex_item(
                        &*desc[disk_capacity],
                        text::body(&page.info.disk_capacity),
                    )
                    .align_items(Alignment::Center),
                )
                .into()
        })
}

fn os() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        os = fl!("about-os", "os");
        os_arch = fl!("about-os", "os-architecture");
        kernel = fl!("about-os", "kernel");
        desktop = fl!("about-os", "desktop-environment");
        windowing_system = fl!("about-os", "windowing-system");
    });

    Section::default()
        .title(fl!("about-os"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let desc = &section.descriptions;
            settings::section()
                .title(&section.title)
                .add(
                    settings::flex_item(&*desc[os], text::body(&page.info.operating_system))
                        .align_items(Alignment::Center),
                )
                .add(
                    settings::flex_item(&*desc[os_arch], text::body(&page.info.os_architecture))
                        .align_items(Alignment::Center),
                )
                .add(
                    settings::flex_item(&*desc[kernel], text::body(&page.info.kernel_version))
                        .align_items(Alignment::Center),
                )
                .add(
                    settings::flex_item(
                        &*desc[desktop],
                        text::body(&page.info.desktop_environment),
                    )
                    .align_items(Alignment::Center),
                )
                .add(
                    settings::flex_item(
                        &*desc[windowing_system],
                        text::body(&page.info.windowing_system),
                    )
                    .align_items(Alignment::Center),
                )
                .into()
        })
}

// Related settings: for 2nd COSMIC release
// fn related() -> Section<crate::pages::Message> {
//     Section::default()
//         .title(fl!("about-related"))
//         .descriptions(vec![fl!("about-related", "support").into()])
//         .view::<Page>(move |_binder, _page, section| {
//             settings::section().title(&section.title)
//                 .add(settings::item(&*section.descriptions[0], text::body("TODO")))
//                 .into()
//         })
// }

// fn page(app: &crate::SettingsApp) -> &Page {
//     app.pages
//         .resource::<Page>()
//         .expect("missing system->about page")
// }

#[cfg(test)]
mod tests {
    use super::os_release_value;

    #[test]
    fn os_release_values() {
        let content = "PRETTY_NAME=\"eyahOS 1\"\nLOGO=eyahos\nEMPTY=\n";
        let value = |key| os_release_value(content, key);
        assert_eq!(value("PRETTY_NAME").as_deref(), Some("eyahOS 1"));
        assert_eq!(value("LOGO").as_deref(), Some("eyahos"));
        assert_eq!(value("EMPTY"), None);
        assert_eq!(value("NAME"), None);
    }
}
