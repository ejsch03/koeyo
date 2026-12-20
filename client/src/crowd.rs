//! Who's on the server, as the list on the right shows them: the owner, the admins, then
//! everyone else, with those who are online first.

use crate::{
    CrowdRow,
    log::{looks, readable},
    pictures::{CROWD, Pictures, Shape},
    rooms::Rooms,
};
use koeyo_common::proto::{Person, Role, User, UserId};
use slint::{Model, ModelRc, VecModel};
use std::{collections::HashMap, rc::Rc};

#[derive(Default)]
pub struct People {
    people: Vec<Person>,
    rows: Rc<VecModel<CrowdRow>>,
}

impl People {
    pub fn new(people: Vec<Person>) -> Self {
        Self {
            people,
            rows: Rc::default(),
        }
    }

    pub fn rows(&self) -> ModelRc<CrowdRow> {
        ModelRc::from(self.rows.clone())
    }

    pub fn get(&self, user: UserId) -> Option<&Person> {
        self.people.iter().find(|p| p.user.id == user)
    }

    /// The bot that plays music, if there's one.
    pub fn bot(&self) -> Option<&User> {
        self.people.iter().map(|p| &p.user).find(|user| user.bot)
    }

    pub fn bots(&self) -> impl Iterator<Item = UserId> + '_ {
        self.people.iter().filter(|p| p.user.bot).map(|p| p.user.id)
    }

    pub fn name(&self, user: UserId) -> Option<&str> {
        let person = self.people.iter().find(|p| p.user.id == user)?;
        Some(person.user.name.as_str())
    }

    /// Everyone's names.
    pub fn names(&self) -> HashMap<UserId, String> {
        self.people
            .iter()
            .map(|p| (p.user.id, p.user.name.clone()))
            .collect()
    }

    /// Whom someone may mean who has typed so much of a name, but not themselves. First those
    /// whose names start so, then those who have it further in; of each, people before bots, and
    /// those who are online before others.
    pub fn named(&self, typed: &str, but: UserId) -> Vec<UserId> {
        let typed = typed.to_lowercase();
        let others = self.people.iter().map(|p| (p, p.user.name.to_lowercase()));
        let mut found: Vec<_> = others
            .filter(|(p, name)| p.user.id != but && name.contains(&typed))
            .collect();
        found.sort_by_cached_key(|(p, name)| {
            (
                !name.starts_with(&typed),
                p.user.bot,
                !p.online,
                name.clone(),
            )
        });
        found.into_iter().map(|(p, _)| p.user.id).collect()
    }

    /// How someone shows, without what they're up to.
    pub fn row(
        &self,
        person: &Person,
        pictures: &mut Pictures,
        shape: Shape,
        light: bool,
    ) -> CrowdRow {
        let (initial, color) = looks(&person.user);
        CrowdRow {
            heading: "".into(),
            user: person.user.id.0 as i32,
            name: person.user.name.as_str().into(),
            initial,
            color: readable(color, light),
            picture: pictures.image(person.user.picture, shape),
            online: person.online,
            bot: person.user.bot,
            doing: "".into(),
            nickname: "".into(),
            role: match person.user.role {
                Role::Member => 0,
                Role::Admin => 1,
                Role::Owner => 2,
            },
        }
    }

    pub fn online(&mut self, user: UserId, online: bool) {
        if let Some(person) = self.people.iter_mut().find(|p| p.user.id == user) {
            person.online = online;
        }
    }

    /// Someone changed, or came.
    pub fn changed(&mut self, user: &User) {
        match self.people.iter_mut().find(|p| p.user.id == user.id) {
            Some(person) => person.user = user.clone(),
            None => self.people.push(Person {
                user: user.clone(),
                online: true,
            }),
        }
    }

    /// Someone isn't on the server anymore.
    pub fn gone(&mut self, user: UserId) {
        self.people.retain(|person| person.user.id != user);
    }

    /// Brings the rows up to date, with what the user calls some of them.
    pub fn show(
        &self,
        rooms: &Rooms,
        pictures: &mut Pictures,
        light: bool,
        playing: &str,
        nicknames: &HashMap<UserId, String>,
    ) {
        let mut rows = Vec::new();
        type Belongs = fn(&User) -> bool;
        // People by their role, then the bots under their own heading.
        let groups: [(&str, Belongs); 4] = [
            ("OWNER", |user| !user.bot && user.role == Role::Owner),
            ("ADMINS", |user| !user.bot && user.role == Role::Admin),
            ("MEMBERS", |user| !user.bot && user.role == Role::Member),
            ("BOTS", |user| user.bot),
        ];
        for (heading, belongs) in groups {
            let mut group: Vec<&Person> = self.people.iter().filter(|p| belongs(&p.user)).collect();
            if group.is_empty() {
                continue;
            }
            // Online first, then by name.
            group.sort_by_key(|p| (!p.online, p.user.name.to_lowercase()));
            let online = group.iter().filter(|p| p.online).count();
            let heading = match heading {
                "OWNER" => heading.to_owned(),
                _ => format!("{heading} — {online}/{}", group.len()),
            };
            rows.push(CrowdRow {
                heading: heading.into(),
                ..Default::default()
            });
            for person in group {
                let voice = rooms.session_of(person.user.id);
                let doing = match voice {
                    Some(_) if person.user.bot && !playing.is_empty() => format!("♪ {playing}"),
                    Some(_) if person.user.bot => "In a voice channel".to_owned(),
                    Some(member) if member.sharing.is_some() => "Sharing their screen".to_owned(),
                    Some(_) => "In a voice channel".to_owned(),
                    None => String::new(),
                };
                rows.push(CrowdRow {
                    doing: doing.into(),
                    nickname: nicknames
                        .get(&person.user.id)
                        .map_or("", String::as_str)
                        .into(),
                    ..self.row(person, pictures, CROWD, light)
                });
            }
        }
        for (i, row) in rows.iter().enumerate() {
            match self.rows.row_data(i) {
                Some(before) if before == *row => {}
                Some(_) => self.rows.set_row_data(i, row.clone()),
                None => self.rows.push(row.clone()),
            }
        }
        while self.rows.row_count() > rows.len() {
            self.rows.remove(rows.len());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koeyo_common::proto::SessionId;
    use std::cell::RefCell;

    fn person(id: i64, name: &str, role: Role, online: bool) -> Person {
        Person {
            user: User {
                id: UserId(id),
                name: name.into(),
                picture: None,
                bot: false,
                role,
            },
            online,
        }
    }

    #[test]
    fn people_are_grouped_by_role() {
        let mut crowd = People::new(vec![
            person(1, "zed", Role::Member, false),
            person(2, "amy", Role::Member, true),
            person(3, "Robin", Role::Owner, true),
            person(4, "max", Role::Admin, true),
        ]);
        crowd.changed(&person(5, "new", Role::Member, true).user);
        let mut bot = person(6, "kun-bot", Role::Member, true);
        bot.user.bot = true;
        crowd.changed(&bot.user);
        let pictures = Rc::new(RefCell::new(Pictures::new(None)));
        let rooms = Rooms::new(SessionId(1), Vec::new(), pictures.clone());
        let nicknames = HashMap::from([(UserId(2), "Amelia".to_owned())]);
        crowd.show(&rooms, &mut pictures.borrow_mut(), false, "", &nicknames);
        let shown: Vec<String> = crowd
            .rows
            .iter()
            .map(|row| match row.heading.is_empty() {
                true => row.name.to_string(),
                false => row.heading.to_string(),
            })
            .collect();
        assert_eq!(
            shown,
            [
                "OWNER",
                "Robin",
                "ADMINS — 1/1",
                "max",
                "MEMBERS — 2/3",
                "amy",
                "new",
                "zed",
                "BOTS — 1/1",
                "kun-bot"
            ]
        );
        assert_eq!(
            crowd.names().get(&UserId(4)).map(String::as_str),
            Some("max")
        );
        let called: Vec<_> = crowd
            .rows
            .iter()
            .filter(|row| !row.nickname.is_empty())
            .map(|row| row.user)
            .collect();
        assert_eq!(called, [2]);
        crowd.gone(UserId(1));
        assert!(crowd.get(UserId(1)).is_none());
    }

    #[test]
    fn people_are_found_by_what_is_typed_of_their_name() {
        let mut bot = person(6, "maxbot", Role::Member, true);
        bot.user.bot = true;
        let crowd = People::new(vec![
            person(1, "zed", Role::Member, true),
            person(2, "Maxine", Role::Member, false),
            bot,
            person(3, "climax", Role::Member, true),
            person(4, "max", Role::Admin, true),
            person(5, "Zoë", Role::Owner, true),
        ]);
        let named = |typed| {
            crowd
                .named(typed, UserId(1))
                .iter()
                .map(|id| id.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(named("MAX"), [4, 2, 6, 3]);
        assert_eq!(named("zoË"), [5]);
        assert_eq!(named("z"), [5], "not the user");
        assert_eq!(named(""), [3, 4, 5, 2, 6]);
        assert!(named("x.").is_empty());
    }
}
