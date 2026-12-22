//! Links in what's said. An address is one by itself, and `[text](address)` is one that shows the
//! text instead, as Markdown has it. This finds the addresses, which Markdown doesn't know, and tells
//! which of Markdown's own links aren't to be any.
//!
//! Only addresses of websites are links, for others open files, or who knows what programs. And a
//! link that shows an address leads there: one that would lead elsewhere shows as it was typed.

use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};
use reqwest::Url;
use std::ops::Range;

/// What there is of Markdown in messages.
pub const MARKDOWN: Options = Options::ENABLE_STRIKETHROUGH
    .union(Options::ENABLE_TABLES)
    .union(Options::ENABLE_TASKLISTS);

/// What doesn't belong to an address that it's at the end of.
const AFTER: &[char] = &[
    '.', ',', ':', ';', '!', '?', '\'', '*', '_', '~', '(', '[', '…', '’', '。', '，', '、', '！',
    '？',
];

/// What a text has of links, and where nothing is looked for.
#[derive(Default)]
pub struct Found {
    /// The addresses by themselves, in order: where they are, and lead.
    pub bare: Vec<(Range<usize>, Url)>,
    /// Markdown's own links, and pictures, which are links to them.
    pub marked: Vec<Range<usize>>,
    /// Where something starts that Markdown takes for a link, and that isn't to be one.
    pub not: Vec<usize>,
    /// Where there's code, a tag, or what a link elsewhere says about where it leads.
    pub code: Vec<Range<usize>>,
}

/// Finds them.
pub fn find(text: &str) -> Found {
    // (Of the same length, so what's found is in the same place.)
    let lower = text.to_ascii_lowercase();
    if !lower.contains("www.") && !lower.contains("://") && !lower.contains(['[', '<', '`', '~']) {
        return Found::default();
    }
    let mut found = markdowns(text);

    // Between those, there are addresses.
    let mut taken: Vec<_> = found.marked.iter().chain(&found.code).cloned().collect();
    taken.sort_by_key(|at| at.start);
    let starts = ["http://", "https://", "www."];
    let starts = starts.iter().flat_map(|start| lower.match_indices(start));
    let mut starts: Vec<_> = starts.map(|(at, _)| at).collect();
    starts.sort_unstable();
    let mut from = 0;
    for start in starts {
        let before = text[..start].chars().next_back();
        let inside = |c: char| {
            c.is_alphanumeric() || (lower[start..].starts_with('w') && "/.-_@:".contains(c))
        };
        if start < from || before.is_some_and(inside) || taken.iter().any(|at| at.contains(&start))
        {
            continue;
        }
        let next = taken.iter().map(|at| at.start).find(|&at| at > start);
        let typed = address(&text[start..next.unwrap_or(text.len())]);
        if let Some(to) = website(typed) {
            from = start + typed.len();
            found.bare.push((start..from, to));
        }
    }
    found
}

/// Finds Markdown's own links, and code.
fn markdowns(text: &str) -> Found {
    let mut found = Found::default();
    let parser = Parser::new_ext(text, MARKDOWN);
    // What lines such as `[a]: https://x.y` say about links elsewhere, and which of those there are.
    let told = parser.reference_definitions().iter();
    let told: Vec<_> = told
        .map(|(label, told)| (label.to_lowercase(), told.span.clone()))
        .collect();
    let mut used = Vec::new();
    // The link that it's in: where that is, whether it's a picture, where it leads, and what it
    // shows.
    let mut open: Option<(Range<usize>, bool, String, String)> = None;
    // (A picture may be in a link, but no link in another.)
    let mut inner = 0;
    for (event, at) in parser.into_offset_iter() {
        match event {
            Event::Start(
                ref tag @ (Tag::Link {
                    link_type,
                    ref dest_url,
                    ref id,
                    ..
                }
                | Tag::Image {
                    link_type,
                    ref dest_url,
                    ref id,
                    ..
                }),
            ) => {
                use LinkType::{Collapsed, Reference, Shortcut};
                if matches!(link_type, Collapsed | Reference | Shortcut) {
                    used.push(id.to_lowercase());
                }
                match open {
                    Some(_) => inner += 1,
                    None => {
                        let picture = matches!(tag, Tag::Image { .. });
                        open = Some((at, picture, dest_url.to_string(), String::new()));
                    }
                }
            }
            Event::End(TagEnd::Link | TagEnd::Image) if inner > 0 => inner -= 1,
            Event::End(TagEnd::Link | TagEnd::Image) => {
                let Some((at, picture, to, shows)) = open.take() else {
                    continue;
                };
                match target(&to).is_some_and(|to| !misleads(&shows, &to)) {
                    true => found.marked.push(at),
                    // (A picture's `!` isn't what makes it a link.)
                    false => found.not.push(at.start + usize::from(picture)),
                }
            }
            Event::Text(text) | Event::Code(text) if open.is_some() => {
                if let Some((.., shows)) = &mut open {
                    shows.push_str(&text);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some((.., shows)) = &mut open {
                    shows.push(' ');
                }
            }
            Event::Code(_)
            | Event::InlineHtml(_)
            | Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))) => found.code.push(at),
            _ => {}
        }
    }
    // Such a line says nothing itself; so one that's about no link shows.
    for (label, at) in told {
        match used.contains(&label) {
            true => found.code.push(at),
            false => found.not.push(at.start),
        }
    }
    found.not.sort_unstable();
    found
}

/// The address that a text starts with, up to where it ends.
fn address(text: &str) -> &str {
    // Brackets belong to it if they're closed in it.
    let mut open = Vec::new();
    let end = text.find(|c: char| match c {
        '(' | '[' => {
            open.push(if c == '(' { ')' } else { ']' });
            false
        }
        ')' | ']' => open.pop() != Some(c),
        _ => c.is_whitespace() || c.is_control() || "<>\"`\\“”«»".contains(c),
    });
    text[..end.unwrap_or(text.len())].trim_end_matches(AFTER)
}

/// The website at an address that says that it's one.
fn website(typed: &str) -> Option<Url> {
    let lower = typed.to_ascii_lowercase();
    if lower.starts_with("www.") {
        let url = Url::parse(&format!("https://{typed}")).ok()?;
        // (Not "www.something".)
        let parts = url.host_str()?.split('.').filter(|part| !part.is_empty());
        return (parts.count() > 2).then_some(url);
    }
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return None;
    }
    let url = Url::parse(typed).ok()?;
    let starts = |host: &str| host.starts_with(|c: char| c.is_alphanumeric() || c == '[');
    url.host_str().is_some_and(starts).then_some(url)
}

/// Where a link leads that's typed as one: that may do without `https://`.
pub fn target(typed: &str) -> Option<Url> {
    let typed = typed.trim();
    website(typed).or_else(|| {
        let host = typed.split(['/', '?', '#']).next()?;
        // (Neither `mailto:someone@example.com`, nor the name of a file next to it.)
        let (_, top) = host.split(':').next()?.rsplit_once('.')?;
        let is_host = !host.contains('@') && !host.starts_with('.') && top.len() > 1;
        let named = is_host && top.chars().all(char::is_alphabetic);
        named.then(|| Url::parse(&format!("https://{typed}")).ok())?
    })
}

/// Whether a link shows the address of another website than the one it leads to.
fn misleads(shows: &str, to: &Url) -> bool {
    let host = |url: &Url| {
        let host = url.host_str().unwrap_or_default();
        host.strip_prefix("www.").unwrap_or(host).to_owned()
    };
    website(address(shows.trim())).is_some_and(|shown| host(&shown) != host(to))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The addresses in a text: each as it's typed, and where it leads.
    fn links(text: &str) -> Vec<(&str, String)> {
        let found = find(text).bare.into_iter();
        found.map(|(at, to)| (&text[at], to.to_string())).collect()
    }

    #[test]
    fn addresses_are_links() {
        for (text, shows, to) in [
            ("https://x.y/a", "https://x.y/a", "https://x.y/a"),
            ("see http://x.y.", "http://x.y", "http://x.y/"),
            ("HTTPS://X.y/A!", "HTTPS://X.y/A", "https://x.y/A"),
            ("(at www.x.org/a)", "www.x.org/a", "https://www.x.org/a"),
            ("**https://x.y/a**, no?", "https://x.y/a", "https://x.y/a"),
            (
                "a:https://x.y/?a=1&copy;=2#z",
                "https://x.y/?a=1&copy;=2#z",
                "https://x.y/?a=1&copy;=2#z",
            ),
            (
                "https://x.y/a_b_c*d*e~~f~~g",
                "https://x.y/a_b_c*d*e~~f~~g",
                "https://x.y/a_b_c*d*e~~f~~g",
            ),
            (
                "https://x.y/A_(b)",
                "https://x.y/A_(b)",
                "https://x.y/A_(b)",
            ),
            (
                "(https://x.y/A_(b)).",
                "https://x.y/A_(b)",
                "https://x.y/A_(b)",
            ),
            (
                "https://x.y/?a[]=1",
                "https://x.y/?a[]=1",
                "https://x.y/?a[]=1",
            ),
            (
                "https://x.y/?u=@zoe",
                "https://x.y/?u=@zoe",
                "https://x.y/?u=@zoe",
            ),
            (
                "http://localhost:3000/a",
                "http://localhost:3000/a",
                "http://localhost:3000/a",
            ),
            ("“https://x.y/é”", "https://x.y/é", "https://x.y/%C3%A9"),
            ("- https://x.y/a", "https://x.y/a", "https://x.y/a"),
        ] {
            assert_eq!(links(text), [(shows, to.to_owned())], "{text}");
        }
        let several = links("https://a.b/c, https://d.e\nwww.f.org (http://g.h)");
        let several: Vec<_> = several.iter().map(|(shows, _)| *shows).collect();
        assert_eq!(
            several,
            ["https://a.b/c", "https://d.e", "www.f.org", "http://g.h"]
        );
        for none in [
            "no link",
            "https://",
            "https://...",
            "xhttps://x.y",
            "www.x",
            "me@www.x.org",
            "`https://x.y`",
            "```\nhttps://x.y\n```",
            "ftp://x.y",
            "file:///c:/x",
            "[x] (y)",
            "a < b",
        ] {
            assert_eq!(links(none), [], "{none}");
        }
    }

    #[test]
    fn markdowns_own_links_lead_to_websites() {
        for (text, own, not) in [
            ("[a](https://x.y) `b`", 1, 0),
            ("<https://x.y>", 1, 0),
            ("![a](https://x.y/b.png)", 1, 0),
            ("[![a](https://x.y/b.png)](x.org)", 1, 0),
            ("[a][b]\n\n[b]: https://x.y", 1, 0),
            ("[x](file:///c:/windows/x.exe)", 0, 1),
            ("![x](notes)", 0, 1),
            ("<zoe@x.org>", 0, 1),
            ("[https://bank.com/a](https://evil.com/b)", 0, 1),
            ("[b]: notes", 0, 1),
            ("[ ] [x] (y) a < b", 0, 0),
        ] {
            let found = find(text);
            assert_eq!((found.marked.len(), found.not.len()), (own, not), "{text}");
        }
    }
}
