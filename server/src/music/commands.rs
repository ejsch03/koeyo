//! What the bot is told: `/play something`, or `s.play something`.

use koeyo_common::proto::{self, PREFIX};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Join,
    Leave,
    Play,
    PlayNext,
    Skip,
    Pause,
    Resume,
    Clear,
    Queue,
    Remove,
    Shuffle,
    Help,
    Fortnite,
    List,
    Picture,
}

struct Spec {
    verb: Verb,
    name: &'static str,
    /// Other names for it, which aren't listed.
    aliases: &'static [&'static str],
    takes: Option<&'static str>,
    about: &'static str,
}

const SPECS: [Spec; 15] = [
    Spec {
        verb: Verb::Join,
        name: "join",
        aliases: &["j", "hop-in"],
        takes: None,
        about: "Join your voice channel",
    },
    Spec {
        verb: Verb::Leave,
        name: "leave",
        aliases: &["quit", "dip"],
        takes: None,
        about: "Leave the voice channel",
    },
    Spec {
        verb: Verb::Play,
        name: "play",
        aliases: &["piss"],
        takes: Some("song"),
        about: "Queue a song, album or playlist: a name, or a Spotify or other music link",
    },
    Spec {
        verb: Verb::PlayNext,
        name: "playnext",
        aliases: &["playtop"],
        takes: Some("song"),
        about: "Queue a song to play next",
    },
    Spec {
        verb: Verb::Skip,
        name: "skip",
        aliases: &["next", "nah"],
        takes: None,
        about: "Skip the current song",
    },
    Spec {
        verb: Verb::Pause,
        name: "pause",
        aliases: &["stop"],
        takes: None,
        about: "Pause playback",
    },
    Spec {
        verb: Verb::Resume,
        name: "resume",
        aliases: &["continue"],
        takes: None,
        about: "Resume playback",
    },
    Spec {
        verb: Verb::Clear,
        name: "clear",
        aliases: &["clean"],
        takes: None,
        about: "Clear the queue",
    },
    Spec {
        verb: Verb::Queue,
        name: "queue",
        aliases: &["q"],
        takes: None,
        about: "Show the queue",
    },
    Spec {
        verb: Verb::Remove,
        name: "remove",
        aliases: &["rm"],
        takes: Some("position"),
        about: "Remove a song by its number in the queue; 0 skips the current song",
    },
    Spec {
        verb: Verb::Shuffle,
        name: "shuffle",
        aliases: &["mix"],
        takes: None,
        about: "Shuffle the queue",
    },
    Spec {
        verb: Verb::Fortnite,
        name: "fortnite",
        aliases: &[],
        takes: None,
        about: "Queue the Fortnite OG music",
    },
    Spec {
        verb: Verb::List,
        name: "list",
        aliases: &["ls"],
        takes: Some("folder"),
        about: "List the songs in a local folder",
    },
    Spec {
        verb: Verb::Picture,
        name: "w",
        aliases: &[],
        takes: None,
        about: "Random suhj love",
    },
    Spec {
        verb: Verb::Help,
        name: "help",
        aliases: &["h", "commands"],
        takes: None,
        about: "Show the bot's commands",
    },
];

/// What a message tells the bot to do, if it does: what, and with what.
pub fn parse(body: &str) -> Option<(Verb, &str)> {
    let body = body.trim();
    let rest = match body.strip_prefix('/') {
        Some(rest) => rest,
        None => {
            let start = body.get(..PREFIX.len())?;
            start.eq_ignore_ascii_case(PREFIX).then(|| &body[PREFIX.len()..])?
        }
    };
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let is = |spec: &&Spec| {
        let names = std::iter::once(&spec.name).chain(spec.aliases);
        names.into_iter().any(|n| n.eq_ignore_ascii_case(name))
    };
    let spec = SPECS.iter().find(is)?;
    // Runs of blank space count as one, as when the words of a command came one by one.
    Some((spec.verb, args.trim()))
}

/// All there are, for clients to suggest.
pub fn list() -> Vec<proto::Command> {
    let command = |spec: &Spec| proto::Command {
        name: spec.name.into(),
        takes: spec.takes.map(Into::into),
        about: spec.about.into(),
    };
    SPECS.iter().map(command).collect()
}

/// How a command is used, as the bot says it.
/// What a command is called.
pub fn name(verb: Verb) -> &'static str {
    SPECS.iter().find(|spec| spec.verb == verb).expect("all are there").name
}

pub fn usage(verb: Verb) -> String {
    let spec = SPECS.iter().find(|spec| spec.verb == verb).expect("all are there");
    let takes = spec.takes.map(|takes| format!(" <{takes}>")).unwrap_or_default();
    format!("`/{}{takes}`: {}.", spec.name, spec.about)
}

/// What the bot says for `help`.
pub fn help() -> String {
    let line = |spec: &Spec| {
        let takes = spec.takes.map(|takes| format!(" <{takes}>")).unwrap_or_default();
        format!("- `/{}{takes}`: {}", spec.name, spec.about)
    };
    let lines: Vec<_> = SPECS.iter().map(line).collect();
    format!("{}\n\nTyping `{PREFIX}` instead of `/` works too.", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_start_with_a_slash_or_the_prefix() {
        assert_eq!(parse("/play  never gonna "), Some((Verb::Play, "never gonna")));
        assert_eq!(parse("S.Q"), Some((Verb::Queue, "")));
        assert_eq!(parse("s.hop-in"), Some((Verb::Join, "")));
        assert_eq!(parse("/remove\n3"), Some((Verb::Remove, "3")));
        for not in ["play x", "/plays x", "s.", "/", "s.o.s", "so.play", "/home/zoe", ""] {
            assert_eq!(parse(not), None, "{not:?}");
        }
    }

    #[test]
    fn every_command_is_listed_with_its_name() {
        let list = list();
        assert_eq!(list.len(), SPECS.len());
        for command in &list {
            let typed = format!("/{}", command.name);
            assert!(parse(&typed).is_some(), "{}", command.name);
            assert!(help().contains(&format!("`/{}", command.name)));
        }
        assert_eq!(usage(Verb::Remove).split(':').next(), Some("`/remove <position>`"));
    }
}
