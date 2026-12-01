// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! An Exchange server account's calendar against the strict stand-in: the request for a view, the
//! events it brings, a view that is cut short, a server that lacks properties, a refused
//! sign-in, and hostile answers.

use std::sync::atomic::AtomicBool;

use mailcraft_model::remote::RemoteEventKind;
use mailcraft_model::sync::{EwsCalendarRequest, EwsCalendarResult};
use mailcraft_model::{Response, Rights, ShowAs};

use crate::standin::{AUTHORIZATION, Hostile, StandIn, block_on};
use crate::standin_calendar::Appointment;
use crate::*;

const URL: &str = "https://mail.example.org/EWS/Exchange.asmx";
/// Wednesday 2026-10-14 09:00 UTC.
const NINE: i64 = 1_791_993_600 - 7 * 3_600;
const DAY: i64 = 86_400;

fn client() -> Client {
    Client::new(URL, Secret::new(AUTHORIZATION)).unwrap()
}

fn request(from: i64, to: i64) -> EwsCalendarRequest {
    EwsCalendarRequest { account: 7, email: "ada@example.org".into(), url: URL.into(), from, to, ..Default::default() }
}

fn read(standin: &StandIn, request: &EwsCalendarRequest) -> EwsCalendarResult {
    read_as(&client(), standin, request)
}

fn read_as(client: &Client, standin: &StandIn, request: &EwsCalendarRequest) -> EwsCalendarResult {
    block_on(sync_calendar(client, standin, request, &AtomicBool::new(false), &mut |_| true)).unwrap()
}

fn titles(result: &EwsCalendarResult) -> Vec<String> {
    result.events.as_ref().unwrap().events.iter().map(|e| e.title.clone()).collect()
}

#[test]
fn the_request_is_a_calendar_view_of_the_calendar_folder_and_holds_to_the_schema() {
    let text = FindCalendarView::new(NINE, NINE + DAY, CalendarShape::Full).element().write();
    assert!(text.starts_with("<m:FindItem Traversal=\"Shallow\">"), "{text}");
    assert!(text.contains("<t:BaseShape>IdOnly</t:BaseShape>") && text.contains("FieldURI=\"calendar:Start\""));
    assert!(text.contains("<m:CalendarView MaxEntriesReturned=\"1000\" StartDate=\"2026-10-14T09:00:00Z\" EndDate=\"2026-10-15T09:00:00Z\"/>"));
    assert!(text.ends_with("<m:ParentFolderIds><t:DistinguishedFolderId Id=\"calendar\"/></m:ParentFolderIds></m:FindItem>"));
    // Two years is the longest a view may be: more is cut short.
    let long = FindCalendarView::new(NINE, NINE + 3_000 * DAY, CalendarShape::Lean).element().write();
    assert!(!long.contains("EndDate=\"2034"), "{long}");
}

#[test]
fn a_stretch_comes_down_as_events_with_what_each_says_of_itself() {
    let standin = StandIn::new();
    {
        let mut s = standin.state();
        let mut meeting = Appointment::new("a-1", "Budget review", NINE, 60);
        meeting.location = "Room 4".into();
        meeting.my_response = "Accept".into();
        meeting.organizer = ("Zoe Example".into(), "zoe@example.org".into());
        meeting.attendees = vec![
            ("Ada Example".into(), "ada@example.org".into(), "Accept".into(), false),
            ("Max Example".into(), "max@example.org".into(), "Unknown".into(), true),
        ];
        meeting.categories = vec!["Finance".into()];
        let mut holiday = Appointment::new("a-2", "Day off", NINE - 9 * 3_600 - 2 * 3_600, 24 * 60);
        (holiday.all_day, holiday.reminder, holiday.free_busy) = (true, None, "Free".into());
        let mut secret = Appointment::new("a-3", "Private thing", NINE + 2 * 3_600, 30);
        (secret.sensitivity, secret.cancelled, secret.free_busy) = ("Private".into(), true, "OOF".into());
        let mut weekly = Appointment::new("a-4", "Standup", NINE + 3_600, 15);
        weekly.kind = "Occurrence".into();
        let mut master = Appointment::new("a-5", "Standup", NINE - 30 * DAY, 15);
        master.kind = "RecurringMaster".into();
        let later = Appointment::new("a-6", "Next month", NINE + 40 * DAY, 15);
        s.calendar = vec![later, secret, master, meeting, weekly, holiday];
    }
    let result = read(&standin, &request(NINE - DAY, NINE + 7 * DAY));
    assert!(result.errors.is_empty() && !result.auth_refused, "{result:?}");
    let download = result.events.as_ref().unwrap();
    assert_eq!((download.account, download.email.as_str(), download.complete, download.has_categories), (7, "ada@example.org", true, true));
    // In the order they start; no series master, nothing outside the stretch.
    assert_eq!(titles(&result), ["Day off", "Budget review", "Standup", "Private thing"]);

    let by = |id: &str| download.events.iter().find(|e| e.id == id).unwrap();
    let budget = by("a-1");
    assert_eq!((budget.start, budget.end, budget.location.as_str()), (NINE, NINE + 3_600, "Room 4"));
    assert_eq!(budget.start_zone, "W. Europe Standard Time");
    assert_eq!((budget.response, budget.is_organizer, budget.show_as), (Response::Accepted, Some(false), ShowAs::Busy));
    assert_eq!(budget.organizer.as_ref().map(|o| o.email.as_str()), Some("zoe@example.org"));
    assert_eq!(budget.attendees.len(), 2);
    assert!(!budget.attendees[0].optional && budget.attendees[0].response == Response::Accepted);
    assert!(budget.attendees[1].optional && budget.attendees[1].response == Response::None);
    assert_eq!((budget.reminder_minutes, budget.categories.as_slice(), budget.kind), (Some(15), ["Finance".to_owned()].as_slice(), RemoteEventKind::Single));
    assert!(budget.modified > 0 && budget.uid == "uid-of-a-1" && !budget.change_key.is_empty());

    let day_off = by("a-2");
    assert!(day_off.all_day && day_off.reminder_minutes.is_none() && day_off.show_as == ShowAs::Free);
    let private = by("a-3");
    assert!(private.private && private.cancelled && private.show_as == ShowAs::OutOfOffice && private.is_organizer == Some(true));
    // An occurrence of a series is an event of its own, and has not the series' UID to be told by.
    assert!(by("a-4").uid.is_empty());

    // The calendar they are in: the account's main one, which it may only read.
    let calendars = result.calendars.as_ref().unwrap();
    let [main] = calendars.calendars.as_slice() else { panic!("{calendars:?}") };
    assert!(main.main && main.rights == Rights::Read && !main.name.is_empty() && !calendars.complete);
    // Reading changed nothing.
    assert!(standin.state().writes.is_empty());
}

#[test]
fn a_stretch_of_more_items_than_a_view_holds_is_read_in_several_views() {
    let standin = StandIn::new();
    {
        let mut s = standin.state();
        s.calendar_view_max = 3;
        s.calendar = (0..8).map(|n| Appointment::new(&format!("m-{n}"), &format!("Item {n}"), NINE + n * 600, 5)).collect();
        // Two that start together, across a view's end.
        s.calendar.push(Appointment::new("m-8", "Item 8", NINE + 7 * 600, 5));
    }
    let result = read(&standin, &request(NINE - DAY, NINE + DAY));
    let download = result.events.as_ref().unwrap();
    assert!(download.complete, "{result:?}");
    assert_eq!(download.events.len(), 9);
    let mut ids: Vec<&str> = download.events.iter().map(|e| e.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 9, "an item that came twice is kept once");
    assert!(standin.state().requests.iter().filter(|r| r.operation == "FindItem").count() > 2);
}

#[test]
fn more_items_that_start_together_than_a_view_holds_are_said_not_to_be_all_of_it() {
    let standin = StandIn::new();
    {
        let mut s = standin.state();
        s.calendar_view_max = 2;
        s.calendar = (0..5).map(|n| Appointment::new(&format!("t-{n}"), "Together", NINE, 30)).collect();
    }
    let result = read(&standin, &request(NINE - DAY, NINE + DAY));
    let download = result.events.as_ref().unwrap();
    assert!(!download.complete, "nothing is taken away for what couldn't be read");
    assert_eq!(download.events.len(), 2);
}

#[test]
fn a_server_without_the_newer_properties_is_asked_for_the_rest() {
    let standin = StandIn::new();
    {
        let mut s = standin.state();
        s.lacks_calendar_properties = true;
        let mut meeting = Appointment::new("o-1", "Planning", NINE, 45);
        meeting.attendees = vec![("Max Example".into(), "max@example.org".into(), "Accept".into(), false)];
        s.calendar = vec![meeting];
    }
    let result = read(&standin, &request(NINE - DAY, NINE + DAY));
    assert!(result.errors.is_empty(), "{result:?}");
    let event = &result.events.as_ref().unwrap().events[0];
    assert_eq!((event.title.as_str(), event.start, event.end), ("Planning", NINE, NINE + 45 * 60));
    // What the older schema hasn't is not made up.
    assert!(event.attendees.is_empty() && event.start_zone.is_empty() && event.response == Response::None && event.is_organizer.is_none());
    let operations: Vec<_> = standin.state().requests.iter().map(|r| r.code.clone()).collect();
    assert_eq!(operations, ["ErrorInvalidPropertyRequest", "NoError"]);
}

#[test]
fn a_server_older_than_2013_is_spoken_to_in_its_own_version() {
    let standin = StandIn::new();
    {
        let mut s = standin.state();
        s.exchange2010 = true;
        s.calendar = vec![Appointment::new("e-1", "Old server", NINE, 30)];
    }
    let result = read(&standin, &request(NINE - DAY, NINE + DAY));
    assert_eq!(titles(&result), ["Old server"]);
    assert_eq!(standin.state().versions.last().map(String::as_str), Some("Exchange2010_SP2"));
}

#[test]
fn a_view_that_cannot_be_had_says_why_and_brings_no_events() {
    let standin = StandIn::new();
    // The password is turned down.
    let wrong = Client::new(URL, Secret::new("Basic d3Jvbmc6d3Jvbmc=")).unwrap();
    let result = read_as(&wrong, &standin, &request(NINE, NINE + DAY));
    assert!(result.auth_refused && result.events.is_none() && result.errors.is_empty(), "{result:?}");
    // The organisation doesn't allow the service.
    standin.state().blocked = Some(crate::standin::DISABLED.into());
    let result = read(&standin, &request(NINE, NINE + DAY));
    assert!(result.events.is_none() && !result.errors.is_empty(), "{result:?}");
    // An empty stretch asks nothing.
    let asked = standin.state().requests.len();
    let result = read(&standin, &request(NINE, NINE));
    assert!(result.events.is_none() && !result.errors.is_empty());
    assert_eq!(standin.state().requests.len(), asked);
}

#[test]
fn a_busy_server_is_waited_for_and_asked_again() {
    let standin = StandIn::new();
    {
        let mut s = standin.state();
        s.busy = (2, 1_500);
        s.calendar = vec![Appointment::new("b-1", "After the wait", NINE, 30)];
    }
    let mut waits = Vec::new();
    let result = block_on(sync_calendar(&client(), &standin, &request(NINE - DAY, NINE + DAY), &AtomicBool::new(false), &mut |ms| {
        waits.push(ms);
        true
    }))
    .unwrap();
    assert_eq!(titles(&result), ["After the wait"]);
    assert_eq!(waits, [1_500, 1_500]);
}

#[test]
fn hostile_answers_give_a_line_of_trouble_and_never_events() {
    for how in [Hostile::Dtd, Hostile::CutShort, Hostile::NotXml, Hostile::Deep, Hostile::Fault, Hostile::BadItems] {
        let standin = StandIn::new();
        {
            let mut s = standin.state();
            s.calendar = vec![Appointment::new("h-1", "Fine", NINE, 30)];
            s.hostile = Some(how);
        }
        let result = read(&standin, &request(NINE - DAY, NINE + DAY));
        if how == Hostile::BadItems {
            // (Items that aren't ones are passed over, the rest of the answer read.)
            assert!(result.errors.is_empty());
            continue;
        }
        assert!(result.events.is_none() && !result.errors.is_empty(), "{how:?}: {result:?}");
        assert!(result.errors.iter().all(|line| !line.contains("example.org") && !line.contains("Fine")), "{how:?}");
    }
}

#[test]
fn an_item_without_a_start_or_an_id_is_passed_over_and_titles_are_one_line() {
    let reply = |items: &str| {
        let body = format!(
            "<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body>\
             <m:FindItemResponse xmlns:m=\"{MESSAGES}\" xmlns:t=\"{TYPES}\"><m:ResponseMessages>\
             <m:FindItemResponseMessage ResponseClass=\"Success\"><m:ResponseCode>NoError</m:ResponseCode>\
             <m:RootFolder IncludesLastItemInRange=\"true\"><t:Items>{items}</t:Items></m:RootFolder>\
             </m:FindItemResponseMessage></m:ResponseMessages></m:FindItemResponse></s:Body></s:Envelope>",
            MESSAGES = crate::soap::MESSAGES,
            TYPES = crate::soap::TYPES,
        );
        Reply::parse(body.as_bytes()).unwrap()
    };
    let view = FindCalendarView::new(NINE, NINE + DAY, CalendarShape::Full);
    let page = view
        .answer(&reply(
            "<t:CalendarItem><t:ItemId Id=\"ok\"/><t:Subject>Two\nlines\u{7} here</t:Subject><t:Start>2026-10-14T09:00:00Z</t:Start></t:CalendarItem>\
             <t:CalendarItem><t:ItemId Id=\"no-start\"/><t:Subject>x</t:Subject></t:CalendarItem>\
             <t:CalendarItem><t:Subject>no id</t:Subject><t:Start>2026-10-14T09:00:00Z</t:Start></t:CalendarItem>\
             <t:CalendarItem><t:ItemId Id=\"junk\"/><t:Start>not a time</t:Start></t:CalendarItem>",
        ))
        .unwrap();
    assert_eq!((page.events.len(), page.skipped, page.last), (1, 3, true));
    let event = &page.events[0];
    assert_eq!(event.title, "Two lines here");
    // No end says it is as long as nothing.
    assert_eq!(event.end, event.start);
}
