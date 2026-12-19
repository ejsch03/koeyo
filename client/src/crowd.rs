//! Who's on the server, as the list on the right shows them: the owner, the admins, then
//! everyone else, with those who are online first.

use crate::{
    CrowdRow,
    log::{looks, readable},
    pictures::{CROWD, Pictures},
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
        self.people.iter().map(|p| (p.user.id, p.user.name.clone())).collect()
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

    /// Brings the rows up to date.
    pub fn show(&self, rooms: &Rooms, pictures: &mut Pictures, light: bool, playing: &str) {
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
                let (initial, color) = looks(&person.user);
                let voice = rooms.session_of(person.user.id);
                let doing = match voice {
                    Some(_) if person.user.bot && !playing.is_empty() => format!("♪ {playing}"),
                    Some(_) if person.user.bot => "In a voice channel".to_owned(),
                    Some(member) if member.sharing.is_some() => "Sharing their screen".to_owned(),
                    Some(_) => "In a voice channel".to_owned(),
                    None => String::new(),
                };
                rows.push(CrowdRow {
                    heading: "".into(),
                    user: person.user.id.0 as i32,
                    name: person.user.name.as_str().into(),
                    initial,
                    color: readable(color, light),
                    picture: pictures.image(person.user.picture, CROWD),
                    online: person.online,
                    bot: person.user.bot,
                    doing: doing.into(),
                    role: match person.user.role {
                        Role::Member => 0,
                        Role::Admin => 1,
                        Role::Owner => 2,
                    },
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
            person(3, "Grook", Role::Owner, true),
            person(4, "max", Role::Admin, true),
        ]);
        crowd.changed(&person(5, "new", Role::Member, true).user);
        let mut bot = person(6, "kun-bot", Role::Member, true);
        bot.user.bot = true;
        crowd.changed(&bot.user);
        let pictures = Rc::new(RefCell::new(Pictures::new(None)));
        let rooms = Rooms::new(SessionId(1), Vec::new(), pictures.clone());
        crowd.show(&rooms, &mut pictures.borrow_mut(), false, "");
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
            ["OWNER", "Grook", "ADMINS — 1/1", "max", "MEMBERS — 2/3", "amy", "new", "zed", "BOTS — 1/1", "kun-bot"]
        );
        assert_eq!(crowd.names().get(&UserId(4)).map(String::as_str), Some("max"));
    }
}
