// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! An Exchange server account's calendar read by the window the whole way (#720): the calendar's
//! own job through the host's runner (`ews_runner`, the one the desktop app uses) and
//! `mailcraft_net::https`, to a loopback server that answers with the strict stand-in for Exchange
//! Web Services; the events taken in, shown read only, followed when the server changes them, and a
//! password the server turns down. Nothing here leaves the machine; every name, address and id is
//! invented.

use std::time::Duration;

use mailcraft_engine::Session;
use mailcraft_ews::standin_calendar::Appointment;
use mailcraft_model::{Id, Mailbox};
use mailcraft_ui_egui::{MailApp, Services};
use serde_json::json;

use crate::ews_mail_flow::{ME, NOW, PASSWORD, Server, USER, serve};

const DAY: i64 = 86_400;

/// A window with one Exchange server account on `server`, and the host's own runner for its calendar.
fn window(server: &Server) -> (MailApp, Id) {
    let mut app = MailApp::new(Session::at(Mailbox::with_local_account("", ""), NOW, 0), Services::default());
    app.autosave = false;
    let ctx = egui::Context::default();
    app.services.ews_calendar = Some(Box::new(move |job| crate::ews_runner::run_calendar(job, &ctx)));
    let added = app.execute("account.add", json!({"email": ME, "kind": "exchange", "ews": {"url": server.url, "username": USER}})).unwrap();
    (app, added["id"].as_u64().unwrap())
}

/// The calendar's job at `at` (milliseconds), to its end.
fn read(app: &mut MailApp, at: f64) {
    assert!(app.calendar_tick_at(true, at), "the calendar was due");
    for _ in 0..6_000 {
        app.poll_calendar();
        if !app.calendar_syncing() {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("the job didn't end");
}

fn titles(app: &MailApp, account: Id) -> Vec<String> {
    let mut all: Vec<String> = app.session.mailbox.events.values().filter(|e| e.origin.account == account).map(|e| e.title.clone()).collect();
    all.sort();
    all
}

#[test]
fn the_window_reads_an_exchange_calendar_follows_the_server_and_forgets_a_refused_password() {
    let server = serve();
    server.standin.state().calendar = vec![
        Appointment::new("a-1", "Kickoff", NOW + 3_600, 60),
        Appointment::new("a-2", "Next month", NOW + 40 * DAY, 30),
        Appointment::new("a-3", "Next year", NOW + 400 * DAY, 30),
    ];
    let (mut app, account) = window(&server);

    // Nothing is asked for by itself without a password: the calendar waits.
    assert!(!app.calendar_tick_at(true, 1_000_000.0));
    assert!(server.standin.state().requests.is_empty());

    app.passwords.insert(account, PASSWORD.into());
    read(&mut app, 1_100_000.0);
    // The days on screen and the wide stretch (a month back, a year ahead) in one: what is beyond
    // is not asked for.
    assert_eq!(titles(&app, account), ["Kickoff", "Next month"]);
    let calendar = app.session.mailbox.calendars.iter().find(|c| c.origin.account == account).unwrap();
    assert!(calendar.visible && !calendar.can_edit());
    let kickoff = app.session.mailbox.events.values().find(|e| e.title == "Kickoff").unwrap();
    assert_eq!((kickoff.reminder_minutes, kickoff.show_as.code()), (Some(15), "busy"));
    // Only reading went to the server, signed in with Basic over the one request it was told to
    // (the first of a run goes with no credential, and is answered 401).
    {
        let state = server.standin.state();
        assert!(state.writes.is_empty());
        assert!(state.requests.iter().any(|r| r.operation == "FindItem" && r.status == 200));
        assert!(state.requests.iter().filter(|r| r.status != 200).all(|r| r.status == 401));
    }

    // Changed on the server since: the next read follows it (what is gone is gone, what is new is here).
    {
        let mut state = server.standin.state();
        state.calendar.retain(|a| a.id != "a-1");
        state.calendar.push(Appointment::new("a-4", "Lunch", NOW + 7_200, 45));
    }
    read(&mut app, 1_100_000.0 + 20.0 * 60.0 * 1_000.0);
    assert_eq!(titles(&app, account), ["Lunch", "Next month"]);
    assert!(app.session.mailbox.event_changes.is_empty(), "nothing waits to be sent");

    // A password the server turns down is forgotten, and the calendar leaves what it has as it was.
    app.passwords.insert(account, "a wrong password".into());
    read(&mut app, 1_100_000.0 + 40.0 * 60.0 * 1_000.0);
    assert!(app.ews_secret(account).is_none());
    assert_eq!(titles(&app, account), ["Lunch", "Next month"]);
    assert!(!app.calendar_tick_at(true, 1_100_000.0 + 80.0 * 60.0 * 1_000.0), "not again by itself");
}
