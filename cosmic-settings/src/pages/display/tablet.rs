// Copyright 2026 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

//! Tablet mode and automatic rotation. The section is only there if the compositor has a tablet
//! mode.

use super::Page;
use cosmic::cosmic_config::{self, ConfigGet, ConfigSet};
use cosmic::widget::{self, settings};
use cosmic_settings_page::Section;

const COMPOSITOR: &str = "com.system76.CosmicComp";
const TABLET_MODE: &str = "tablet_mode";
/// Settings of the tablet shell
const TABLET: &str = "io.github.cosmic_ext.Tablet";
const ROTATION_LOCK: &str = "rotation_lock";
/// The opposite of tablet mode. cosmic-settings-daemon passes it on to the compositor, the panel,
/// the toolkit and others.
const DESKTOP_MODE: &str = "desktop_mode";

#[derive(Clone, Copy, Debug)]
pub enum Message {
    TabletMode(bool),
    AutoRotate(bool),
}

#[derive(Debug, Default)]
pub struct State {
    /// `None` where the compositor does not have it
    tablet_mode: Option<bool>,
    auto_rotate: bool,
}

fn get(id: &str, key: &str) -> Option<bool> {
    cosmic_config::Config::new(id, 1).ok()?.get(key).ok()
}

fn set(id: &str, key: &str, value: bool) {
    let result = cosmic_config::Config::new(id, 1).and_then(|config| config.set(key, value));
    if let Err(why) = result {
        tracing::error!(?why, "failed to set {key}");
    }
}

impl State {
    pub fn reload(&mut self) {
        self.tablet_mode = get(COMPOSITOR, TABLET_MODE);
        self.auto_rotate = !get(TABLET, ROTATION_LOCK).unwrap_or_default();
    }

    pub fn update(&mut self, message: Message) {
        match message {
            Message::TabletMode(enabled) => {
                self.tablet_mode = Some(enabled);
                if get(TABLET, DESKTOP_MODE).unwrap_or_default() == enabled {
                    set(TABLET, DESKTOP_MODE, !enabled);
                } else {
                    // The daemon sees no change, for example on a computer that was never a tablet.
                    set(COMPOSITOR, TABLET_MODE, enabled);
                }
            }
            Message::AutoRotate(enabled) => {
                self.auto_rotate = enabled;
                set(TABLET, ROTATION_LOCK, !enabled);
            }
        }
    }
}

pub fn section() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        tablet_mode = fl!("tablet-mode");
        tablet_mode_desc = fl!("tablet-mode", "desc");
        auto_rotate = fl!("tablet-mode", "auto-rotate");
    });

    Section::default()
        .title(fl!("tablet-mode"))
        .descriptions(descriptions)
        .show_while::<Page>(|page| page.tablet.tablet_mode.is_some())
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let message =
                |message| crate::pages::Message::Displays(super::Message::Tablet(message));

            widget::list_column()
                .add(
                    settings::item::builder(&*descriptions[tablet_mode])
                        .description(&*descriptions[tablet_mode_desc])
                        .toggler(
                            page.tablet.tablet_mode.unwrap_or_default(),
                            move |enabled| message(Message::TabletMode(enabled)),
                        ),
                )
                .add(
                    settings::item::builder(&*descriptions[auto_rotate])
                        .toggler(page.tablet.auto_rotate, move |enabled| {
                            message(Message::AutoRotate(enabled))
                        }),
                )
                .into()
        })
}
