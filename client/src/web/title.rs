//! What the page's tab says.

use super::page;
use std::cell::RefCell;

#[derive(Default)]
struct Title {
    name: String,
    /// How many messages name the user.
    calls: usize,
}

thread_local! {
    static TITLE: RefCell<Title> = RefCell::default();
}

pub fn set_name(name: &str) {
    change(|title| name.clone_into(&mut title.name));
}

pub fn set_calls(calls: usize) {
    change(|title| title.calls = calls);
}

fn change(change: impl FnOnce(&mut Title)) {
    let said = TITLE.with_borrow_mut(|title| {
        change(title);
        match title.calls {
            0 => title.name.clone(),
            calls => format!("({calls}) {}", title.name),
        }
    });
    let document = page::document();
    if document.title() != said {
        document.set_title(&said);
    }
}
