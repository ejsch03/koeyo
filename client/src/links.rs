//! Links in what's said. An address is one by itself, and `[text](address)` is one that shows the
//! text instead, as Markdown has it. Slint shows Markdown, and tells which link is clicked; but it
//! only knows Markdown's own, and shows none in a text with anything in it that it can't show (such
//! as a heading). So what it gets says where all of them are.
//!
//! Only addresses of websites are links, for others open files, or who knows what programs. And a
//! link that shows an address leads there: one that would lead elsewhere shows as it was typed.

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use reqwest::Url;
use std::ops::Range;

/// What doesn't belong to an address that it's at the end of.
const AFTER: &[char] = &[
    '.', ',', ':', ';', '!', '?', '\'', '*', '_', '~', '(', '[', '…', '’', '。', '，', '、', '！',
    '？',
];

/// A link in a text.
#[derive(Debug)]
struct Link<'a> {
    at: Range<usize>,
    /// What it shows, as it's typed (in Markdown), and without its marks.
    typed: Option<&'a str>,
    shows: String,
    to: Url,
}

/// What a text has of links.
#[derive(Default)]
struct Found<'a> {
    /// In order.
    links: Vec<Link<'a>>,
    /// Where something starts that Markdown takes for a link, and that isn't to be one.
    not: Vec<usize>,
}

/// The text as Markdown that has all links in it. `None` if it's that already.
pub fn linked(text: &str) -> Option<String> {
    let found = find(text)?;
    let (mut out, mut from) = (String::with_capacity(text.len() * 2), 0);
    let mut not = found.not.iter().copied().peekable();
    let mut until = |out: &mut String, from: usize, to: usize| {
        let mut from = from;
        while let Some(at) = not.next_if(|&at| at < to) {
            out.push_str(&text[from..at]);
            out.push('\\');
            from = at;
        }
        out.push_str(&text[from..to]);
    };
    for link in &found.links {
        until(&mut out, from, link.at.start);
        link.write(&mut out, link.typed);
        from = link.at.end;
    }
    until(&mut out, from, text.len());
    Some(out)
}

/// The text as Markdown that shows everything as it's typed, but for the links in it. `None` if
/// there aren't any.
pub fn as_typed(text: &str) -> Option<String> {
    let found = find(text).filter(|found| !found.links.is_empty())?;
    let (mut out, mut from) = (String::with_capacity(text.len() * 2), 0);
    for link in &found.links {
        push_typed(&mut out, &text[from..link.at.start]);
        link.write(&mut out, None);
        from = link.at.end;
    }
    push_typed(&mut out, &text[from..]);
    Some(out)
}

/// The text with what its links show in place of them.
pub fn told(text: &str) -> String {
    let (mut out, mut from) = (String::with_capacity(text.len()), 0);
    for link in find(text).unwrap_or_default().links {
        out.push_str(&text[from..link.at.start]);
        out.push_str(&link.shows);
        from = link.at.end;
    }
    out.push_str(&text[from..]);
    out
}

/// Where the links are.
pub fn places(text: &str) -> Vec<Range<usize>> {
    let found = find(text).unwrap_or_default();
    found.links.into_iter().map(|link| link.at).collect()
}

impl Link<'_> {
    fn write(&self, out: &mut String, typed: Option<&str>) {
        out.push('[');
        match typed {
            Some(typed) => out.push_str(typed),
            None => push_escaped(out, &self.shows),
        }
        out.push_str("](<");
        push_escaped(out, self.to.as_str());
        out.push_str(">)");
    }
}

/// Finds them. `None` if there's nothing that could be one.
fn find(text: &str) -> Option<Found<'_>> {
    // (Of the same length, so what's found is in the same place.)
    let lower = text.to_ascii_lowercase();
    if !lower.contains("://") && !lower.contains("www.") && !lower.contains(['[', '<']) {
        return None;
    }
    let mut found = Found::default();
    let code = markdowns(text, &mut found);

    // Between those, there are addresses.
    let taken = found.links.iter().map(|link| link.at.clone());
    let mut taken: Vec<_> = taken.chain(code).collect();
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
            found.links.push(Link {
                at: start..from,
                typed: None,
                shows: typed.to_owned(),
                to,
            });
        }
    }
    found.links.sort_by_key(|link| link.at.start);
    Some(found)
}

/// Finds Markdown's own links. Returns where there's code, or a tag.
fn markdowns<'a>(text: &'a str, found: &mut Found<'a>) -> Vec<Range<usize>> {
    let mut code = Vec::new();
    // The link that it's in: where that is, where it leads, whether it's only an address, what it
    // shows, and where that ends.
    let mut open = None;
    // (With the same options as Slint.)
    for (event, at) in Parser::new_ext(text, Options::ENABLE_STRIKETHROUGH).into_offset_iter() {
        match (event, &mut open) {
            (
                Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    ..
                }),
                _,
            ) => {
                let only = matches!(link_type, LinkType::Autolink | LinkType::Email);
                let inner = at.start + 1;
                open = Some((at, dest_url, only, String::new(), inner));
            }
            (Event::End(TagEnd::Link), _) => {
                let Some((at, to, only, shows, end)) = open.take() else {
                    continue;
                };
                let Some(to) = target(&to).filter(|to| !misleads(&shows, to)) else {
                    found.not.push(at.start);
                    continue;
                };
                // (What shows nothing shows where it leads.)
                let shows = match shows.trim().is_empty() {
                    true => to.to_string(),
                    false => shows,
                };
                let typed = &text[at.start + 1..end];
                let whole = !only && !typed.trim().is_empty() && text[end..].starts_with(']');
                found.links.push(Link {
                    at,
                    typed: whole.then_some(typed),
                    shows,
                    to,
                });
            }
            (event, Some((_, _, _, shows, end))) => {
                *end = at.end.max(*end);
                match event {
                    Event::Text(text) | Event::Code(text) => shows.push_str(&text),
                    Event::SoftBreak | Event::HardBreak => shows.push(' '),
                    _ => {}
                }
            }
            (Event::Code(_) | Event::InlineHtml(_) | Event::Start(Tag::CodeBlock(_)), None) => {
                code.push(at);
            }
            _ => {}
        }
    }
    code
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
fn target(typed: &str) -> Option<Url> {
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

/// Something that Markdown sees no marks in.
fn push_escaped(out: &mut String, text: &str) {
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
}

/// The same, with its lines as they are.
fn push_typed(out: &mut String, text: &str) {
    // (Markdown leaves out empty lines, and the spaces that others start with; but not these.)
    const SPACE: char = '\u{a0}';
    for c in text.chars() {
        let starts = out.is_empty() || out.ends_with('\n');
        match c {
            '\n' if starts => out.extend([SPACE, '\n']),
            ' ' if starts || out.ends_with(SPACE) => out.push(SPACE),
            '\t' if starts || out.ends_with(SPACE) => out.extend([SPACE; 4]),
            c => push_escaped(out, c.encode_utf8(&mut [0; 4])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::StyledText;

    /// The links of a text: what each shows, and where it leads.
    fn links(text: &str) -> Vec<(String, String)> {
        let found = find(text).unwrap_or_default().links;
        let link = |link: Link| (link.shows, link.to.to_string());
        found.into_iter().map(link).collect()
    }

    /// What Slint shows of it, and the links that it has there, for all to be as it's meant.
    fn shown(markdown: &str) -> (String, Vec<(String, String)>) {
        let text =
            StyledText::from_markdown(markdown).unwrap_or_else(|e| panic!("{markdown}: {e}"));
        let raw = i_slint_core::styled_text::get_raw_text(&text).into_owned();
        let (mut links, mut at) = (Vec::new(), None);
        let mut shows = String::new();
        for event in Parser::new_ext(markdown, Options::ENABLE_STRIKETHROUGH) {
            match event {
                Event::Start(Tag::Link { dest_url, .. }) => at = Some(dest_url),
                Event::End(TagEnd::Link) => {
                    links.push((std::mem::take(&mut shows), at.take().unwrap().into_string()))
                }
                Event::Text(text) | Event::Code(text) if at.is_some() => shows.push_str(&text),
                _ => {}
            }
        }
        (raw, links)
    }

    fn pair(shows: &str, to: &str) -> (String, String) {
        (shows.into(), to.into())
    }

    #[test]
    fn addresses_are_links() {
        for (text, shows, to) in [
            ("https://x.y/a", "https://x.y/a", "https://x.y/a"),
            ("see http://x.y.", "http://x.y", "http://x.y/"),
            ("HTTPS://X.y/A!", "HTTPS://X.y/A", "https://x.y/A"),
            ("(at www.x.org/a)", "www.x.org/a", "https://www.x.org/a"),
            ("**https://x.y/a**, no?", "https://x.y/a", "https://x.y/a"),
            ("<https://x.y/a>", "https://x.y/a", "https://x.y/a"),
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
            assert_eq!(links(text), [pair(shows, to)], "{text}");
            let (raw, in_it) = shown(&linked(text).unwrap());
            assert_eq!(in_it, [pair(shows, to)], "{text}");
            assert!(raw.contains(shows), "{text}: {raw}");
        }
        let several = links("https://a.b/c, https://d.e\nwww.f.org (http://g.h)");
        let several: Vec<_> = several.iter().map(|(shows, _)| shows.as_str()).collect();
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
    fn a_link_can_show_a_text_instead() {
        for (text, shows, to) in [
            ("[TEXT](https://x.y/a)", "TEXT", "https://x.y/a"),
            ("[a *b* `c`](https://x.y/a \"d\")", "a b c", "https://x.y/a"),
            ("[TEXT](x.org)", "TEXT", "https://x.org/"),
            (
                "[TEXT](www.x.org:81/a_(b))",
                "TEXT",
                "https://www.x.org:81/a_(b)",
            ),
            ("[\\[a\\]](https://x.y/a)", "[a]", "https://x.y/a"),
            (
                "[main.rs](https://x.y/main.rs)",
                "main.rs",
                "https://x.y/main.rs",
            ),
            (
                "[https://x.y](https://www.x.y/a)",
                "https://x.y",
                "https://www.x.y/a",
            ),
            ("[](https://x.y/a)", "https://x.y/a", "https://x.y/a"),
        ] {
            let text = format!("**look:** {text}, ok");
            assert_eq!(links(&text), [pair(shows, to)], "{text}");
            let expected = (format!("look: {shows}, ok"), vec![pair(shows, to)]);
            assert_eq!(shown(&linked(&text).unwrap()), expected, "{text}");
            assert_eq!(told(&text), format!("**look:** {shows}, ok"));
        }
        // Several, and in what else there is.
        let text = "- [a](https://x.y/a) https://x.y/b\n- **[c](x.org)**";
        let (raw, in_it) = shown(&linked(text).unwrap());
        assert_eq!(raw, "• a https://x.y/b\n• c");
        assert_eq!(in_it.len(), 3);
    }

    #[test]
    fn what_is_no_website_shows_as_typed() {
        for text in [
            "[x](file:///c:/windows/x.exe)",
            "[x](javascript:alert(1))",
            "[x](mailto:zoe@x.org)",
            "[x](notes)",
            "[x](../x.org)",
            "<zoe@x.org>",
        ] {
            assert_eq!(links(text), [], "{text}");
            assert_eq!(shown(&linked(text).unwrap()), (text.into(), vec![]));
        }
        // Nor does one say that it leads elsewhere than it does: both are to be seen.
        let text = "[https://bank.com/a](https://evil.com/b)";
        let both = vec![
            pair("https://bank.com/a", "https://bank.com/a"),
            pair("https://evil.com/b", "https://evil.com/b"),
        ];
        assert_eq!(shown(&linked(text).unwrap()), (text.into(), both));
    }

    #[test]
    fn what_slint_cannot_show_still_has_links() {
        let text =
            "# *Hi*\n\n  > [TEXT](https://x.y/a)\n1. <b>https://x.y/b</b>\n![c](https://x.y/c)";
        assert!(StyledText::from_markdown(&linked(text).unwrap()).is_err());
        let (raw, in_it) = shown(&as_typed(text).unwrap());
        let expected =
            "# *Hi*\n\u{a0}\n\u{a0}\u{a0}> TEXT\n1. <b>https://x.y/b</b>\n![c](https://x.y/c)";
        assert_eq!(raw, expected);
        let expected = [
            pair("TEXT", "https://x.y/a"),
            pair("https://x.y/b", "https://x.y/b"),
            pair("https://x.y/c", "https://x.y/c"),
        ];
        assert_eq!(in_it, expected);
        assert_eq!(as_typed("# no links"), None);
    }
}
