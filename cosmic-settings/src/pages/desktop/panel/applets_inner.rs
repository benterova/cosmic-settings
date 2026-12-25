use cosmic::app::ContextDrawer;
use cosmic::cosmic_theme::palette::WithAlpha;
use cosmic::iced::clipboard::dnd::{
    DndAction, DndDestinationRectangle, DndEvent, OfferEvent, SourceEvent,
};
use cosmic::iced::clipboard::mime::AsMimeTypes;
use cosmic::iced::id::Internal;

use cosmic::iced;
use cosmic::iced::core::clipboard::IconSurface;
use cosmic::iced::core::text::{Ellipsize, EllipsizeHeightLimit};
use cosmic::iced::core::time::{Duration, Instant};
use cosmic::widget::{
    Column, Row, button, column, container, divider, icon, list_column, popover, row, text,
    text_input,
};

use cosmic::cosmic_config::{Config, CosmicConfigEntry};
use cosmic::iced::core::widget::{Operation, Tree, tree};
use cosmic::iced::core::{Clipboard, Shell, Widget, layout, renderer, window};
use cosmic::iced::runtime::Task;
use cosmic::iced::runtime::core::id::Id;
use cosmic::iced::{
    Alignment, Border, Color, Length, Point, Rectangle, Size, Vector, event, mouse, overlay, touch,
};
use cosmic::{Apply, Element, theme};

use std::borrow::Cow;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::{app, pages};
use cosmic_panel_config::CosmicPanelConfig;
use cosmic_settings_page::{self as page, Section, section};
use freedesktop_desktop_entry::DesktopEntry;
use slotmap::{Key, SlotMap};
use tracing::error;

const MIME_TYPE: &str = "text/uri-list";

// radius is 8.0
const DRAG_START_DISTANCE_SQUARED: f32 = 64.0;

/// All rows have the same height, so that they stay in place while one is moved
/// between them.
const ROW_HEIGHT: f32 = 60.0;
const ROW_PADDING: f32 = 8.0;
/// The part of a row, from its left edge, that a finger can drag at once.
const HANDLE_WIDTH: f32 = 48.0;
/// How long to wait for the end of a drag to be reported after its drop.
const DROP_TIMEOUT: Duration = Duration::from_millis(1000);

/// Only one page with this list is shown at a time.
static REORDER_ID: LazyLock<Id> = LazyLock::new(Id::unique);

pub struct Page {
    pub(crate) entity: page::Entity,
    /// `None` until the desktop entries were read.
    pub(crate) available_entries: Option<Vec<Applet<'static>>>,
    pub(crate) config_helper: Option<Config>,
    pub(crate) current_config: Option<CosmicPanelConfig>,
    pub(crate) drag: Option<Drag>,
    /// The applet whose menu is open.
    pub(crate) menu: Option<String>,
    pub(crate) search: String,
    pub(crate) context: Option<ContextDrawerVariant>,
}

impl Default for Page {
    fn default() -> Self {
        let config_helper = CosmicPanelConfig::cosmic_config("Panel").ok();
        let current_config = config_helper.as_ref().and_then(|config_helper| {
            let panel_config = CosmicPanelConfig::get_entry(config_helper).ok()?;
            // If the config is not present, it will be created with the default values and the name will not match
            (panel_config.name == "Panel").then_some(panel_config)
        });
        Self {
            entity: page::Entity::null(),
            available_entries: None,
            config_helper,
            current_config,
            drag: None,
            menu: None,
            search: String::new(),
            context: None,
        }
    }
}

/// Reads all desktop entries to find the installed applets, on a thread that may block.
pub fn load_applets() -> Task<Message> {
    cosmic::task::future(async {
        let applets = tokio::task::spawn_blocking(|| {
            freedesktop_desktop_entry::Iter::new(freedesktop_desktop_entry::default_paths())
                .filter_map(|p| Applet::try_from(Cow::from(p)).ok())
                .collect()
        })
        .await
        .unwrap_or_default();

        Message::Applets(applets)
    })
}

pub trait AppletsPage {
    fn inner(&self) -> &Page;

    fn inner_mut(&mut self) -> &mut Page;
}

impl AppletsPage for Page {
    fn inner(&self) -> &Page {
        self
    }

    fn inner_mut(&mut self) -> &mut Page {
        self
    }
}

impl page::Page<crate::pages::Message> for Page {
    fn set_id(&mut self, entity: page::Entity) {
        self.entity = entity;
    }

    #[allow(clippy::too_many_lines)]
    fn content(
        &self,
        sections: &mut SlotMap<section::Entity, Section<crate::pages::Message>>,
    ) -> Option<page::Content> {
        Some(vec![
            sections.insert(lists::<Page, _>(pages::Message::PanelApplet)),
        ])
    }

    fn info(&self) -> page::Info {
        page::Info::new("panel_applets", "preferences-dock-symbolic").title(fl!("applets"))
    }

    fn header_view(&self) -> Option<Element<'_, crate::pages::Message>> {
        let content = row::with_capacity(1)
            .push(button::standard(fl!("add-applet")).on_press(Message::AddAppletDrawer))
            .apply(container)
            .width(Length::Fill)
            .align_x(Alignment::End)
            .apply(Element::from)
            .map(crate::pages::Message::PanelApplet);

        Some(content)
    }

    fn back(&self) -> Option<pages::Message> {
        self.menu
            .as_ref()
            .map(|_| pages::Message::PanelApplet(Message::Menu(None)))
    }

    fn context_drawer(&self) -> Option<ContextDrawer<'_, pages::Message>> {
        Some(match self.context {
            Some(ContextDrawerVariant::AddApplet) => {
                let search_input = text_input::search_input(fl!("search-applets"), &self.search)
                    .on_input(Message::Search)
                    .on_paste(Message::Search)
                    .width(Length::Fixed(312.0))
                    .apply(Element::from)
                    .map(crate::pages::Message::PanelApplet);

                cosmic::app::context_drawer(
                    self.add_applet_view(crate::pages::Message::PanelApplet),
                    crate::pages::Message::CloseContextDrawer,
                )
                .title(fl!("add-applet"))
                .header(search_input)
            }
            None => return None,
        })
    }

    fn on_enter(&mut self) -> Task<crate::pages::Message> {
        load_applets().map(crate::pages::Message::PanelApplet)
    }

    fn on_leave(&mut self) -> Task<crate::pages::Message> {
        self.leave();
        Task::none()
    }
}

impl page::AutoBind<crate::pages::Message> for Page {}

/// A place in the panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    /// 0 is the start, 1 the center and 2 the end.
    segment: usize,
    /// The applet that follows, unless this is the last place of the segment.
    before: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Message {
    Remove(String),
    /// An applet is picked up.
    Lift(String),
    /// The applet that was picked up is over this place.
    Place(Slot),
    /// The applet that was picked up is not over the lists.
    PutBack,
    /// The applet that was picked up stays where it is.
    Drop,
    Cancel,
    /// Moves an applet without dragging it.
    Move(String, Slot),
    Menu(Option<String>),
    Applets(Vec<Applet<'static>>),
    PanelConfig(Box<CosmicPanelConfig>),
    Search(String),
    AddApplet(Applet<'static>),
    AddAppletDrawer,
}

/// The applet that is dragged.
#[derive(Clone, Debug)]
pub struct Drag {
    id: String,
    /// The order to return to.
    home: Segments,
}

/// The applets of the start, the center and the end, in their order.
///
/// Changing the order takes an applet out and puts it in again in one step. No
/// applet can get lost, whatever a drag does. This includes those that are in the
/// configuration but not installed, which are not shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Segments([Vec<String>; 3]);

impl Segments {
    fn of(config: &CosmicPanelConfig) -> Self {
        let (start, end) = config.plugins_wings.clone().unwrap_or_default();
        Self([
            start,
            config.plugins_center.clone().unwrap_or_default(),
            end,
        ])
    }

    fn write(self, config: &mut CosmicPanelConfig) {
        let [start, center, end] = self.0;
        if config.plugins_wings.is_some() || !start.is_empty() || !end.is_empty() {
            config.plugins_wings = Some((start, end));
        }
        if config.plugins_center.is_some() || !center.is_empty() {
            config.plugins_center = Some(center);
        }
    }

    fn contains(&self, id: &str) -> bool {
        self.0.iter().flatten().any(|other| other == id)
    }

    fn place(&mut self, id: &str, slot: &Slot) {
        if slot.segment >= self.0.len() || slot.before.as_deref() == Some(id) {
            return;
        }
        let Some((segment, index)) = self.0.iter().enumerate().find_map(|(segment, list)| {
            let index = list.iter().position(|other| other == id)?;
            Some((segment, index))
        }) else {
            return;
        };
        let applet = self.0[segment].remove(index);
        let list = &mut self.0[slot.segment];
        let index = slot
            .before
            .as_ref()
            .and_then(|before| list.iter().position(|other| other == before))
            .unwrap_or(list.len());
        list.insert(index, applet);
    }
}

pub enum ContextDrawerVariant {
    AddApplet,
}

impl Page {
    /// Shows the applet that is dragged where it came from.
    fn put_back(&mut self) {
        if let Some(drag) = self.drag.as_ref()
            && let Some(config) = self.current_config.as_mut()
        {
            drag.home.clone().write(config);
        }
    }

    /// Ends a drag that the page can no longer follow.
    pub(crate) fn leave(&mut self) {
        self.put_back();
        self.drag = None;
        self.menu = None;
    }

    pub fn save(&self) {
        let Some(config) = self.current_config.as_ref() else {
            error!("No panel config. Failed to save applets.");
            return;
        };
        let Some(helper) = self.config_helper.as_ref() else {
            error!("No panel config helper. Failed to save applets.");
            return;
        };
        if let Err(e) = config.write_entry(helper) {
            error!("Failed to save applets: {:?}", e);
        }
    }

    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn add_applet_view<T: Fn(Message) -> crate::pages::Message + Copy + 'static>(
        &self,
        msg_map: T,
    ) -> Element<'_, crate::pages::Message> {
        let cosmic::cosmic_theme::Spacing {
            space_xxxs,
            space_xs,
            ..
        } = theme::spacing();
        let mut list_column = list_column();
        let Some(available_entries) = self.available_entries.as_ref() else {
            return list_column.add(text::body(fl!("applets-loading"))).into();
        };
        let mut has_some = false;
        for info in available_entries.iter().filter(|a| a.matches(&self.search)) {
            if let Some(config) = self.current_config.as_ref() {
                if let Some(center) = config.plugins_center.as_ref()
                    && center.iter().any(|a| a.as_str() == info.id.as_ref())
                {
                    continue;
                }

                if let Some(wings) = config.plugins_wings.as_ref()
                    && wings
                        .0
                        .iter()
                        .chain(wings.1.iter())
                        .any(|a| a.as_str() == info.id.as_ref())
                {
                    continue;
                }
            }
            has_some = true;
            list_column = list_column.add(
                row::with_children(vec![
                    icon::from_name(&*info.icon).size(32).icon().into(),
                    column::with_capacity(2)
                        .push(text::body(info.name.clone()))
                        .push_maybe(if info.description.is_empty() {
                            None
                        } else {
                            Some(text::caption(info.description.clone()))
                        })
                        .spacing(space_xxxs)
                        .width(Length::Fill)
                        .into(),
                    button::text(fl!("add"))
                        .on_press(msg_map(Message::AddApplet(info.clone())))
                        .into(),
                ])
                .padding([space_xxxs, 0])
                .spacing(space_xs)
                .align_y(Alignment::Center),
            );
        }
        if !has_some {
            list_column = list_column.add(
                text::body(fl!("no-applets-found"))
                    .width(Length::Fill)
                    .align_x(Alignment::Center),
            );
        }

        list_column.into()
    }

    #[allow(clippy::too_many_lines)]
    pub fn update(&mut self, message: Message) -> Task<app::Message> {
        match message {
            Message::PanelConfig(c) => {
                let segments = Segments::of(&c);
                self.current_config = Some(*c);
                self.drag = self.drag.take().and_then(|drag| {
                    segments.contains(&drag.id).then_some(Drag {
                        id: drag.id,
                        home: segments,
                    })
                });
            }
            Message::Applets(applets) => {
                self.available_entries = Some(applets);
            }
            Message::Lift(id) => {
                self.menu = None;
                self.put_back();
                if let Some(config) = self.current_config.as_ref() {
                    let home = Segments::of(config);
                    self.drag = home.contains(&id).then_some(Drag { id, home });
                }
            }
            Message::Place(slot) => {
                if let Some(drag) = self.drag.as_ref()
                    && let Some(config) = self.current_config.as_mut()
                {
                    let mut segments = Segments::of(config);
                    segments.place(&drag.id, &slot);
                    segments.write(config);
                }
            }
            Message::PutBack => self.put_back(),
            Message::Drop => {
                if let Some(drag) = self.drag.take()
                    && let Some(config) = self.current_config.as_ref()
                    && Segments::of(config) != drag.home
                {
                    self.save();
                }
            }
            Message::Cancel => {
                self.put_back();
                self.drag = None;
            }
            Message::Move(id, slot) => {
                self.menu = None;
                let Some(config) = self.current_config.as_mut() else {
                    return Task::none();
                };
                let mut segments = Segments::of(config);
                segments.place(&id, &slot);
                segments.write(config);
                self.save();
            }
            Message::Menu(menu) => {
                self.menu = menu;
            }
            Message::Remove(to_remove) => {
                self.menu = None;
                let Some(config) = self.current_config.as_mut() else {
                    return Task::none();
                };
                let mut segments = Segments::of(config);
                for list in &mut segments.0 {
                    list.retain(|id| id != &to_remove);
                }
                segments.write(config);
                self.save();
            }
            Message::Search(text) => {
                self.search = text;
            }
            Message::AddApplet(applet) => {
                // TODO ask design team
                let Some(config) = self.current_config.as_mut() else {
                    return Task::none();
                };
                let list = if let Some((list, _)) = config.plugins_wings.as_mut() {
                    list
                } else {
                    config.plugins_wings = Some((Vec::new(), Vec::new()));
                    &mut config.plugins_wings.as_mut().unwrap().0
                };

                list.push(applet.id.to_string());
                self.save();
            }
            Message::AddAppletDrawer => {
                self.context = Some(ContextDrawerVariant::AddApplet);
                return cosmic::task::message(app::Message::OpenContextDrawer(self.entity));
            }
        };
        Task::none()
    }
}

#[allow(clippy::too_many_lines)]
pub fn lists<
    P: page::Page<crate::pages::Message> + AppletsPage,
    T: Fn(Message) -> crate::pages::Message + Copy + 'static,
>(
    msg_map: T,
) -> Section<crate::pages::Message> {
    Section::default().view::<P>(move |_binder, page, _section| {
        let page = page.inner();
        let Some(config) = page.current_config.as_ref() else {
            return Element::from(text::body(fl!("unknown")));
        };
        // Without the entries, no applet has a name, and all would seem to be gone.
        let Some(available_entries) = page.available_entries.as_ref() else {
            return Element::from(text::body(fl!("applets-loading")));
        };
        let segments = Segments::of(config);
        let is_home = page.drag.as_ref().is_none_or(|drag| drag.home == segments);
        let shown = segments.0.map(|list| {
            list.iter()
                .filter_map(|id| available_entries.iter().find(|e| e.id == id.as_str()))
                .map(Applet::borrowed)
                .collect()
        });

        AppletReorderList::new(
            shown,
            page.drag.as_ref().map(|drag| drag.id.as_str()),
            is_home,
            page.menu.as_deref(),
        )
        .apply(Element::from)
        .map(msg_map)
    })
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Applet<'a> {
    pub id: Cow<'a, str>,
    pub name: Cow<'a, str>,
    pub description: Cow<'a, str>,
    pub icon: Cow<'a, str>,
    pub path: Cow<'a, Path>,
}

impl Applet<'_> {
    #[must_use]
    pub fn matches(&self, query: &str) -> bool {
        let query = query.to_ascii_lowercase();

        [
            self.name.as_ref(),
            self.description.as_ref(),
            self.id.as_ref(),
        ]
        .iter()
        .any(|field| field.to_ascii_lowercase().contains(&query))
    }
}

impl<'a> TryFrom<Cow<'a, Path>> for Applet<'static> {
    type Error = anyhow::Error;

    fn try_from(path: Cow<'a, Path>) -> Result<Self, Self::Error> {
        let content = std::fs::read_to_string(path.as_ref())?;
        let languages = freedesktop_desktop_entry::get_languages_from_env();
        let entry = DesktopEntry::from_str(path.as_ref(), &content, Some(&languages))?;
        if entry.desktop_entry("X-CosmicApplet").is_none() {
            anyhow::bail!("Not an applet");
        }

        Ok(Self {
            id: Cow::from(entry.id().to_string()),
            name: Cow::from(entry.name(&languages).unwrap_or_default().to_string()),
            description: Cow::from(entry.comment(&languages).unwrap_or_default().to_string()),
            icon: Cow::from(entry.icon().unwrap_or_default().to_string()),
            path: Cow::from(path.into_owned()),
        })
    }
}

impl Applet<'static> {
    fn borrowed(&self) -> Applet<'_> {
        Applet {
            id: Cow::from(self.id.as_ref()),
            name: Cow::from(self.name.as_ref()),
            description: Cow::from(self.description.as_ref()),
            icon: Cow::from(self.icon.as_ref()),
            path: Cow::from(self.path.as_ref()),
        }
    }
}

/// A list of the applets of all three segments, which can be reordered by dragging.
// TODO A11y / keyboard support
pub struct AppletReorderList<'a> {
    shown: [Vec<Applet<'a>>; 3],
    /// The applet that is dragged. It is also in the lists.
    dragged: Option<&'a str>,
    is_home: bool,
    inner: Element<'a, Message>,
}

/// Where the parts of the list are.
struct Places {
    /// The lists without their titles.
    lists: [Rectangle; 3],
    rows: [Vec<Rectangle>; 3],
}

impl<'a> AppletReorderList<'a> {
    #[must_use]
    pub fn new(
        shown: [Vec<Applet<'a>>; 3],
        dragged: Option<&'a str>,
        is_home: bool,
        menu: Option<&str>,
    ) -> Self {
        let cosmic::cosmic_theme::Spacing {
            space_xxs,
            space_xs,
            ..
        } = theme::spacing();

        let titles = [
            fl!("start-segment"),
            fl!("center-segment"),
            fl!("end-segment"),
        ];
        let segments = titles.into_iter().enumerate().map(|(segment, title)| {
            let rows = shown[segment].iter().enumerate().map(|(index, applet)| {
                if dragged == Some(applet.id.as_ref()) {
                    return row_container(Row::new().into(), true);
                }
                let menu =
                    (menu == Some(applet.id.as_ref())).then(|| applet_menu(&shown, segment, index));

                row_container(applet_row(applet, Some(menu)), false)
            });
            let list = if shown[segment].is_empty() {
                place_here()
            } else {
                Column::with_children(rows).spacing(space_xxs).into()
            };

            column::with_children([text::body(title).into(), list])
                .spacing(space_xxs)
                .into()
        });

        Self {
            inner: Column::with_children(segments).spacing(space_xs).into(),
            shown,
            dragged,
            is_home,
        }
    }

    fn places(&self, layout: layout::Layout<'_>) -> Option<Places> {
        let mut places = Places {
            lists: [Rectangle::default(); 3],
            rows: Default::default(),
        };
        for (index, segment) in layout.children().next()?.children().enumerate().take(3) {
            let list = segment.children().nth(1)?;
            places.lists[index] = list.bounds();
            if !self.shown[index].is_empty() {
                places.rows[index] = list.children().map(|row| row.bounds()).collect();
            }
        }
        Some(places)
    }

    /// Returns the applet at a position, and the bounds of its row.
    fn applet_at(&self, places: &Places, position: Point) -> Option<(&Applet<'a>, Rectangle)> {
        self.shown
            .iter()
            .flatten()
            .zip(places.rows.iter().flatten().copied())
            .find(|(_, row)| row.contains(position))
    }

    /// Returns the place for the dragged applet at a position.
    fn slot_at(&self, places: &Places, position: Point) -> Slot {
        // The title of a segment belongs to it.
        let gap = f32::from(theme::spacing().space_xxs) / 2.0;
        let segment = places.lists[..2]
            .iter()
            .position(|list| position.y < list.y + list.height + gap)
            .unwrap_or(2);
        let before = self.shown[segment]
            .iter()
            .zip(&places.rows[segment])
            .filter(|(applet, _)| self.dragged != Some(applet.id.as_ref()))
            .find(|(_, row)| position.y < row.center_y())
            .map(|(applet, _)| applet.id.to_string());

        Slot { segment, before }
    }

    /// Returns the place where the dragged applet is shown.
    fn current_slot(&self) -> Option<Slot> {
        let dragged = self.dragged?;
        self.shown.iter().enumerate().find_map(|(segment, list)| {
            let index = list.iter().position(|applet| applet.id == dragged)?;
            Some(slot_before(segment, list.get(index + 1)))
        })
    }

    /// Follows the drag to a position in the window. Returns whether it is over the lists.
    fn drag_to(
        &self,
        layout: layout::Layout<'_>,
        position: Point,
        shell: &mut Shell<'_, Message>,
    ) -> bool {
        let Some(places) = self
            .places(layout)
            .filter(|_| drop_area(layout.bounds()).contains(position))
        else {
            if !self.is_home {
                shell.publish(Message::PutBack);
            }
            return false;
        };
        let slot = self.slot_at(&places, position);
        if self.dragged.is_some() && self.current_slot().as_ref() != Some(&slot) {
            shell.publish(Message::Place(slot));
        }
        true
    }

    /// Starts to drag the applet at a position.
    fn lift(
        &self,
        layout: layout::Layout<'_>,
        start: Point,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
    ) -> Gesture {
        let Some(places) = self.places(layout) else {
            return Gesture::None;
        };
        let Some((applet, row)) = self.applet_at(&places, start) else {
            return Gesture::None;
        };

        iced::core::clipboard::start_dnd::<cosmic::Theme, cosmic::Renderer>(
            clipboard,
            false,
            Some(iced::core::clipboard::DndSource::Widget(REORDER_ID.clone())),
            Some(IconSurface::new(
                dnd_icon(applet, row.size()),
                tree::State::None,
                // The row stays where it was below the finger.
                Vector::new(row.x - start.x, row.y - start.y),
            )),
            Box::new(AppletString(applet.path.to_path_buf())),
            DndAction::Move,
        );
        shell.publish(Message::Lift(applet.id.to_string()));

        Gesture::Dragging(Dragging::default())
    }

    /// Returns the drag id of the destination.
    ///
    /// # Panics
    /// Panics if the destination has been assigned a Set id, which is invalid.
    #[must_use]
    pub fn get_drag_id(&self) -> u128 {
        match &REORDER_ID.0 {
            Internal::Unique(id) | Internal::Custom(id, _) => *id as u128,
            Internal::Set(_) => panic!("Invalid Id assigned to dnd destination."),
        }
    }
}

/// Where an applet can be dropped. Just below the last row is meant as the last place.
fn drop_area(lists: Rectangle) -> Rectangle {
    Rectangle {
        height: lists.height + ROW_HEIGHT,
        ..lists
    }
}

fn slot_before(segment: usize, next: Option<&Applet<'_>>) -> Slot {
    Slot {
        segment,
        before: next.map(|applet| applet.id.to_string()),
    }
}

/// Returns the places one step up and one step down from an applet.
fn steps(shown: &[Vec<Applet<'_>>; 3], segment: usize, index: usize) -> [Option<Slot>; 2] {
    let list = &shown[segment];
    let up = if index > 0 {
        Some(slot_before(segment, list.get(index - 1)))
    } else {
        segment.checked_sub(1).map(|above| slot_before(above, None))
    };
    let down = if index + 1 < list.len() {
        Some(slot_before(segment, list.get(index + 2)))
    } else {
        shown
            .get(segment + 1)
            .map(|below| slot_before(segment + 1, below.first()))
    };
    [up, down]
}

fn applet_menu(
    shown: &[Vec<Applet<'_>>; 3],
    segment: usize,
    index: usize,
) -> Element<'static, Message> {
    let id = shown[segment][index].id.to_string();
    let item = |label: String, slot: Option<Slot>| {
        text::body(label)
            .align_y(Alignment::Center)
            .height(Length::Fill)
            .apply(button::custom)
            .height(Length::Fixed(cosmic::config::touch_size(36.0, 48.0)))
            .padding([0, theme::spacing().space_xs])
            .width(Length::Fill)
            .class(theme::Button::MenuItem)
            .on_press_maybe(slot.map(|slot| Message::Move(id.clone(), slot)))
            .apply(Element::from)
    };
    let [up, down] = steps(shown, segment, index);
    let to_segment = [
        fl!("move-to-start-segment"),
        fl!("move-to-center-segment"),
        fl!("move-to-end-segment"),
    ]
    .into_iter()
    .enumerate()
    .filter(|(other, _)| *other != segment)
    .map(|(other, label)| item(label, Some(slot_before(other, None))));

    column::with_capacity(5)
        .push(item(fl!("keyboard-sources", "move-up"), up))
        .push(item(fl!("keyboard-sources", "move-down"), down))
        .push(container(divider::horizontal::default()).padding(8))
        .extend(to_segment)
        .width(Length::Fixed(240.0))
        .apply(container)
        .padding(theme::spacing().space_xxs)
        .class(theme::Container::Dropdown)
        .into()
}

/// The content of a row. `menu` is `None` for a row without buttons, and holds the
/// open menu of a row that has it open.
fn applet_row<'a, M: Clone + 'static + From<RowMessage>>(
    applet: &Applet<'a>,
    menu: Option<Option<Element<'static, M>>>,
) -> Element<'a, M> {
    let cosmic::cosmic_theme::Spacing {
        space_xxxs,
        space_xs,
        ..
    } = theme::spacing();
    let one_line = Ellipsize::End(EllipsizeHeightLimit::Lines(1));

    let buttons = menu.map(|menu| {
        let is_open = menu.is_some();
        let id = applet.id.to_string();
        let more = button::icon(icon::from_name("view-more-symbolic"))
            .extra_small()
            .on_press(RowMessage::Menu((!is_open).then(|| id.clone())).into());
        let more = match menu {
            Some(menu) => popover(more)
                .position(popover::Position::Bottom)
                .popup(menu)
                .on_close(RowMessage::Menu(None).into())
                .into(),
            None => Element::from(more),
        };
        let remove = button::icon(icon::from_name("edit-delete-symbolic"))
            .extra_small()
            .on_press(RowMessage::Remove(id).into());

        row::with_children([more, remove.into()])
            .spacing(space_xs)
            .align_y(Alignment::Center)
    });

    row::with_capacity(4)
        .push(
            icon::from_name("grip-lines-symbolic")
                .symbolic(true)
                .size(16),
        )
        .push(icon::from_name(applet.icon.to_string()).size(32))
        .push(
            column::with_capacity(2)
                .spacing(space_xxxs)
                .width(Length::Fill)
                .push(text::body(applet.name.clone()).ellipsize(one_line))
                .push_maybe(
                    (!applet.description.is_empty())
                        .then(|| text::caption(applet.description.clone()).ellipsize(one_line)),
                ),
        )
        .push_maybe(buttons)
        .spacing(space_xs)
        .align_y(Alignment::Center)
        .into()
}

/// What the buttons of a row do.
#[derive(Clone, Debug)]
enum RowMessage {
    Menu(Option<String>),
    Remove(String),
}

impl From<RowMessage> for Message {
    fn from(message: RowMessage) -> Self {
        match message {
            RowMessage::Menu(menu) => Message::Menu(menu),
            RowMessage::Remove(id) => Message::Remove(id),
        }
    }
}

/// The row below the finger has no buttons.
impl From<RowMessage> for () {
    fn from(_: RowMessage) -> Self {}
}

/// The background of a row, or an empty frame where the dragged applet will be.
fn row_container<'a, M: 'static>(content: Element<'a, M>, is_place: bool) -> Element<'a, M> {
    container(content)
        .padding([0.0, ROW_PADDING])
        .width(Length::Fill)
        .height(Length::Fixed(ROW_HEIGHT))
        .align_y(Alignment::Center)
        .class(theme::Container::Custom(Box::new(move |theme| {
            let mut style = container::Catalog::style(theme, &theme::Container::Primary);
            style.border.radius = theme.cosmic().radius_s().into();
            if is_place {
                style.border.color = theme.cosmic().accent_color().into();
                style.border.width = 2.0;
                style.background =
                    Some(Color::from(theme.cosmic().accent_color().with_alpha(0.1)).into());
            } else {
                style.background = Some(Color::from(theme.cosmic().bg_component_color()).into());
            }
            style
        })))
        .into()
}

/// The frame of a segment without applets.
fn place_here() -> Element<'static, Message> {
    container(
        text::body(fl!("place-here"))
            .class(theme::Text::Color(
                theme::active()
                    .cosmic()
                    .on_bg_component_color()
                    .with_alpha(0.75)
                    .into(),
            ))
            .width(Length::Fill)
            .height(Length::Fill)
            .center(),
    )
    .width(Length::Fill)
    .height(Length::Fixed(ROW_HEIGHT))
    .padding(8)
    .class(theme::Container::Custom(Box::new(|theme| {
        container::Style {
            border: Border {
                radius: theme.cosmic().radius_s().into(),
                color: theme.cosmic().bg_divider().with_alpha(0.5).into(),
                width: 2.0,
            },
            ..Default::default()
        }
    })))
    .into()
}

/// The row that follows the pointer or the finger.
fn dnd_icon(applet: &Applet<'_>, size: Size) -> Element<'static, ()> {
    let applet = Applet {
        id: Cow::from(applet.id.to_string()),
        name: Cow::from(applet.name.to_string()),
        description: Cow::from(applet.description.to_string()),
        icon: Cow::from(applet.icon.to_string()),
        path: Cow::from(applet.path.to_path_buf()),
    };
    container(applet_row(&applet, None))
        .padding([0.0, ROW_PADDING])
        .width(Length::Fixed(size.width))
        .height(Length::Fixed(size.height))
        .align_y(Alignment::Center)
        .class(theme::Container::Custom(Box::new(|theme| {
            let mut style = container::Catalog::style(theme, &theme::Container::Primary);
            style.background = Some(Color::from(theme.cosmic().bg_component_color()).into());
            style.border.radius = theme.cosmic().radius_s().into();
            style.border.color = theme.cosmic().accent_color().into();
            style.border.width = 1.0;
            style
        })))
        .into()
}

impl Widget<Message, cosmic::Theme, cosmic::Renderer> for AppletReorderList<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Gesture>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Gesture::None)
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.inner)]
    }

    fn diff(&mut self, tree: &mut Tree) {
        tree.diff_children(&mut [&mut self.inner]);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &cosmic::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let inner_layout =
            self.inner
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, limits);
        layout::Node::with_children(inner_layout.size(), vec![inner_layout])
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: layout::Layout<'_>,
        renderer: &cosmic::Renderer,
        operation: &mut dyn Operation<()>,
    ) {
        operation.container(Some(&*REORDER_ID), layout.bounds());

        self.inner.as_widget_mut().operate(
            &mut tree.children[0],
            layout.children().next().unwrap(),
            renderer,
            operation,
        );
    }

    #[allow(clippy::too_many_lines)]
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &event::Event,
        layout: layout::Layout<'_>,
        cursor_position: mouse::Cursor,
        renderer: &cosmic::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        self.inner.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout.children().next().unwrap(),
            cursor_position,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if shell.is_event_captured() {
            return;
        }

        let gesture = tree.state.downcast_mut::<Gesture>();
        let now = match event {
            event::Event::Window(window::Event::RedrawRequested(now)) => *now,
            _ => Instant::now(),
        };
        let is_press = matches!(
            event,
            event::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                | event::Event::Touch(touch::Event::FingerPressed { .. })
        );
        if is_press && self.dragged.is_none() && matches!(gesture, Gesture::Dragging(_)) {
            // The end of the last drag was never reported.
            *gesture = Gesture::None;
        }

        *gesture = match mem::take(gesture) {
            Gesture::None => {
                let row = cursor_position
                    .position()
                    .filter(|_| is_press)
                    .and_then(|p| {
                        let (_, row) = self.applet_at(&self.places(layout)?, p)?;
                        Some((p, row))
                    });
                match (event, row) {
                    (
                        event::Event::Touch(touch::Event::FingerPressed { id, .. }),
                        Some((position, row)),
                    ) => {
                        let is_handle = position.x < row.x + HANDLE_WIDTH;
                        let hold = touch::Hold::new(*id, position, is_handle, now);
                        shell.capture_event();
                        shell.request_redraw_at(hold.deadline());
                        Gesture::Held(hold)
                    }
                    (_, Some((position, _))) => {
                        shell.capture_event();
                        Gesture::Pressed(position)
                    }
                    _ => Gesture::None,
                }
            }
            Gesture::Pressed(start) => match event {
                event::Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                    let position = cursor_position.position().unwrap_or(start);
                    let (x, y) = (position.x - start.x, position.y - start.y);

                    if x * x + y * y > DRAG_START_DISTANCE_SQUARED {
                        shell.capture_event();
                        self.lift(layout, start, clipboard, shell)
                    } else {
                        Gesture::Pressed(start)
                    }
                }
                event::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                    shell.capture_event();
                    Gesture::None
                }
                _ => Gesture::Pressed(start),
            },
            Gesture::Held(hold) => {
                // In the coordinates of the list, like the start.
                let local = match (event, cursor_position.position()) {
                    (event::Event::Touch(touch::Event::FingerMoved { id, .. }), Some(position)) => {
                        Some(touch::Event::FingerMoved { id: *id, position })
                    }
                    (event::Event::Touch(event), _) => Some(*event),
                    _ => None,
                };
                match hold.follow(local.as_ref(), now) {
                    touch::Held::Waiting => {
                        shell.request_redraw_at(hold.deadline());
                        Gesture::Held(hold)
                    }
                    touch::Held::PickedUp => {
                        shell.capture_event();
                        self.lift(layout, hold.start(), clipboard, shell)
                    }
                    touch::Held::LetGo => Gesture::None,
                }
            }
            Gesture::Dragging(mut dragging) => match event {
                event::Event::Dnd(DndEvent::Source(SourceEvent::Finished)) => {
                    shell.publish(Message::Drop);
                    Gesture::None
                }
                event::Event::Dnd(DndEvent::Source(SourceEvent::Cancelled)) => {
                    // A very quick drop may come before the offer was answered.
                    shell.publish(if dragging.is_dropped {
                        Message::Drop
                    } else {
                        Message::Cancel
                    });
                    Gesture::None
                }
                event::Event::Dnd(DndEvent::Offer(_, offer)) => {
                    match offer {
                        OfferEvent::Enter { x, y, .. } | OfferEvent::Motion { x, y }
                            if !dragging.is_dropped =>
                        {
                            let position = Point::new(*x as f32, *y as f32);
                            dragging.is_offered = true;
                            dragging.is_over = self.drag_to(layout, position, shell);
                        }
                        // Leaving follows a drop as well.
                        OfferEvent::Leave if !dragging.is_dropped => {
                            dragging.is_over = false;
                            if !self.is_home {
                                shell.publish(Message::PutBack);
                            }
                        }
                        OfferEvent::Drop => {
                            dragging.is_dropped = dragging.is_over;
                            dragging.end_by(now + DROP_TIMEOUT, shell);
                        }
                        OfferEvent::Data { .. } => shell.publish(Message::Drop),
                        _ => {}
                    }
                    Gesture::Dragging(dragging)
                }
                // The list must not scroll with this finger.
                event::Event::Touch(touch::Event::FingerMoved { .. }) => {
                    shell.capture_event();
                    Gesture::Dragging(dragging)
                }
                event::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
                | event::Event::Touch(
                    touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. },
                ) => {
                    if dragging.is_offered {
                        dragging.end_by(now + DROP_TIMEOUT, shell);
                        Gesture::Dragging(dragging)
                    } else {
                        // It never moved, or the compositor refused the drag.
                        shell.publish(Message::Cancel);
                        Gesture::None
                    }
                }
                event::Event::Window(window::Event::RedrawRequested(_)) => match dragging.end {
                    Some(end) if end <= now => {
                        shell.publish(Message::Drop);
                        Gesture::None
                    }
                    Some(end) => {
                        shell.request_redraw_at(end);
                        Gesture::Dragging(dragging)
                    }
                    None => Gesture::Dragging(dragging),
                },
                _ => Gesture::Dragging(dragging),
            },
        };
    }

    fn draw(
        &self,
        state: &Tree,
        renderer: &mut cosmic::Renderer,
        theme: &cosmic::Theme,
        style: &renderer::Style,
        layout: layout::Layout<'_>,
        cursor_position: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.inner.as_widget().draw(
            &state.children[0],
            renderer,
            theme,
            style,
            layout.children().next().unwrap(),
            cursor_position,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: layout::Layout<'b>,
        renderer: &cosmic::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, cosmic::Theme, cosmic::Renderer>> {
        self.inner.as_widget_mut().overlay(
            &mut tree.children[0],
            layout.children().next().unwrap(),
            renderer,
            viewport,
            translation,
        )
    }

    fn mouse_interaction(
        &self,
        state: &Tree,
        layout: layout::Layout<'_>,
        cursor_position: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &cosmic::Renderer,
    ) -> mouse::Interaction {
        match self.inner.as_widget().mouse_interaction(
            &state.children[0],
            layout.children().next().unwrap(),
            cursor_position,
            viewport,
            renderer,
        ) {
            mouse::Interaction::Idle => {
                if matches!(state.state.downcast_ref::<Gesture>(), Gesture::Dragging(_)) {
                    mouse::Interaction::Grabbing
                } else if cursor_position.position().is_some_and(|position| {
                    self.places(layout)
                        .is_some_and(|places| self.applet_at(&places, position).is_some())
                }) {
                    mouse::Interaction::Grab
                } else {
                    mouse::Interaction::default()
                }
            }
            interaction => interaction,
        }
    }

    fn id(&self) -> Option<Id> {
        Some(REORDER_ID.clone())
    }

    fn drag_destinations(
        &self,
        _state: &Tree,
        layout: layout::Layout<'_>,
        _renderer: &cosmic::Renderer,
        dnd_rectangles: &mut cosmic::iced::core::clipboard::DndDestinationRectangles,
    ) {
        let Rectangle {
            x,
            y,
            width,
            height,
        } = drop_area(layout.bounds());
        dnd_rectangles.push(DndDestinationRectangle {
            id: self.get_drag_id(),
            rectangle: cosmic::iced::clipboard::dnd::Rectangle {
                x: x as f64,
                y: y as f64,
                width: width as f64,
                height: height as f64,
            },
            mime_types: vec![Cow::Owned(MIME_TYPE.to_string())],
            actions: DndAction::Move,
            preferred: DndAction::Move,
        });
    }
}

impl AsMimeTypes for AppletString {
    fn available(&self) -> Cow<'static, [String]> {
        Cow::Owned(vec![MIME_TYPE.to_string()])
    }

    fn as_bytes(&self, mime_type: &str) -> Option<Cow<'static, [u8]>> {
        if mime_type == MIME_TYPE {
            Some(Cow::Owned(
                url::Url::from_file_path(self.0.clone())
                    .ok()?
                    .to_string()
                    .as_bytes()
                    .to_vec(),
            ))
        } else {
            None
        }
    }
}
/// A string which can be sent to the clipboard or drag-and-dropped.
#[derive(Debug, Clone)]
pub struct AppletString(PathBuf);

/// What the pointer or a finger does with the list.
#[derive(Debug, Default, Clone)]
enum Gesture {
    #[default]
    None,
    /// The mouse button is down since this position.
    Pressed(Point),
    /// A finger is down.
    Held(touch::Hold),
    Dragging(Dragging),
}

/// An applet is dragged. The compositor has the pointer or the finger until the drop.
#[derive(Debug, Default, Clone)]
struct Dragging {
    /// The compositor accepted the drag and reports its position.
    is_offered: bool,
    is_over: bool,
    /// It was dropped on the lists.
    is_dropped: bool,
    /// The drag is over by then, even if nobody says so.
    end: Option<Instant>,
}

impl Dragging {
    fn end_by(&mut self, end: Instant, shell: &mut Shell<'_, Message>) {
        self.end.get_or_insert(end);
        shell.request_redraw_at(end);
    }
}

impl<'a> From<AppletReorderList<'a>> for Element<'a, Message> {
    fn from(applet_reorder_list: AppletReorderList<'a>) -> Self {
        Element::new(applet_reorder_list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The panel of the tablet, with an applet that is not installed.
    fn page() -> Page {
        let config = CosmicPanelConfig {
            plugins_wings: Some((
                ids(&["Time"]),
                ids(&["Call", "Shade", "Missing", "Tray", "Network", "Battery"]),
            )),
            plugins_center: None,
            ..CosmicPanelConfig::default()
        };
        Page {
            entity: page::Entity::null(),
            available_entries: Some(
                ["Time", "Call", "Shade", "Tray", "Network", "Battery"]
                    .into_iter()
                    .map(|id| Applet {
                        id: Cow::from(id),
                        ..Applet::default()
                    })
                    .collect(),
            ),
            config_helper: None,
            current_config: Some(config),
            drag: None,
            menu: None,
            search: String::new(),
            context: None,
        }
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(ToString::to_string).collect()
    }

    fn segments(page: &Page) -> Segments {
        Segments::of(page.current_config.as_ref().unwrap())
    }

    fn sorted(page: &Page) -> Vec<String> {
        let mut all = segments(page).0.concat();
        all.sort();
        all
    }

    fn send(page: &mut Page, message: Message) {
        drop(page.update(message));
    }

    fn slot(segment: usize, before: Option<&str>) -> Slot {
        Slot {
            segment,
            before: before.map(ToString::to_string),
        }
    }

    #[test]
    fn a_drop_moves_and_a_cancel_puts_back() {
        let mut page = page();
        let home = segments(&page);

        send(&mut page, Message::Lift("Network".into()));
        send(&mut page, Message::Place(slot(1, None)));
        assert_eq!(segments(&page).0[1], ids(&["Network"]));
        send(&mut page, Message::Cancel);
        assert_eq!(segments(&page), home);

        send(&mut page, Message::Lift("Network".into()));
        send(&mut page, Message::Place(slot(2, Some("Call"))));
        send(&mut page, Message::Drop);
        // What a late message says no longer counts.
        send(&mut page, Message::Place(slot(0, None)));
        send(&mut page, Message::Cancel);
        assert_eq!(
            segments(&page).0[2],
            ids(&["Network", "Call", "Shade", "Missing", "Tray", "Battery"])
        );
    }

    #[test]
    fn fifty_random_drags_lose_nothing() {
        let mut page = page();
        let before = sorted(&page);
        let mut seed = 7_u32;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as usize % n
        };

        for _ in 0..50 {
            let applet = before[random(before.len())].clone();
            send(&mut page, Message::Lift(applet));
            for _ in 0..random(12) {
                let next = random(before.len() + 1);
                let slot = slot(random(3), before.get(next).map(String::as_str));
                let message = match random(8) {
                    0 => Message::PutBack,
                    1 => Message::PanelConfig(Box::new(page.current_config.clone().unwrap())),
                    _ => Message::Place(slot),
                };
                send(&mut page, message);
                assert_eq!(sorted(&page), before);
            }
            match random(4) {
                0 => send(&mut page, Message::Cancel),
                // The end of the drag was not reported at all.
                1 => {}
                _ => send(&mut page, Message::Drop),
            }
            assert_eq!(sorted(&page), before);
        }
    }

    #[test]
    fn steps_lead_through_all_segments_and_back() {
        let mut page = page();
        let before = sorted(&page);
        let mut step = |down: usize| {
            let shown = segments(&page).0.map(|list| {
                list.into_iter()
                    .filter(|id| id != "Missing")
                    .map(|id| Applet {
                        id: Cow::from(id),
                        ..Applet::default()
                    })
                    .collect::<Vec<_>>()
            });
            let (segment, index) = shown
                .iter()
                .enumerate()
                .find_map(|(i, list)| Some((i, list.iter().position(|a| a.id == "Time")?)))
                .unwrap();
            let Some(slot) = steps(&shown, segment, index)[down].clone() else {
                return false;
            };
            send(&mut page, Message::Move("Time".into(), slot));
            assert_eq!(sorted(&page), before);
            true
        };

        assert!(!step(0));
        let mut count = 0;
        while step(1) {
            count += 1;
        }
        // The center, before the first of the end, and past the other five.
        assert_eq!(count, 7);
        for _ in 0..count {
            assert!(step(0));
        }
        assert!(!step(0));
        assert_eq!(segments(&page).0[0], ids(&["Time"]));
    }
}
