// Copyright 2023 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

//! Night light settings on the Displays page.
//!
//! The settings are stored in the `com.system76.CosmicSettings.NightLight` config.
//! The settings daemon watches that config and applies the color temperature to
//! each display through the compositor's gamma control.

use super::{Message, Page};
use cosmic::iced::Length;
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

/// Spin button limits for custom schedule times.
const MAX_HOUR: u8 = 23;
const MINUTE_STEP: u8 = 5;
const MAX_MINUTE: u8 = 55;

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

        let Some(change) = change_for(&self.config, message) else {
            return;
        };

        let result = match change {
            Change::Enabled(enabled) => self.config.set_enabled(helper, enabled),
            Change::Temperature(temperature) => self.config.set_temperature(helper, temperature),
            Change::Schedule(schedule) => self.config.set_schedule(helper, schedule),
        };

        if let Err(err) = result {
            tracing::error!(?err, "failed to write night light config");
        }
    }
}

/// A config value to write in response to a [`NightLight`] message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Enabled(bool),
    Temperature(u32),
    Schedule(NightLightSchedule),
}

/// Works out what a message changes in `config`, without writing anything.
///
/// Returns `None` when the message does not apply, such as a custom time
/// change while the schedule is not custom.
fn change_for(config: &NightLightConfig, message: NightLight) -> Option<Change> {
    Some(match message {
        NightLight::Toggle(enabled) => Change::Enabled(enabled),

        NightLight::Temperature(temperature) => Change::Temperature(snap_temperature(temperature)),

        NightLight::Schedule(position) => Change::Schedule(match position {
            0 => NightLightSchedule::SunsetToSunrise,
            1 => match config.schedule {
                custom @ NightLightSchedule::Custom { .. } => custom,
                _ => NightLightSchedule::Custom {
                    start: DEFAULT_CUSTOM_START,
                    end: DEFAULT_CUSTOM_END,
                },
            },
            _ => NightLightSchedule::AlwaysOn,
        }),

        NightLight::StartHour(_)
        | NightLight::StartMinute(_)
        | NightLight::EndHour(_)
        | NightLight::EndMinute(_) => {
            let NightLightSchedule::Custom { mut start, mut end } = config.schedule else {
                return None;
            };

            match message {
                NightLight::StartHour(hour) => start.0 = clamp_hour(hour),
                NightLight::StartMinute(minute) => start.1 = snap_minute(minute),
                NightLight::EndHour(hour) => end.0 = clamp_hour(hour),
                NightLight::EndMinute(minute) => end.1 = snap_minute(minute),
                _ => unreachable!(),
            }

            Change::Schedule(NightLightSchedule::Custom { start, end })
        }
    })
}

/// Clamps a temperature to the supported range and rounds it to the slider step.
fn snap_temperature(temperature: u32) -> u32 {
    let rounded =
        temperature.saturating_add(TEMPERATURE_STEP / 2) / TEMPERATURE_STEP * TEMPERATURE_STEP;
    rounded.clamp(NIGHT_LIGHT_MIN_TEMPERATURE, NIGHT_LIGHT_MAX_TEMPERATURE)
}

fn clamp_hour(hour: u8) -> u8 {
    hour.min(MAX_HOUR)
}

/// Clamps a minute to the spin button range and rounds it down to its step.
fn snap_minute(minute: u8) -> u8 {
    minute.min(MAX_MINUTE) / MINUTE_STEP * MINUTE_STEP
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
        MAX_HOUR,
        move |v| Message::NightLight(on_hour(v)),
    );

    let minute = widget::spin_button(
        format!("{minute:02}"),
        fl!("time-minute"),
        minute,
        MINUTE_STEP,
        0,
        MAX_MINUTE,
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
                    .add(
                        settings::item::builder(&*descriptions[temperature]).flex_control(
                            widget::row::with_capacity(2)
                                .spacing(12)
                                .align_y(cosmic::iced::Alignment::Center)
                                .width(Length::Fill)
                                .push(widget::text::body(format!("{temperature_value} K")))
                                .push(
                                    widget::slider(
                                        NIGHT_LIGHT_MIN_TEMPERATURE..=NIGHT_LIGHT_MAX_TEMPERATURE,
                                        temperature_value,
                                        |kelvin| {
                                            Message::NightLight(NightLight::Temperature(kelvin))
                                        },
                                    )
                                    .step(TEMPERATURE_STEP)
                                    .width(Length::Fill)
                                    .apply(widget::container)
                                    .max_width(250),
                                ),
                        ),
                    )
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

                if let NightLightSchedule::Custom {
                    start: from,
                    end: to,
                } = config.schedule
                {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn config(schedule: NightLightSchedule) -> NightLightConfig {
        NightLightConfig {
            schedule,
            ..NightLightConfig::default()
        }
    }

    fn custom(start: (u8, u8), end: (u8, u8)) -> NightLightSchedule {
        NightLightSchedule::Custom { start, end }
    }

    #[test]
    fn toggle_sets_enabled() {
        let config = NightLightConfig::default();
        assert_eq!(
            change_for(&config, NightLight::Toggle(true)),
            Some(Change::Enabled(true))
        );
        assert_eq!(
            change_for(&config, NightLight::Toggle(false)),
            Some(Change::Enabled(false))
        );
    }

    #[test]
    fn temperature_is_clamped() {
        let config = NightLightConfig::default();
        let temperature = |k| change_for(&config, NightLight::Temperature(k));
        assert_eq!(temperature(0), Some(Change::Temperature(1000)));
        assert_eq!(temperature(999), Some(Change::Temperature(1000)));
        assert_eq!(temperature(6500), Some(Change::Temperature(6500)));
        assert_eq!(temperature(6600), Some(Change::Temperature(6500)));
        assert_eq!(temperature(u32::MAX), Some(Change::Temperature(6500)));
    }

    #[test]
    fn temperature_snaps_to_step() {
        assert_eq!(snap_temperature(4000), 4000);
        assert_eq!(snap_temperature(4049), 4000);
        assert_eq!(snap_temperature(4050), 4100);
        assert_eq!(snap_temperature(1001), 1000);
        assert_eq!(snap_temperature(6499), 6500);
        for k in (900..=6700).step_by(7) {
            let snapped = snap_temperature(k);
            assert_eq!(snapped % TEMPERATURE_STEP, 0, "{k} snapped to {snapped}");
            assert!((1000..=6500).contains(&snapped));
        }
    }

    #[test]
    fn schedule_positions_select_schedules() {
        let config = NightLightConfig::default();
        let schedule = |p| change_for(&config, NightLight::Schedule(p));
        assert_eq!(
            schedule(0),
            Some(Change::Schedule(NightLightSchedule::SunsetToSunrise))
        );
        assert_eq!(
            schedule(2),
            Some(Change::Schedule(NightLightSchedule::AlwaysOn))
        );
        // Out-of-range positions fall back to always on, like before.
        assert_eq!(
            schedule(9),
            Some(Change::Schedule(NightLightSchedule::AlwaysOn))
        );
    }

    #[test]
    fn schedule_position_round_trips() {
        for schedule in [
            NightLightSchedule::SunsetToSunrise,
            custom((20, 0), (7, 0)),
            NightLightSchedule::AlwaysOn,
        ] {
            let position = schedule_position(&schedule);
            let config = config(schedule);
            assert_eq!(
                change_for(&config, NightLight::Schedule(position)),
                Some(Change::Schedule(schedule))
            );
        }
    }

    #[test]
    fn switching_to_custom_uses_default_times() {
        for schedule in [
            NightLightSchedule::SunsetToSunrise,
            NightLightSchedule::AlwaysOn,
        ] {
            assert_eq!(
                change_for(&config(schedule), NightLight::Schedule(1)),
                Some(Change::Schedule(custom((20, 0), (7, 0))))
            );
        }
    }

    #[test]
    fn switching_to_custom_keeps_saved_times() {
        let saved = custom((22, 30), (6, 15));
        assert_eq!(
            change_for(&config(saved), NightLight::Schedule(1)),
            Some(Change::Schedule(saved))
        );
    }

    #[test]
    fn custom_time_changes_update_one_field() {
        let config = config(custom((20, 0), (7, 0)));
        assert_eq!(
            change_for(&config, NightLight::StartHour(21)),
            Some(Change::Schedule(custom((21, 0), (7, 0))))
        );
        assert_eq!(
            change_for(&config, NightLight::StartMinute(45)),
            Some(Change::Schedule(custom((20, 45), (7, 0))))
        );
        assert_eq!(
            change_for(&config, NightLight::EndHour(6)),
            Some(Change::Schedule(custom((20, 0), (6, 0))))
        );
        assert_eq!(
            change_for(&config, NightLight::EndMinute(30)),
            Some(Change::Schedule(custom((20, 0), (7, 30))))
        );
    }

    #[test]
    fn custom_time_limits() {
        let config = config(custom((20, 0), (7, 0)));
        assert_eq!(
            change_for(&config, NightLight::StartHour(24)),
            Some(Change::Schedule(custom((23, 0), (7, 0))))
        );
        assert_eq!(
            change_for(&config, NightLight::EndHour(u8::MAX)),
            Some(Change::Schedule(custom((20, 0), (23, 0))))
        );
        assert_eq!(
            change_for(&config, NightLight::StartMinute(59)),
            Some(Change::Schedule(custom((20, 55), (7, 0))))
        );
        assert_eq!(
            change_for(&config, NightLight::EndMinute(7)),
            Some(Change::Schedule(custom((20, 0), (7, 5))))
        );
        for minute in 0..=u8::MAX {
            let snapped = snap_minute(minute);
            assert_eq!(snapped % MINUTE_STEP, 0);
            assert!(snapped <= MAX_MINUTE);
        }
    }

    #[test]
    fn custom_time_ignored_without_custom_schedule() {
        for schedule in [
            NightLightSchedule::SunsetToSunrise,
            NightLightSchedule::AlwaysOn,
        ] {
            let config = config(schedule);
            assert_eq!(change_for(&config, NightLight::StartHour(1)), None);
            assert_eq!(change_for(&config, NightLight::StartMinute(5)), None);
            assert_eq!(change_for(&config, NightLight::EndHour(1)), None);
            assert_eq!(change_for(&config, NightLight::EndMinute(5)), None);
        }
    }
}
