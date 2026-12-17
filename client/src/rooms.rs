//! Who's in the voice channels, and how they show.

use crate::{
    MemberRow, RoomRow, log,
    pictures::{MEMBER, Pictures},
};
use koeyo_common::proto::*;
use slint::{Model, ModelRc, VecModel};
use std::{cell::RefCell, collections::HashSet, rc::Rc};

pub struct Rooms {
    me: SessionId,
    channels: Vec<Channel>,
    /// In the order they came.
    members: Vec<Member>,
    talking: HashSet<SessionId>,
    /// Those whom the user doesn't want to hear.
    silenced: HashSet<UserId>,
    /// Whose screen the user watches.
    watched: Option<SessionId>,
    rows: Rc<VecModel<RoomRow>>,
    /// What's in each of `rows`.
    member_rows: Vec<Rc<VecModel<MemberRow>>>,
    pictures: Rc<RefCell<Pictures>>,
}

impl Rooms {
    pub fn new(
        me: SessionId,
        channels: Vec<Channel>,
        members: Vec<Member>,
        pictures: Rc<RefCell<Pictures>>,
    ) -> Self {
        let member_rows: Vec<Rc<VecModel<_>>> = channels.iter().map(|_| Rc::default()).collect();
        let row = |(channel, members): (&Channel, &Rc<VecModel<_>>)| RoomRow {
            name: channel.name.as_str().into(),
            here: false,
            members: ModelRc::from(members.clone()),
        };
        let rows = channels.iter().zip(&member_rows).map(row).collect();
        let rooms = Self {
            me,
            channels,
            members,
            talking: HashSet::new(),
            silenced: HashSet::new(),
            watched: None,
            rows: Rc::new(rows),
            member_rows,
            pictures,
        };
        rooms.show();
        rooms
    }

    pub fn rows(&self) -> ModelRc<RoomRow> {
        self.rows.clone().into()
    }

    pub fn channel(&self, index: usize) -> Option<ChannelId> {
        Some(self.channels.get(index)?.id)
    }

    /// The user's own session.
    pub fn me(&self) -> SessionId {
        self.me
    }

    /// Someone in any of the channels.
    pub fn member(&self, who: SessionId) -> Option<&Member> {
        self.members.iter().find(|m| m.session == who)
    }

    /// The channel that the user is in.
    pub fn here(&self) -> Option<&Channel> {
        let me = self.member(self.me)?;
        self.channels.iter().find(|c| c.id == me.channel)
    }

    /// Someone entered a channel, or changed there.
    pub fn entered(&mut self, member: Member) {
        let same = |m: &&mut Member| m.session == member.session;
        match self.members.iter_mut().find(same) {
            Some(before) if before.channel == member.channel => *before = member,
            _ => {
                self.left(member.session);
                self.members.push(member);
            }
        }
        self.show();
    }

    pub fn left(&mut self, who: SessionId) {
        self.members.retain(|m| m.session != who);
        self.talking.remove(&who);
        self.show();
    }

    pub fn talks(&mut self, who: SessionId, talks: bool) {
        match talks {
            true => self.talking.insert(who),
            false => self.talking.remove(&who),
        };
        self.show();
    }

    /// The user doesn't want to hear someone, or does again.
    pub fn silence(&mut self, who: UserId, silenced: bool) {
        match silenced {
            true => self.silenced.insert(who),
            false => self.silenced.remove(&who),
        };
        self.show();
    }

    /// Someone else in the channel that the user is in.
    pub fn other(&self, who: SessionId) -> Option<&Member> {
        let here = self.here()?.id;
        self.member(who)
            .filter(|member| member.channel == here && who != self.me)
    }

    /// Someone's name or picture changed.
    pub fn changed(&mut self, user: &User) {
        let theirs = self.members.iter_mut().filter(|m| m.user.id == user.id);
        for member in theirs {
            member.user = user.clone();
        }
        self.show();
    }

    /// The user watches this one's screen, or nobody's.
    pub fn watches(&mut self, who: Option<SessionId>) {
        if self.watched != who {
            self.watched = who;
            self.show();
        }
    }

    /// Brings the rows up to date, and touches only those that change.
    pub fn show(&self) {
        let here = self.here().map(|c| c.id);
        for (i, (channel, shown)) in self.channels.iter().zip(&self.member_rows).enumerate() {
            let there = self.members.iter().filter(|m| m.channel == channel.id);
            let mut count = 0;
            for member in there {
                let row = self.row(member);
                match shown.row_data(count) {
                    Some(before) if before == row => {}
                    Some(_) => shown.set_row_data(count, row),
                    None => shown.push(row),
                }
                count += 1;
            }
            while shown.row_count() > count {
                shown.remove(count);
            }
            let row = self.rows.row_data(i).expect("there's one for each");
            let here = here == Some(channel.id);
            if row.here != here {
                self.rows.set_row_data(i, RoomRow { here, ..row });
            }
        }
    }

    fn row(&self, member: &Member) -> MemberRow {
        let (initial, color) = log::looks(&member.user);
        let picture = self.pictures.borrow_mut().image(member.user.picture, MEMBER);
        // The bot hears nothing, and needs no reminder of it.
        let bot = member.user.bot;
        MemberRow {
            session: member.session.0.into(),
            me: member.session == self.me,
            silenced: self.silenced.contains(&member.user.id),
            name: member.user.name.as_str().into(),
            initial,
            color,
            picture,
            // Those who are muted may have said something just before.
            talks: self.talking.contains(&member.session) && !member.state.muted,
            muted: member.state.muted && !bot,
            deafened: member.state.deafened && !bot,
            live: member.sharing.is_some(),
            watched: self.watched == Some(member.session),
            bot,
            playing: member.playing.as_deref().unwrap_or_default().into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(session: u16, channel: i64) -> Member {
        Member {
            session: SessionId(session),
            user: User {
                id: UserId(session.into()),
                name: format!("user {session}"),
                picture: None,
                bot: false,
            },
            channel: ChannelId(channel),
            state: VoiceState::default(),
            sharing: None,
            playing: None,
        }
    }

    /// Each channel: whether the user is there, and who is, with a star if they talk.
    fn shown(rooms: &Rooms) -> Vec<(bool, Vec<String>)> {
        let star = |m: MemberRow| format!("{}{}", m.name, if m.talks { "*" } else { "" });
        let room = |r: RoomRow| (r.here, r.members.iter().map(star).collect());
        rooms.rows().iter().map(room).collect()
    }

    #[test]
    fn people_come_go_and_talk() {
        let channel = |id, name: &str| Channel {
            id: ChannelId(id),
            name: name.into(),
            kind: ChannelKind::Voice,
        };
        let channels = vec![channel(3, "Lounge"), channel(4, "Games")];
        let pictures = Rc::new(RefCell::new(Pictures::new(None)));
        let members = vec![member(2, 3), member(3, 4)];
        let mut rooms = Rooms::new(SessionId(1), channels, members, pictures);
        assert!(rooms.here().is_none());
        rooms.entered(member(1, 3));
        rooms.talks(SessionId(2), true);
        assert_eq!(rooms.here().unwrap().name, "Lounge");
        let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            shown(&rooms),
            [
                (true, names(&["user 2*", "user 1"])),
                (false, names(&["user 3"]))
            ]
        );

        // Someone shares their screen, which the user watches.
        let sharing = Some(Sharing {
            title: "Screen".into(),
            sound: true,
        });
        rooms.entered(Member {
            sharing,
            ..member(2, 3)
        });
        rooms.watches(Some(SessionId(2)));
        let row = |rooms: &Rooms, i| {
            let members = rooms.rows().row_data(0).unwrap().members;
            let row: MemberRow = members.row_data(i).unwrap();
            (row.session, row.live, row.watched)
        };
        assert_eq!(row(&rooms, 0), (2, true, true));
        assert_eq!(row(&rooms, 1), (1, false, false));

        // The user doesn't want to hear them.
        rooms.silence(UserId(2), true);
        let members = rooms.rows().row_data(0).unwrap().members;
        let silenced: Vec<_> = members.iter().map(|m| (m.me, m.silenced)).collect();
        assert_eq!(silenced, [(false, true), (true, false)]);
        assert!(rooms.other(SessionId(2)).is_some());
        assert!(rooms.other(SessionId(1)).is_none(), "that's the user");
        assert!(rooms.other(SessionId(3)).is_none(), "they're elsewhere");

        // Moving on, they don't talk anymore.
        rooms.entered(member(2, 4));
        rooms.left(SessionId(1));
        assert_eq!(
            shown(&rooms),
            [(false, vec![]), (false, names(&["user 3", "user 2"]))]
        );
    }
}
