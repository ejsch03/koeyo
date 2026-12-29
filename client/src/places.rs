//! The channels on the left, as the server arranged them: the music channel, those without a
//! category, then each category with its own.

use crate::{PlaceRow, log::Log, rooms::Rooms};
use koeyo_common::proto::{
    Category, CategoryId, Channel, ChannelId, ChannelKind, MessageId, ToServer,
};
use koeyo_common::time::{Duration, Instant};
use slint::{Model, ModelRc, VecModel};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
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
}

/// What an admin drags: its kind, as rows have it, and its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dragged {
    pub kind: i32,
    pub id: i64,
}

/// What happens if what's dragged is let go there: what the server is told, and where that
/// shows: above the row at that index, or below it.
#[derive(Clone, Debug, PartialEq)]
pub struct Aim {
    pub order: ToServer,
    pub line: (usize, bool),
}

/// Messages that name the user, by channel, until they look at that.
pub type Calls = HashMap<ChannelId, HashSet<MessageId>>;

type Groups = Vec<(Option<CategoryId>, Vec<ChannelId>)>;

/// What else shows beside the channels.
pub struct Around<'a> {
    pub rooms: &'a Rooms,
    pub logs: &'a HashMap<ChannelId, Log>,
    pub calls: &'a Calls,
    pub current: Option<ChannelId>,
    /// Since when each voice channel has had people in it.
    pub active: &'a HashMap<ChannelId, Instant>,
    /// Those that the user doesn't care for.
    pub muted: &'a HashSet<ChannelId>,
    pub now: Instant,
}

impl Layout {
    pub fn rows(&self) -> ModelRc<PlaceRow> {
        ModelRc::from(self.rows.clone())
    }

    /// The server arranged them anew.
    pub fn set(&mut self, categories: Vec<Category>, channels: Vec<Channel>) {
        self.collapsed
            .retain(|id| categories.iter().any(|c| c.id == *id));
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

    /// Brings the rows up to date, and touches only those that change. Returns how many messages
    /// name the user, in all of them.
    pub fn show(&self, around: &Around) -> usize {
        let mut rows = Vec::new();
        // (Whether there's something new in a channel that the user doesn't care for doesn't show.)
        let unread = |id: ChannelId| {
            !around.muted.contains(&id) && around.logs.get(&id).is_some_and(|log| log.unread)
        };
        let calls = |id: ChannelId| match around.muted.contains(&id) {
            true => 0,
            false => around.calls.get(&id).map_or(0, HashSet::len),
        };
        let channel_row = |channel: &Channel| {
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
                unread: unread(channel.id),
                calls: calls(channel.id) as i32,
                muted: around.muted.contains(&channel.id),
                here: voice && around.rooms.here() == Some(channel.id),
                active: active
                    .filter(|_| voice && around.rooms.has_people(channel.id))
                    .map_or_else(String::new, |since| {
                        clock(around.now.saturating_duration_since(*since))
                    })
                    .into(),
                collapsed: false,
                members: match voice {
                    true => around.rooms.rows(channel.id),
                    false => ModelRc::default(),
                },
            }
        };
        if let Some(music) = self.music() {
            rows.push(channel_row(music));
        }
        for (category, channels) in self.groups() {
            if let Some(category) = category {
                let collapsed = self.collapsed.contains(&category.id);
                rows.push(PlaceRow {
                    kind: CATEGORY,
                    id: category.id.0 as i32,
                    name: category.name.to_uppercase().into(),
                    collapsed,
                    ..Default::default()
                });
                if collapsed {
                    // What's going on still shows.
                    let busy = channels.into_iter().filter(|c| {
                        around.current == Some(c.id)
                            || around.rooms.has_people(c.id)
                            || unread(c.id)
                            || calls(c.id) > 0
                    });
                    rows.extend(busy.map(channel_row));
                    continue;
                }
            }
            rows.extend(channels.into_iter().map(channel_row));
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
        self.channels.iter().map(|channel| calls(channel.id)).sum()
    }

    /// Whether there are new messages in other channels than the one that shows, as `Places.news`
    /// has it.
    pub fn news(&self, around: &Around) -> i32 {
        let others = self.channels.iter().map(|channel| channel.id);
        let others = others.filter(|id| Some(*id) != around.current && !around.muted.contains(id));
        let new = others.map(|id| {
            let calls = around.calls.get(&id).is_some_and(|calls| !calls.is_empty());
            let unread = around.logs.get(&id).is_some_and(|log| log.unread);
            if calls { 2 } else { i32::from(unread) }
        });
        new.max().unwrap_or(0)
    }

    /// The channels' ids, by category.
    fn id_groups(&self) -> Groups {
        let ids = |(category, channels): (Option<&Category>, Vec<&Channel>)| {
            (
                category.map(|c| c.id),
                channels.iter().map(|c| c.id).collect(),
            )
        };
        self.groups().into_iter().map(ids).collect()
    }

    /// What happens if what's dragged is let go over the row at that index: in its upper half or
    /// not. `None` if nothing changes.
    pub fn aim(&self, dragged: Dragged, index: usize, upper: bool) -> Option<Aim> {
        let rows: Vec<PlaceRow> = self.rows.iter().collect();
        let row = rows.get(index)?;
        let row_category = || CategoryId(row.id.into());
        match dragged.kind {
            TEXT | VOICE => {
                let id = ChannelId(dragged.id);
                let mut groups = self.id_groups();
                // Into which group, at which place, and where that shows.
                let (group, at, line) = match row.kind {
                    // First of those without a category, right below it.
                    MUSIC => (0, 0, (index, true)),
                    CATEGORY => {
                        let group = groups
                            .iter()
                            .position(|(c, _)| *c == Some(row_category()))?;
                        match upper {
                            // Last of those above the heading.
                            true => (group - 1, groups[group - 1].1.len(), (index, false)),
                            false => (group, 0, (index, true)),
                        }
                    }
                    _ => {
                        let target = ChannelId(row.id.into());
                        let group = groups.iter().position(|(_, ids)| ids.contains(&target))?;
                        let at = groups[group].1.iter().position(|c| *c == target)?;
                        (group, at + usize::from(!upper), (index, !upper))
                    }
                };
                let from = groups.iter().position(|(_, ids)| ids.contains(&id))?;
                let was = groups[from].1.iter().position(|c| *c == id)?;
                // (Those after it move up once it's out.)
                let at = if from == group && was < at {
                    at - 1
                } else {
                    at
                };
                groups[from].1.remove(was);
                groups[group].1.insert(at, id);
                let order = flatten(groups);
                (order != flatten(self.id_groups())).then_some(Aim {
                    order: ToServer::ArrangeChannels(order),
                    line,
                })
            }
            CATEGORY => {
                let id = CategoryId(dragged.id);
                let before: Vec<CategoryId> = self.categories.iter().map(|c| c.id).collect();
                // The category of the row, if any.
                let of = match row.kind {
                    CATEGORY => Some(row_category()),
                    MUSIC => None,
                    _ => self.channel(ChannelId(row.id.into()))?.category,
                };
                // Before which category it goes: none, to be last.
                let next = match of {
                    None => before.first().copied(),
                    Some(of) if row.kind == CATEGORY && upper => Some(of),
                    Some(of) => before
                        .get(before.iter().position(|c| *c == of)? + 1)
                        .copied(),
                };
                if next == Some(id) {
                    return None;
                }
                let heading = |category: CategoryId| {
                    rows.iter()
                        .position(|r| r.kind == CATEGORY && CategoryId(r.id.into()) == category)
                };
                let line = match next {
                    Some(next) => (heading(next)?, false),
                    None => (rows.len() - 1, true),
                };
                let mut order = before.clone();
                order.retain(|c| *c != id);
                let at = next
                    .and_then(|next| order.iter().position(|c| *c == next))
                    .unwrap_or(order.len());
                order.insert(at, id);
                (order != before).then_some(Aim {
                    order: ToServer::ArrangeCategories(order),
                    line,
                })
            }
            _ => None,
        }
    }
}

fn flatten(groups: Groups) -> Vec<(ChannelId, Option<CategoryId>)> {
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
    plain(a) == plain(b)
        && (a.members.row_count() > 0) == (b.members.row_count() > 0)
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
                Category {
                    id: CategoryId(10),
                    name: "Text".into(),
                },
                Category {
                    id: CategoryId(11),
                    name: "Voice".into(),
                },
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
        let rooms = Rooms::new(
            SessionId(1),
            Vec::new(),
            Rc::new(RefCell::new(Pictures::new(None))),
        );
        let (logs, active) = (HashMap::new(), HashMap::new());
        layout.show(&Around {
            rooms: &rooms,
            logs: &logs,
            calls: &Calls::new(),
            current: Some(ChannelId(2)),
            active: &active,
            muted: &HashSet::new(),
            now: Instant::now(),
        });
        layout.rows.iter().map(|row| (row.kind, row.id)).collect()
    }

    #[test]
    fn channels_show_in_their_categories() {
        let mut layout = layout();
        assert_eq!(
            shown(&layout),
            [
                (MUSIC, 9),
                (TEXT, 1),
                (CATEGORY, 10),
                (TEXT, 2),
                (TEXT, 3),
                (CATEGORY, 11),
                (VOICE, 4)
            ]
        );
        // What shows still shows when its category is collapsed.
        layout.toggle(CategoryId(10));
        assert_eq!(
            shown(&layout),
            [
                (MUSIC, 9),
                (TEXT, 1),
                (CATEGORY, 10),
                (TEXT, 2),
                (CATEGORY, 11),
                (VOICE, 4)
            ]
        );
        assert_eq!(layout.first_text(), Some(ChannelId(1)));
    }

    #[test]
    fn muted_channels_are_never_unread() {
        let mut layout = layout();
        let mut unread = Log::default();
        unread.unread = true;
        let logs = HashMap::from([(ChannelId(1), unread)]);
        let message = |id: i64| MessageId(id);
        let calls = HashMap::from([
            (ChannelId(1), HashSet::from([1, 2].map(message))),
            (ChannelId(2), HashSet::from([message(3)])),
            // (It's gone.)
            (ChannelId(99), HashSet::from([message(4)])),
        ]);
        let muted = HashSet::from([ChannelId(1), ChannelId(3)]);
        let look = |layout: &Layout, muted: &HashSet<ChannelId>| {
            let rooms = Rooms::new(
                SessionId(0),
                Vec::new(),
                Rc::new(RefCell::new(Pictures::new(None))),
            );
            let in_all = layout.show(&Around {
                rooms: &rooms,
                logs: &logs,
                calls: &calls,
                current: None,
                active: &HashMap::new(),
                muted,
                now: Instant::now(),
            });
            let rows = layout.rows.iter().filter(|row| row.kind == TEXT);
            let rows = rows.map(|row| (row.id, row.unread, row.calls, row.muted));
            (in_all, rows.collect::<Vec<_>>())
        };
        assert_eq!(
            look(&layout, &HashSet::new()),
            (
                3,
                vec![
                    (1, true, 2, false),
                    (2, false, 1, false),
                    (3, false, 0, false)
                ]
            )
        );
        assert_eq!(
            look(&layout, &muted),
            (
                1,
                vec![
                    (1, false, 0, true),
                    (2, false, 1, false),
                    (3, false, 0, true)
                ]
            )
        );
        // Nor do they show in a category that's collapsed.
        layout.set(
            vec![Category {
                id: CategoryId(10),
                name: "Text".into(),
            }],
            vec![Channel {
                id: ChannelId(1),
                name: "c1".into(),
                kind: ChannelKind::Text,
                category: Some(CategoryId(10)),
            }],
        );
        layout.toggle(CategoryId(10));
        assert_eq!(
            look(&layout, &HashSet::new()),
            (2, vec![(1, true, 2, false)])
        );
        assert_eq!(look(&layout, &muted), (0, vec![]));
    }

    #[test]
    fn dragged_channels_go_where_they_are_let_go() {
        let layout = layout();
        // Rows: music 9, 1, Text 10: 2, 3, Voice 11: 4.
        shown(&layout);
        let channel = |id| Dragged { kind: TEXT, id };
        let channels = |aim: Option<Aim>| match aim.map(|aim| (aim.order, aim.line)) {
            Some((ToServer::ArrangeChannels(order), line)) => (
                order
                    .into_iter()
                    .map(|(id, c)| (id.0, c.map(|c| c.0)))
                    .collect::<Vec<_>>(),
                line,
            ),
            other => panic!("{other:?}"),
        };
        // Below 3: after it, in Text.
        assert_eq!(
            channels(layout.aim(channel(2), 4, false)),
            (
                vec![(1, None), (3, Some(10)), (2, Some(10)), (4, Some(11))],
                (4, true)
            )
        );
        // Over Voice's heading, low: first in Voice; high: last in Text.
        assert_eq!(
            channels(layout.aim(channel(1), 5, false)),
            (
                vec![(2, Some(10)), (3, Some(10)), (1, Some(11)), (4, Some(11))],
                (5, true)
            )
        );
        assert_eq!(
            channels(layout.aim(channel(1), 5, true)),
            (
                vec![(2, Some(10)), (3, Some(10)), (1, Some(10)), (4, Some(11))],
                (5, false)
            )
        );
        // Below the music channel: first of all.
        assert_eq!(
            channels(layout.aim(Dragged { kind: VOICE, id: 4 }, 0, false)),
            (
                vec![(4, None), (1, None), (2, Some(10)), (3, Some(10))],
                (0, true)
            )
        );
        // Where it is already: nothing to do.
        assert_eq!(layout.aim(channel(2), 3, true), None);
        assert_eq!(layout.aim(channel(2), 3, false), None);
        assert_eq!(layout.aim(channel(2), 4, true), None);
    }

    #[test]
    fn dragged_categories_go_before_or_after_others() {
        let layout = layout();
        shown(&layout);
        let category = |id| Dragged { kind: CATEGORY, id };
        let categories = |aim: Option<Aim>| match aim.map(|aim| (aim.order, aim.line)) {
            Some((ToServer::ArrangeCategories(order), line)) => {
                (order.into_iter().map(|c| c.0).collect::<Vec<_>>(), line)
            }
            other => panic!("{other:?}"),
        };
        // Voice above Text, from Text's heading or anything above it.
        assert_eq!(
            categories(layout.aim(category(11), 2, true)),
            (vec![11, 10], (2, false))
        );
        assert_eq!(
            categories(layout.aim(category(11), 1, false)),
            (vec![11, 10], (2, false))
        );
        // Text after Voice: over a channel of Voice; the line is below the last row.
        assert_eq!(
            categories(layout.aim(category(10), 6, true)),
            (vec![11, 10], (6, true))
        );
        // Over its own channels, or right before the one after it: where it is.
        assert_eq!(layout.aim(category(10), 3, false), None);
        assert_eq!(layout.aim(category(10), 5, true), None);
    }

    #[test]
    fn clocks_count_up() {
        assert_eq!(clock(Duration::from_secs(5)), "0:05");
        assert_eq!(clock(Duration::from_secs(754)), "12:34");
        assert_eq!(clock(Duration::from_secs(3 * 3600 + 61)), "3:01:01");
    }
}
