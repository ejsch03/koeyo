//! Who's in the voice channels, and how they show.

use crate::{
    MemberRow, log,
    pictures::{MEMBER, Pictures},
};
use koeyo_common::proto::*;
use slint::{Model, ModelRc, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

pub struct Rooms {
    me: SessionId,
    /// In the order they came.
    members: Vec<Member>,
    talking: HashSet<SessionId>,
    /// Whether the music bot plays something, in whichever channel it's in.
    plays: bool,
    /// Those whom the user doesn't want to hear.
    silenced: HashSet<UserId>,
    /// Whose screen the user watches.
    watched: Option<SessionId>,
    /// Who shows in each voice channel.
    rows: RefCell<HashMap<ChannelId, Rc<VecModel<MemberRow>>>>,
    pictures: Rc<RefCell<Pictures>>,
}

impl Rooms {
    pub fn new(me: SessionId, members: Vec<Member>, pictures: Rc<RefCell<Pictures>>) -> Self {
        Self {
            me,
            members,
            talking: HashSet::new(),
            plays: false,
            silenced: HashSet::new(),
            watched: None,
            rows: RefCell::default(),
            pictures,
        }
    }

    /// Who shows in a channel, which stays up to date.
    pub fn rows(&self, channel: ChannelId) -> ModelRc<MemberRow> {
        let mut rows = self.rows.borrow_mut();
        let made = rows.entry(channel).or_insert_with(|| {
            let made: Rc<VecModel<MemberRow>> = Rc::default();
            made
        });
        let made = made.clone();
        drop(rows);
        self.show_in(channel, &made);
        ModelRc::from(made)
    }

    /// The user's own session.
    pub fn me(&self) -> SessionId {
        self.me
    }

    /// Someone in any of the channels.
    pub fn member(&self, who: SessionId) -> Option<&Member> {
        self.members.iter().find(|m| m.session == who)
    }

    /// Someone's session, if they're in a channel.
    pub fn session_of(&self, user: UserId) -> Option<&Member> {
        self.members.iter().find(|m| m.user.id == user)
    }

    /// The channel that the user is in.
    pub fn here(&self) -> Option<ChannelId> {
        Some(self.member(self.me)?.channel)
    }

    /// Whether anyone is in that channel.
    pub fn has_people(&self, channel: ChannelId) -> bool {
        self.members.iter().any(|m| m.channel == channel)
    }

    /// Whether it's news that this one shares something, in the channel that the user is in.
    /// (Not if they only share another thing than before.)
    pub fn starts_sharing(&self, now: &Member) -> bool {
        let before = self.member(now.session);
        let started = before.is_some_and(|b| b.channel == now.channel && b.sharing.is_none());
        started && now.sharing.is_some() && self.here() == Some(now.channel)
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

    /// The music bot plays something, or doesn't: that's how it talks.
    pub fn plays(&mut self, plays: bool) {
        if self.plays != plays {
            self.plays = plays;
            self.show();
        }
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
    #[cfg(test)]
    pub fn other(&self, who: SessionId) -> Option<&Member> {
        let here = self.here()?;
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
        let rows = self.rows.borrow();
        for (channel, shown) in rows.iter() {
            self.show_in(*channel, shown);
        }
    }

    fn show_in(&self, channel: ChannelId, shown: &VecModel<MemberRow>) {
        // People first, as they came, and bots below them.
        let there = self.members.iter().filter(|m| m.channel == channel);
        let (bots, people): (Vec<_>, Vec<_>) = there.partition(|m| m.user.bot);
        let mut count = 0;
        for member in people.into_iter().chain(bots) {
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
    }

    fn row(&self, member: &Member) -> MemberRow {
        let (initial, color) = log::looks(&member.user);
        let picture = self
            .pictures
            .borrow_mut()
            .image(member.user.picture, MEMBER);
        // The bot hears nothing, and needs no reminder of it.
        let bot = member.user.bot;
        MemberRow {
            session: member.session.0.into(),
            user: member.user.id.0 as i32,
            me: member.session == self.me,
            silenced: self.silenced.contains(&member.user.id),
            name: member.user.name.as_str().into(),
            initial,
            color,
            picture,
            // Those who are muted may have said something just before.
            talks: match bot {
                true => self.plays,
                false => self.talking.contains(&member.session) && !member.state.muted,
            },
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
                role: Role::Member,
            },
            channel: ChannelId(channel),
            state: VoiceState::default(),
            sharing: None,
            playing: None,
        }
    }

    /// Who shows in a channel, with a star if they talk.
    fn shown(rooms: &Rooms, channel: i64) -> Vec<String> {
        let star = |m: MemberRow| format!("{}{}", m.name, if m.talks { "*" } else { "" });
        rooms.rows(ChannelId(channel)).iter().map(star).collect()
    }

    #[test]
    fn people_come_go_and_talk() {
        let pictures = Rc::new(RefCell::new(Pictures::new(None)));
        let members = vec![member(2, 3), member(3, 4)];
        let mut rooms = Rooms::new(SessionId(1), members, pictures);
        let (lounge, games) = (rooms.rows(ChannelId(3)), rooms.rows(ChannelId(4)));
        assert!(rooms.here().is_none());
        rooms.entered(member(1, 3));
        rooms.talks(SessionId(2), true);
        assert_eq!(rooms.here(), Some(ChannelId(3)));
        assert_eq!(shown(&rooms, 3), ["user 2*", "user 1"]);
        assert_eq!(shown(&rooms, 4), ["user 3"]);

        // Someone shares their screen, which the user watches.
        let sharing = Some(Sharing {
            title: "Screen".into(),
            sound: true,
        });
        let shares = |session, channel| Member {
            sharing: sharing.clone(),
            ..member(session, channel)
        };
        assert!(rooms.starts_sharing(&shares(2, 3)));
        assert!(rooms.starts_sharing(&shares(1, 3)), "the user, too");
        assert!(!rooms.starts_sharing(&member(2, 3)));
        assert!(!rooms.starts_sharing(&shares(3, 4)), "they're elsewhere");
        assert!(!rooms.starts_sharing(&shares(4, 3)), "they only just came");
        rooms.entered(shares(2, 3));
        assert!(!rooms.starts_sharing(&shares(2, 3)), "they did already");
        rooms.watches(Some(SessionId(2)));
        let row = |i| {
            let row: MemberRow = lounge.row_data(i).unwrap();
            (row.session, row.live, row.watched)
        };
        assert_eq!(row(0), (2, true, true));
        assert_eq!(row(1), (1, false, false));

        // The user doesn't want to hear them.
        rooms.silence(UserId(2), true);
        let silenced: Vec<_> = lounge.iter().map(|m| (m.me, m.silenced)).collect();
        assert_eq!(silenced, [(false, true), (true, false)]);
        assert!(rooms.other(SessionId(2)).is_some());
        assert!(rooms.other(SessionId(1)).is_none(), "that's the user");
        assert!(rooms.other(SessionId(3)).is_none(), "they're elsewhere");

        // Moving on, they don't talk anymore.
        rooms.entered(member(2, 4));
        rooms.left(SessionId(1));
        assert_eq!(lounge.row_count(), 0);
        assert_eq!(
            games.iter().map(|m| m.name.to_string()).collect::<Vec<_>>(),
            ["user 3", "user 2"]
        );
        assert!(!rooms.has_people(ChannelId(3)));
    }

    #[test]
    fn bots_are_at_the_bottom() {
        let pictures = Rc::new(RefCell::new(Pictures::new(None)));
        let bot = Member {
            user: User {
                bot: true,
                ..member(5, 3).user
            },
            ..member(5, 3)
        };
        let mut rooms = Rooms::new(
            SessionId(1),
            vec![member(2, 3), bot, member(1, 3)],
            pictures,
        );
        assert_eq!(shown(&rooms, 3), ["user 2", "user 1", "user 5"]);
        // While it plays, it's like someone who talks.
        rooms.plays(true);
        assert_eq!(shown(&rooms, 3), ["user 2", "user 1", "user 5*"]);
        rooms.plays(false);
        assert_eq!(shown(&rooms, 3), ["user 2", "user 1", "user 5"]);
    }
}
