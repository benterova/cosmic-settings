// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

//! Night light settings on the Displays page.
//!
//! The settings are stored in the `com.system76.CosmicSettings.NightLight` config.
//! The settings daemon watches that config and applies the color temperature to
//! each display through the compositor's gamma control.

use super::{Message, Page};
use cosmic::widget::{self, dropdown, settings};
use cosmic::{Apply, Element};
use cosmic_config::CosmicConfigEntry;
use cosmic_settings_daemon_config::{
    NIGHT_LIGHT_MAX_TEMPERATURE, NIGHT_LIGHT_MIN_TEMPERATURE, NightLight as NightLightConfig,
    NightLightSchedule,
};
use cosmic_settings_page::Section;

/// Slider step for the color temperature, in kelvin.
const TEMPERATURE_STEP: u32 = 100;

/// Default custom schedule, used when switching to custom times.
const DEFAULT_CUSTOM_START: (u8, u8) = (20, 0);
const DEFAULT_CUSTOM_END: (u8, u8) = (7, 0);

/// Night light preferences
#[derive(Clone, Copy, Debug)]
pub enum NightLight {
    /// Toggles night light.
    Toggle(bool),
    /// Changes the color temperature, in kelvin.
    Temperature(u32),
    /// Selects a schedule by its position in the schedule dropdown.
    Schedule(usize),
    /// Sets the hour of the custom start time.
    StartHour(u8),
    /// Sets the minute of the custom start time.
    StartMinute(u8),
    /// Sets the hour of the custom end time.
    EndHour(u8),
    /// Sets the minute of the custom end time.
    EndMinute(u8),
}

/// Night light state held by the Displays page.
pub struct State {
    helper: Option<cosmic_config::Config>,
    pub config: NightLightConfig,
    /// Labels for the schedule dropdown, in the order of [`schedule_position`].
    schedules: Vec<String>,
}

impl Default for State {
    fn default() -> Self {
        let helper = NightLightConfig::config()
            .inspect_err(|err| tracing::error!(?err, "failed to open night light config"))
            .ok();

        let mut state = Self {
            helper,
            config: NightLightConfig::default(),
            schedules: vec![
                fl!("night-light", "auto"),
                fl!("night-light", "custom"),
                fl!("night-light", "always"),
            ],
        };

        state.reload();
        state
    }
}

impl State {
    /// Reads the stored night light config.
    pub fn reload(&mut self) {
        let Some(helper) = self.helper.as_ref() else {
            return;
        };

        self.config = NightLightConfig::get_entry(helper).unwrap_or_else(|(errs, config)| {
            for err in errs.into_iter().filter(cosmic_config::Error::is_err) {
                tracing::warn!(?err, "error while reading night light config");
            }
            config
        });
    }

    pub fn update(&mut self, message: NightLight) {
        let Some(helper) = self.helper.as_ref() else {
            return;
        };

        let result = match message {
            NightLight::Toggle(enabled) => self.config.set_enabled(helper, enabled),

            NightLight::Temperature(temperature) => self.config.set_temperature(
                helper,
                temperature.clamp(NIGHT_LIGHT_MIN_TEMPERATURE, NIGHT_LIGHT_MAX_TEMPERATURE),
            ),

            NightLight::Schedule(position) => {
                let schedule = match position {
                    0 => NightLightSchedule::SunsetToSunrise,
                    1 => match self.config.schedule {
                        custom @ NightLightSchedule::Custom { .. } => custom,
                        _ => NightLightSchedule::Custom {
                            start: DEFAULT_CUSTOM_START,
                            end: DEFAULT_CUSTOM_END,
                        },
                    },
                    _ => NightLightSchedule::AlwaysOn,
                };

                self.config.set_schedule(helper, schedule)
            }

            NightLight::StartHour(_)
            | NightLight::StartMinute(_)
            | NightLight::EndHour(_)
            | NightLight::EndMinute(_) => {
                let NightLightSchedule::Custom { mut start, mut end } = self.config.schedule
                else {
                    return;
                };

                match message {
                    NightLight::StartHour(hour) => start.0 = hour.min(23),
                    NightLight::StartMinute(minute) => start.1 = minute.min(59),
                    NightLight::EndHour(hour) => end.0 = hour.min(23),
                    NightLight::EndMinute(minute) => end.1 = minute.min(59),
                    _ => unreachable!(),
                }

                self.config
                    .set_schedule(helper, NightLightSchedule::Custom { start, end })
            }
        };

        if let Err(err) = result {
            tracing::error!(?err, "failed to write night light config");
        }
    }
}

/// Position of a schedule in the schedule dropdown.
fn schedule_position(schedule: &NightLightSchedule) -> usize {
    match schedule {
        NightLightSchedule::SunsetToSunrise => 0,
        NightLightSchedule::Custom { .. } => 1,
        NightLightSchedule::AlwaysOn => 2,
    }
}

fn map_message(message: Message) -> crate::app::Message {
    crate::app::Message::PageMessage(crate::pages::Message::Displays(message))
}

/// A row of hour and minute spin buttons for a custom schedule time.
fn time_control<'a>(
    (hour, minute): (u8, u8),
    on_hour: fn(u8) -> NightLight,
    on_minute: fn(u8) -> NightLight,
) -> Element<'a, Message> {
    let hour = widget::spin_button(
        format!("{hour:02}"),
        fl!("time-hour"),
        hour,
        1,
        0,
        23,
        move |v| Message::NightLight(on_hour(v)),
    );

    let minute = widget::spin_button(
        format!("{minute:02}"),
        fl!("time-minute"),
        minute,
        5,
        0,
        59,
        move |v| Message::NightLight(on_minute(v)),
    );

    widget::row::with_capacity(3)
        .spacing(8)
        .align_y(cosmic::iced::Alignment::Center)
        .push(hour)
        .push(widget::text::body(":"))
        .push(minute)
        .into()
}

pub fn section() -> Section<crate::pages::Message> {
    crate::slab!(descriptions {
        night_light = fl!("night-light");
        description = fl!("night-light", "desc");
        temperature = fl!("night-light", "temperature");
        schedule = fl!("night-light", "schedule");
        start = fl!("night-light", "start");
        end = fl!("night-light", "end");
    });

    Section::default()
        .title(fl!("night-light"))
        .descriptions(descriptions)
        .view::<Page>(move |_binder, page, section| {
            let descriptions = &section.descriptions;
            let state = &page.night_light;
            let config = &state.config;

            let mut list = widget::list_column().add(
                settings::item::builder(&*descriptions[night_light])
                    .description(&*descriptions[description])
                    .toggler(config.enabled, |enabled| {
                        Message::NightLight(NightLight::Toggle(enabled))
                    }),
            );

            if config.enabled {
                let temperature_value = config.clamped_temperature();

                list = list
                    .add(settings::item(
                        &*descriptions[temperature],
                        widget::row::with_capacity(2)
                            .spacing(12)
                            .align_y(cosmic::iced::Alignment::Center)
                            .push(widget::text::body(format!("{temperature_value} K")))
                            .push(
                                widget::slider(
                                    NIGHT_LIGHT_MIN_TEMPERATURE..=NIGHT_LIGHT_MAX_TEMPERATURE,
                                    temperature_value,
                                    |kelvin| Message::NightLight(NightLight::Temperature(kelvin)),
                                )
                                .step(TEMPERATURE_STEP)
                                .width(250),
                            ),
                    ))
                    .add(settings::item(
                        &*descriptions[schedule],
                        dropdown::popup_dropdown(
                            &state.schedules,
                            Some(schedule_position(&config.schedule)),
                            |position| Message::NightLight(NightLight::Schedule(position)),
                            cosmic::iced::window::Id::RESERVED,
                            Message::Surface,
                            map_message,
                        ),
                    ));

                if let NightLightSchedule::Custom { start: from, end: to } = config.schedule {
                    list = list
                        .add(settings::item(
                            &*descriptions[start],
                            time_control(from, NightLight::StartHour, NightLight::StartMinute),
                        ))
                        .add(settings::item(
                            &*descriptions[end],
                            time_control(to, NightLight::EndHour, NightLight::EndMinute),
                        ));
                }
            }

            list.apply(Element::from)
                .map(crate::pages::Message::Displays)
        })
}
