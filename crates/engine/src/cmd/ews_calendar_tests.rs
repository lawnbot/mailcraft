// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! The calendar of an Exchange server account, as the engine works out what a host should read and
//! takes in what it brings back, with results made by hand. (Against `mailcraft-ews`'s stand-in:
//! `apps/mailcraft/src/ews_calendar_flow.rs`.)

use mailcraft_model::remote::{CalendarsDownload, EventsDownload, RemoteCalendar, RemoteEvent};
use mailcraft_model::{Id, Rights};
use serde_json::json;

use super::ews_mail::ews_calendar_request;
use crate::Session;
use crate::sync_driver::{Busy, CalendarCame, CalendarFacts};

const NOW: i64 = 1_791_993_600;
const ME: &str = "ada@example.org";
const URL: &str = "https://exchange.example.org/EWS/Exchange.asmx";

fn session() -> (Session, Id) {
    let mut s = Session::at(mailcraft_model::Mailbox::with_local_account("", ""), NOW, 0);
    let added = s.run("account.add", &json!({"email": ME, "kind": "exchange", "ews": {"url": URL, "username": "CORP\\ada"}})).unwrap();
    (s, added["id"].as_u64().unwrap())
}

fn read(account: Id) -> (EventsDownload, CalendarsDownload) {
    let event = |id: &str, title: &str, start: i64| RemoteEvent { id: id.into(), title: title.into(), start, end: start + 3_600, ..Default::default() };
    let events = EventsDownload {
        account,
        email: ME.into(),
        from: NOW - 86_400,
        to: NOW + 7 * 86_400,
        complete: true,
        events: vec![event("a-1", "Budget review", NOW + 3_600), event("a-2", "Standup", NOW + 7_200)],
        ..Default::default()
    };
    let main = RemoteCalendar { id: "calendar".into(), name: "Calendar".into(), main: true, rights: Rights::Read, ..Default::default() };
    (events, CalendarsDownload { account, email: ME.into(), complete: false, calendars: vec![main], ..Default::default() })
}

#[test]
fn an_exchange_server_account_has_its_calendar_read_and_nothing_else_does() {
    let (s, account) = session();
    assert_eq!(s.exchange_calendar_accounts(), vec![account]);
    assert_eq!(s.calendar_accounts(), vec![account]);
    // (Neither the mailbox's own account nor a Microsoft account's calendar is read this way.)
    assert!(s.microsoft_calendar_accounts().is_empty());

    let request = ews_calendar_request(&s, account, NOW - 100, NOW + 100).unwrap();
    assert_eq!((request.account, request.email.as_str(), request.url.as_str(), request.username.as_str()), (account, ME, URL, "CORP\\ada"));
    assert_eq!((request.from, request.to), (NOW - 100, NOW + 100));
    // No password anywhere in it or in how it is written out.
    assert!(!format!("{request:?}").contains("exchange.example.org"));

    let local = s.mailbox.default_account().map(|a| a.id).filter(|id| *id != account);
    if let Some(local) = local {
        assert!(ews_calendar_request(&s, local, 0, 1).is_err());
    }
    assert!(ews_calendar_request(&s, 9_999, 0, 1).is_err());
}

#[test]
fn the_calendar_comes_due_for_an_exchange_server_account() {
    let (mut s, account) = session();
    let facts = CalendarFacts { focused: true, backstage: false, reachable: true, busy: Busy::default() };
    let look = s.calendar_due(&facts, 1_000_000.0);
    assert_eq!(look.plans.iter().map(|p| p.account).collect::<Vec<_>>(), vec![account]);
    let plan = &look.plans[0];
    // Nothing waits to go up: what comes from an Exchange server is read, never sent back.
    assert!(!plan.push && plan.changes.is_none());
    assert!(plan.window.0 < plan.window.1);
}

#[test]
fn what_the_server_has_is_shown_and_can_only_be_read_here() {
    let (mut s, account) = session();
    let (events, calendars) = read(account);
    let came = CalendarCame { events: Some(&events), calendars: Some(&calendars), ..Default::default() };
    let taken = s.calendar_answered(account, false, 1_000.0, 2_000.0, &came);
    assert!(taken.taken && taken.errors.is_empty(), "{taken:?}");

    let calendar = s.mailbox.calendars.iter().find(|c| c.origin.account == account).cloned().unwrap();
    assert!(calendar.visible && !calendar.can_edit(), "the account's calendar is shown and read only");
    let ours: Vec<&str> = s.mailbox.events.values().filter(|e| e.origin.account == account).map(|e| e.title.as_str()).collect();
    assert_eq!(ours.len(), 2);
    assert!(ours.contains(&"Budget review") && ours.contains(&"Standup"));

    // Nothing the owner does here goes to a server that is not written to: it is refused, and
    // says why, with nothing waiting.
    let event = s.mailbox.events.values().find(|e| e.title == "Standup").cloned().unwrap();
    for (command, params) in [
        ("calendar.edit", json!({"id": event.id, "title": "Changed"})),
        ("calendar.delete", json!({"id": event.id})),
        ("calendar.new", json!({"title": "New", "calendar": calendar.id, "start": "2026-10-14T10:00", "end": "2026-10-14T11:00"})),
    ] {
        let said = s.run(command, &params).unwrap_err().to_string();
        assert!(said.contains("Exchange server"), "{command}: {said}");
    }
    assert!(s.mailbox.event_changes.is_empty());

    // The next read takes away what the server no longer has, and brings what is new.
    let (mut events, calendars) = read(account);
    events.events.retain(|e| e.id != "a-1");
    events.events.push(RemoteEvent { id: "a-3".into(), title: "Lunch".into(), start: NOW + 10_800, end: NOW + 14_400, ..Default::default() });
    let came = CalendarCame { events: Some(&events), calendars: Some(&calendars), ..Default::default() };
    s.calendar_answered(account, false, 3_000.0, 4_000.0, &came);
    let mut titles: Vec<&str> = s.mailbox.events.values().filter(|e| e.origin.account == account).map(|e| e.title.as_str()).collect();
    titles.sort_unstable();
    assert_eq!(titles, ["Lunch", "Standup"]);
}
