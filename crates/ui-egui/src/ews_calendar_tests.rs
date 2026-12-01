// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! An Exchange server account's calendar in the window: when it is read, with what, what becomes of
//! the answer, and what a refused password or a replaced mailbox does to the job. The host is a
//! fake that keeps the jobs; every name and address is invented.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};

use mailcraft_engine::Session;
use mailcraft_model::remote::{CalendarsDownload, EventsDownload, RemoteCalendar, RemoteEvent};
use mailcraft_model::sync::EwsCalendarResult;
use mailcraft_model::{Id, Mailbox, Rights};
use serde_json::json;

use crate::ews_calendar::EwsCalendarJob;
use crate::{MailApp, Services, now_ms};

/// Wednesday 2026-10-14 16:00 UTC.
const NOW: i64 = 1_791_993_600;
const ME: &str = "ada@example.org";
const PASSWORD: &str = "an invented password";

type Jobs = Arc<Mutex<Vec<(EwsCalendarJob, mpsc::Sender<EwsCalendarResult>)>>>;

fn window() -> (MailApp, Id, Jobs) {
    let mut app = MailApp::new(Session::at(Mailbox::with_local_account("", ""), NOW, 0), Services::default());
    app.autosave = false;
    let jobs = Jobs::default();
    let kept = jobs.clone();
    app.services.ews_calendar = Some(Box::new(move |job| {
        let (tx, rx) = mpsc::channel();
        kept.lock().unwrap().push((job, tx));
        rx
    }));
    let added = app
        .execute("account.add", json!({"email": ME, "kind": "exchange", "ews": {"url": "https://exchange.example.org/EWS/Exchange.asmx", "username": "CORP\\ada"}}))
        .unwrap();
    let account = added["id"].as_u64().unwrap();
    // (The wide stretch is due at start-up; it is not what these look at.)
    app.session.driver.calendar.checked.insert(account, f64::MAX);
    (app, account, jobs)
}

fn answer(account: Id, titles: &[&str]) -> EwsCalendarResult {
    let events = titles
        .iter()
        .enumerate()
        .map(|(n, title)| {
            let start = NOW - 3_600 + 600 * n as i64;
            RemoteEvent { id: format!("e-{n}"), title: (*title).into(), start, end: start + 1_800, ..Default::default() }
        })
        .collect();
    let main = RemoteCalendar { id: "calendar".into(), name: "Calendar".into(), main: true, rights: Rights::Read, ..Default::default() };
    EwsCalendarResult {
        account,
        email: ME.into(),
        events: Some(EventsDownload { account, email: ME.into(), from: NOW - 86_400, to: NOW + 86_400, complete: true, events, ..Default::default() }),
        calendars: Some(CalendarsDownload { account, email: ME.into(), calendars: vec![main], ..Default::default() }),
        ..Default::default()
    }
}

fn titles(app: &MailApp, account: Id) -> Vec<String> {
    let mut all: Vec<String> = app.session.mailbox.events.values().filter(|e| e.origin.account == account).map(|e| e.title.clone()).collect();
    all.sort();
    all
}

#[test]
fn the_calendar_is_read_with_the_password_at_hand_and_its_events_are_shown_read_only() {
    let (mut app, account, jobs) = window();
    let t0 = now_ms();
    // Nothing is asked for by itself: with no password at hand, the calendar waits.
    assert!(!app.calendar_tick_at(true, t0));
    assert!(jobs.lock().unwrap().is_empty() && !app.calendar_syncing());

    app.passwords.insert(account, PASSWORD.into());
    assert!(app.calendar_tick_at(true, t0 + 1_000.0));
    assert!(app.calendar_syncing());
    // One job at a time.
    assert!(!app.calendar_tick_at(true, t0 + 2_000.0));
    {
        let held = jobs.lock().unwrap();
        let [(job, _)] = held.as_slice() else { panic!("one job") };
        assert_eq!((job.secret.as_str(), job.request.account, job.request.email.as_str()), (PASSWORD, account, ME));
        assert!(job.request.from < job.request.to && !job.cancel.load(Ordering::Relaxed));
    }

    let (_, tx) = jobs.lock().unwrap().pop().unwrap();
    tx.send(answer(account, &["Budget review", "Standup"])).unwrap();
    app.poll_calendar();
    assert!(!app.calendar_syncing());
    assert_eq!(titles(&app, account), ["Budget review", "Standup"]);
    let calendar = app.session.mailbox.calendars.iter().find(|c| c.origin.account == account).unwrap();
    assert!(calendar.visible && !calendar.can_edit());
    // Nothing is sent to the server.
    assert!(app.session.mailbox.event_changes.is_empty());
}

#[test]
fn a_password_the_server_turns_down_is_forgotten_and_the_calendar_waits_for_the_next_send_receive() {
    let (mut app, account, jobs) = window();
    app.passwords.insert(account, PASSWORD.into());
    let t0 = now_ms();
    assert!(app.calendar_tick_at(true, t0));
    let (_, tx) = jobs.lock().unwrap().pop().unwrap();
    tx.send(EwsCalendarResult { account, email: ME.into(), auth_refused: true, ..Default::default() }).unwrap();
    app.poll_calendar();
    assert!(app.ews_secret(account).is_none(), "the password the server refused is not kept");
    // Not again by itself, and the owner is not asked for a password from here.
    assert!(!app.calendar_tick_at(true, t0 + 3_600_000.0));
    assert!(jobs.lock().unwrap().is_empty() && app.dialog.is_none());
}

#[test]
fn a_certificate_that_needs_the_owners_say_stops_the_calendar_until_the_owner_has_given_it() {
    let (mut app, account, jobs) = window();
    app.passwords.insert(account, PASSWORD.into());
    let t0 = now_ms();
    assert!(app.calendar_tick_at(true, t0));
    let (_, tx) = jobs.lock().unwrap().pop().unwrap();
    tx.send(EwsCalendarResult { account, email: ME.into(), untrusted: "ab:cd".into(), ..Default::default() }).unwrap();
    app.poll_calendar();
    assert!(app.ews_certificate.values().any(|print| print == "ab:cd"));
    assert!(!app.calendar_tick_at(true, t0 + 3_600_000.0));
}

#[test]
fn an_answer_for_another_account_is_nobodys_and_a_replaced_mailbox_calls_the_job_off() {
    let (mut app, account, jobs) = window();
    app.passwords.insert(account, PASSWORD.into());
    let t0 = now_ms();
    assert!(app.calendar_tick_at(true, t0));
    let (job, tx) = jobs.lock().unwrap().pop().unwrap();
    // Another account's answer is let go of whole.
    tx.send(answer(account + 1, &["Not mine"])).unwrap();
    app.poll_calendar();
    assert!(titles(&app, account).is_empty() && titles(&app, account + 1).is_empty());

    // A job under way when another mailbox takes the place of this one is called off.
    app.passwords.insert(account, PASSWORD.into());
    assert!(app.calendar_tick_at(true, t0 + 3_600_000.0));
    let (second, _tx) = jobs.lock().unwrap().pop().unwrap();
    assert!(!second.cancel.load(Ordering::Relaxed));
    app.forget_calendar_jobs();
    assert!(second.cancel.load(Ordering::Relaxed) && !app.calendar_syncing());
    drop(job);
}
