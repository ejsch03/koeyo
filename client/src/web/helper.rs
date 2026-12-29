//! The worker that does what may take a while: pictures, and the colors of code.

use super::workers::{self, Letter, Worker};
use crate::{
    ink::{Code, Found, Parts, looks},
    media::{Decoded, work},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::{OnceCell, RefCell},
    rc::Rc,
};
use tokio::sync::mpsc::UnboundedSender;

/// What it's called, which tells it what it is.
pub const NAME: &str = "helper";

#[derive(Serialize, Deserialize)]
pub enum Job {
    Picture(work::Job),
    Code(Code),
}

#[derive(Serialize, Deserialize)]
pub enum Done {
    Picture(work::Done),
    Code(Code, Parts),
}

/// Who wants to know what comes of it.
#[derive(Default)]
struct Hears {
    pictures: Option<UnboundedSender<Decoded>>,
    codes: Option<Found>,
}

thread_local! {
    static HELPER: OnceCell<Rc<Worker>> = const { OnceCell::new() };
    static HEARS: RefCell<Hears> = RefCell::default();
}

pub fn hear_pictures(decoded: UnboundedSender<Decoded>) {
    HEARS.with_borrow_mut(|hears| hears.pictures = Some(decoded));
}

pub fn hear_codes(found: Found) {
    HEARS.with_borrow_mut(|hears| hears.codes = Some(found));
}

/// Has it do something. It's started for the first of that.
pub fn tell(job: Letter) {
    let helper = HELPER.with(|helper| helper.get_or_init(|| Worker::start(NAME, hear)).clone());
    helper.send(job);
}

/// It did something.
fn hear(done: Letter) {
    HEARS.with_borrow(|hears| match done.read() {
        Some(Done::Picture(what)) => {
            if let Some(tell) = &hears.pictures {
                let _ = tell.send(what.unpack(&done.bytes()));
            }
        }
        Some(Done::Code(code, parts)) => {
            if let Some(found) = &hears.codes {
                found(code, parts);
            }
        }
        None => {}
    });
}

/// What it does itself.
pub fn work() {
    let pictures = work::Bench::new();
    let codes = looks::Bench::new();
    workers::listen(move |job| match job.read() {
        Some(Job::Picture(what)) => pictures.work(what, job.bytes()),
        Some(Job::Code(code)) => codes.work(code),
        None => {}
    });
}
