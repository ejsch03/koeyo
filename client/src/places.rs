//! The channels on the left, as the server arranged them: the music channel, those without a
//! category, then each category with its own.

use crate::{CategoryChoice, PlaceRow, log::Log, rooms::Rooms};
use koeyo_common::proto::{Category, CategoryId, Channel, ChannelId, ChannelKind};
use slint::{Model, ModelRc, VecModel};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    time::{Duration, Instant},
};

/// What a row stands for, as the window has it.
pub const CATEGORY: i32 = 0;
pub const TEXT: i32 = 1;
pub const VOICE: i32 = 2;
pub const MUSIC: i32 = 3;

#[derive(Default)]
pub struct Layout {
    pub categories: Vec<Category>,
    pub channels: Vec<Channel>,
    collapsed: HashSet<CategoryId>,
    rows: Rc<VecModel<PlaceRow>>,
    choices: Rc<VecModel<CategoryChoice>>,
}

/// What else shows beside the channels.
pub struct Around<'a> {
    pub rooms: &'a Rooms,
    pub logs: &'a HashMap<ChannelId, Log>,
    pub current: Option<ChannelId>,
    /// Since when each voice channel has had people in it.
    pub active: &'a HashMap<ChannelId, Instant>,
    pub now: Instant,
}

impl Layout {
    pub fn rows(&self) -> ModelRc<PlaceRow> {
        ModelRc::from(self.rows.clone())
    }

    pub fn choices(&self) -> ModelRc<CategoryChoice> {
        ModelRc::from(self.choices.clone())
    }

    /// The server arranged them anew.
    pub fn set(&mut self, categories: Vec<Category>, channels: Vec<Channel>) {
        self.collapsed.retain(|id| categories.iter().any(|c| c.id == *id));
        let choice = |c: &Category| CategoryChoice {
            id: c.id.0 as i32,
            name: c.name.as_str().into(),
        };
        self.choices.set_vec(categories.iter().map(choice).collect::<Vec<_>>());
        (self.categories, self.channels) = (categories, channels);
    }

    pub fn channel(&self, id: ChannelId) -> Option<&Channel> {
        self.channels.iter().find(|c| c.id == id)
    }

    pub fn music(&self) -> Option<&Channel> {
        self.channels.iter().find(|c| c.kind == ChannelKind::Music)
    }

    /// The first channel to show: one for text.
    pub fn first_text(&self) -> Option<ChannelId> {
        let text = self.channels.iter().find(|c| c.kind == ChannelKind::Text);
        text.or_else(|| self.music()).map(|c| c.id)
    }

    pub fn toggle(&mut self, category: CategoryId) {
        if !self.collapsed.remove(&category) {
            self.collapsed.insert(category);
        }
    }

    /// Those in each group, in order: the music channel, those without a category, then each
    /// category's.
    fn groups(&self) -> Vec<(Option<&Category>, Vec<&Channel>)> {
        let in_group = |category: Option<CategoryId>| {
            let channels = self.channels.iter();
            channels
                .filter(move |c| c.kind != ChannelKind::Music && c.category == category)
                .collect::<Vec<_>>()
        };
        let mut groups = vec![(None, in_group(None))];
        for category in &self.categories {
            groups.push((Some(category), in_group(Some(category.id))));
        }
        groups
    }

    /// Brings the rows up to date, and touches only those that change.
    pub fn show(&self, around: &Around) {
        let mut rows = Vec::new();
        let channel_row = |channel: &Channel, at: usize, of: usize| {
            let kind = match channel.kind {
                ChannelKind::Text => TEXT,
                ChannelKind::Voice => VOICE,
                ChannelKind::Music => MUSIC,
            };
            let voice = channel.kind == ChannelKind::Voice;
            let active = around.active.get(&channel.id);
            PlaceRow {
                kind,
                id: channel.id.0 as i32,
                name: channel.name.as_str().into(),
                current: around.current == Some(channel.id),
                unread: around.logs.get(&channel.id).is_some_and(|log| log.unread),
                here: voice && around.rooms.here() == Some(channel.id),
                active: active
                    .filter(|_| voice && around.rooms.has_people(channel.id))
                    .map_or_else(String::new, |since| {
                        clock(around.now.saturating_duration_since(*since))
                    })
                    .into(),
                collapsed: false,
                first: at == 0,
                last: at + 1 == of,
                members: match voice {
                    true => around.rooms.rows(channel.id),
                    false => ModelRc::default(),
                },
            }
        };
        if let Some(music) = self.music() {
            rows.push(channel_row(music, 0, 1));
        }
        let groups = self.groups();
        let categories = groups.len() - 1;
        for (at, (category, channels)) in groups.into_iter().enumerate() {
            if let Some(category) = category {
                let collapsed = self.collapsed.contains(&category.id);
                rows.push(PlaceRow {
                    kind: CATEGORY,
                    id: category.id.0 as i32,
                    name: category.name.to_uppercase().into(),
                    collapsed,
                    first: at == 1,
                    last: at == categories,
                    ..Default::default()
                });
                if collapsed {
                    // What's going on still shows.
                    let busy = channels.iter().enumerate().filter(|(_, c)| {
                        around.current == Some(c.id)
                            || around.rooms.has_people(c.id)
                            || around.logs.get(&c.id).is_some_and(|log| log.unread)
                    });
                    let busy: Vec<_> = busy.collect();
                    let of = channels.len();
                    rows.extend(busy.into_iter().map(|(i, c)| channel_row(c, i, of)));
                    continue;
                }
            }
            let of = channels.len();
            rows.extend(channels.into_iter().enumerate().map(|(i, c)| channel_row(c, i, of)));
        }
        for (i, row) in rows.iter().enumerate() {
            match self.rows.row_data(i) {
                Some(before) if same(&before, row) => {}
                Some(_) => self.rows.set_row_data(i, row.clone()),
                None => self.rows.push(row.clone()),
            }
        }
        while self.rows.row_count() > rows.len() {
            self.rows.remove(rows.len());
        }
    }

    /// The order of the categories once one moves up or down.
    pub fn move_category(&self, id: CategoryId, by: i32) -> Option<Vec<CategoryId>> {
        let mut order: Vec<_> = self.categories.iter().map(|c| c.id).collect();
        let at = order.iter().position(|c| *c == id)?;
        let to = at.checked_add_signed(by as isize).filter(|to| *to < order.len())?;
        order.swap(at, to);
        Some(order)
    }

    /// The order of the channels once one moves up or down among those beside it.
    pub fn move_channel(&self, id: ChannelId, by: i32) -> Option<Vec<(ChannelId, Option<CategoryId>)>> {
        let mut groups: Vec<(Option<CategoryId>, Vec<ChannelId>)> = self
            .groups()
            .into_iter()
            .map(|(category, channels)| (category.map(|c| c.id), channels.iter().map(|c| c.id).collect()))
            .collect();
        let (_, group) = groups.iter_mut().find(|(_, group)| group.contains(&id))?;
        let at = group.iter().position(|c| *c == id)?;
        let to = at.checked_add_signed(by as isize).filter(|to| *to < group.len())?;
        group.swap(at, to);
        Some(flatten(groups))
    }

    /// The order of the channels once one is put last into another category, or none.
    pub fn move_to(&self, id: ChannelId, category: Option<CategoryId>) -> Option<Vec<(ChannelId, Option<CategoryId>)>> {
        let mut groups: Vec<(Option<CategoryId>, Vec<ChannelId>)> = self
            .groups()
            .into_iter()
            .map(|(category, channels)| (category.map(|c| c.id), channels.iter().map(|c| c.id).collect()))
            .collect();
        groups.iter_mut().find(|(_, group)| group.contains(&id))?.1.retain(|c| *c != id);
        groups.iter_mut().find(|(c, _)| *c == category)?.1.push(id);
        Some(flatten(groups))
    }
}

fn flatten(groups: Vec<(Option<CategoryId>, Vec<ChannelId>)>) -> Vec<(ChannelId, Option<CategoryId>)> {
    let each = |(category, group): (Option<CategoryId>, Vec<ChannelId>)| {
        group.into_iter().map(move |id| (id, category))
    };
    groups.into_iter().flat_map(each).collect()
}

/// Whether a row shows the same. (Who's in a voice channel shows through a model of its own.)
fn same(a: &PlaceRow, b: &PlaceRow) -> bool {
    let plain = |row: &PlaceRow| PlaceRow {
        members: ModelRc::default(),
        ..row.clone()
    };
    plain(a) == plain(b) && (a.members.row_count() > 0) == (b.members.row_count() > 0)
        && a.members == b.members
}

/// How long something has gone on, as a clock shows it.
pub fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match hours {
        0 => format!("{minutes}:{seconds:02}"),
        _ => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pictures::Pictures;
    use koeyo_common::proto::SessionId;
    use std::cell::RefCell;

    fn layout() -> Layout {
        let channel = |id: i64, kind, category: Option<i64>| Channel {
            id: ChannelId(id),
            name: format!("c{id}"),
            kind,
            category: category.map(CategoryId),
        };
        let mut layout = Layout::default();
        layout.set(
            vec![
                Category { id: CategoryId(10), name: "Text".into() },
                Category { id: CategoryId(11), name: "Voice".into() },
            ],
            vec![
                channel(9, ChannelKind::Music, None),
                channel(1, ChannelKind::Text, None),
                channel(2, ChannelKind::Text, Some(10)),
                channel(3, ChannelKind::Text, Some(10)),
                channel(4, ChannelKind::Voice, Some(11)),
            ],
        );
        layout
    }

    fn shown(layout: &Layout) -> Vec<(i32, i32)> {
        let rooms = Rooms::new(SessionId(1), Vec::new(), Rc::new(RefCell::new(Pictures::new(None))));
        let (logs, active) = (HashMap::new(), HashMap::new());
        layout.show(&Around {
            rooms: &rooms,
            logs: &logs,
            current: Some(ChannelId(2)),
            active: &active,
            now: Instant::now(),
        });
        layout.rows.iter().map(|row| (row.kind, row.id)).collect()
    }

    #[test]
    fn channels_show_in_their_categories() {
        let mut layout = layout();
        assert_eq!(
            shown(&layout),
            [(MUSIC, 9), (TEXT, 1), (CATEGORY, 10), (TEXT, 2), (TEXT, 3), (CATEGORY, 11), (VOICE, 4)]
        );
        // What shows still shows when its category is collapsed.
        layout.toggle(CategoryId(10));
        assert_eq!(
            shown(&layout),
            [(MUSIC, 9), (TEXT, 1), (CATEGORY, 10), (TEXT, 2), (CATEGORY, 11), (VOICE, 4)]
        );
        assert_eq!(layout.first_text(), Some(ChannelId(1)));
    }

    #[test]
    fn channels_move_among_their_own() {
        let layout = layout();
        let ids = |order: Vec<(ChannelId, Option<CategoryId>)>| {
            order.into_iter().map(|(id, c)| (id.0, c.map(|c| c.0))).collect::<Vec<_>>()
        };
        assert_eq!(
            ids(layout.move_channel(ChannelId(3), -1).unwrap()),
            [(1, None), (3, Some(10)), (2, Some(10)), (4, Some(11))]
        );
        assert_eq!(layout.move_channel(ChannelId(2), -1), None, "it's first");
        assert_eq!(layout.move_channel(ChannelId(9), 1), None, "music stays on top");
        assert_eq!(
            ids(layout.move_to(ChannelId(1), Some(CategoryId(11))).unwrap()),
            [(2, Some(10)), (3, Some(10)), (4, Some(11)), (1, Some(11))]
        );
        assert_eq!(
            layout.move_category(CategoryId(11), -1),
            Some(vec![CategoryId(11), CategoryId(10)])
        );
        assert_eq!(layout.move_category(CategoryId(11), 1), None);
    }

    #[test]
    fn clocks_count_up() {
        assert_eq!(clock(Duration::from_secs(5)), "0:05");
        assert_eq!(clock(Duration::from_secs(754)), "12:34");
        assert_eq!(clock(Duration::from_secs(3 * 3600 + 61)), "3:01:01");
    }
}
