// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! The appointments and meetings of an Exchange server account's calendar: `FindItem` with a
//! `CalendarView` ([MS-OXWSCORE], and the walk-through "Get appointments and meetings by using
//! EWS in Exchange" on Microsoft Learn), over the folder `calendar`.
//!
//! A calendar view lists what happens in a stretch: a single appointment, and each occurrence
//! of a series (and each occurrence that was changed on its own) as an item of its own, with
//! its own id, so that a series is never read as a rule here. Every item is an event of its own
//! in the mailbox, as an occurrence read from Microsoft Graph without its series is. The series'
//! masters are not part of a view; one that a server lists all the same is left out.
//!
//! **Read only.** Nothing is changed on the server: the calendar is shown to the owner with the
//! rights to read it, and what the owner can't change here is not sent back (a later step).
//!
//! **What a server lacks is left out**: a server that doesn't know a property of [`CalendarShape::Full`]
//! (`ErrorInvalidPropertyRequest`, or a schema fault from a server answering in a version older
//! than Exchange 2013's) is asked again for [`CalendarShape::Lean`], for the rest of the run.
//!
//! **A view is at most so many items** ([`MAX_VIEW`], the service's own limit): when a stretch
//! holds more, the next view starts at the last start that came, and an item that comes twice
//! is kept once. A run that can't tell it has it all says so and takes away nothing.
//!
//! Everything a server sends is hostile: titles are one line, lists and texts are capped, an
//! item without an id or a start that can be read is passed over, and no request or line of
//! trouble names a person, an address or a title.

use std::collections::HashSet;

use mailcraft_model::remote::{CalendarsDownload, EventsDownload, MAX_EVENTS, RemoteCalendar, RemoteEvent};
use mailcraft_model::sync::{EwsCalendarRequest, EwsCalendarResult};
use mailcraft_model::{Address, Attendee, Response, Rights, ShowAs};
use mailcraft_time::{DateTime, Timestamp};
use std::sync::atomic::AtomicBool;

use crate::client::Client;
use crate::error::{Error, ResponseCode};
use crate::folder::valid_id;
use crate::http::HttpExchange;
use crate::items::{flag, line, mailbox, time};
use crate::reply::Reply;
use crate::run::{Asked, Run, Stop};
use crate::soap::{Element, MESSAGES, TYPES};
use crate::xml::Node;

/// Most items one view returns (the service's own limit).
pub const MAX_VIEW: u32 = 1_000;
/// The longest stretch one view may cover: the service refuses more than two years, with
/// `ErrorCalendarDurationIsTooLong`.
pub const MAX_SPAN: i64 = 700 * mailcraft_time::DAY;
/// Most views one read makes: a stretch of more than this many full views is left incomplete.
const MAX_VIEWS: usize = 40;
const MAX_TITLE: usize = 998;
const MAX_PLACE: usize = 500;
const MAX_ZONE: usize = 64;
const MAX_PEOPLE: usize = 200;
const MAX_CATEGORIES: usize = 50;
const MAX_CATEGORY: usize = 255;
/// The name `calendar` has in the mailbox, as the account's main calendar is listed.
const CALENDAR: &str = "Calendar";
/// What the account's main calendar is called to the server: the folder it is asked for by.
const MAIN: &str = "calendar";

/// Which properties a view asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalendarShape {
    /// What an event shows: when, where, who, how it is answered and whether it is private.
    Full,
    /// Only what every server's schema has: when, where, who organizes it.
    Lean,
}

/// What `Full` asks for besides the item's id.
const FULL: [&str; 20] = [
    "item:Subject",
    "item:Sensitivity",
    "item:Categories",
    "item:ReminderIsSet",
    "item:ReminderMinutesBeforeStart",
    "item:LastModifiedTime",
    "calendar:UID",
    "calendar:Start",
    "calendar:End",
    "calendar:IsAllDayEvent",
    "calendar:LegacyFreeBusyStatus",
    "calendar:Location",
    "calendar:IsCancelled",
    "calendar:CalendarItemType",
    "calendar:MyResponseType",
    "calendar:Organizer",
    "calendar:RequiredAttendees",
    "calendar:OptionalAttendees",
    "calendar:StartTimeZone",
    "calendar:EndTimeZone",
];

/// What `Lean` asks for: the properties of Exchange 2007's calendar item that carry no zone.
const LEAN: [&str; 10] = [
    "item:Subject",
    "item:Categories",
    "calendar:Start",
    "calendar:End",
    "calendar:IsAllDayEvent",
    "calendar:LegacyFreeBusyStatus",
    "calendar:Location",
    "calendar:IsCancelled",
    "calendar:CalendarItemType",
    "calendar:Organizer",
];

/// One page of a calendar's events, as one `FindItem` with a `CalendarView` gave it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CalendarPage {
    /// The events, in the server's order.
    pub events: Vec<RemoteEvent>,
    /// The view includes the last item of the stretch.
    pub last: bool,
    /// Items that were passed over: no id, or no start that can be read, or a series' master.
    pub skipped: usize,
}

/// The request `FindItem` over the calendar, for the items that happen in a stretch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindCalendarView {
    from: Timestamp,
    to: Timestamp,
    shape: CalendarShape,
}

impl FindCalendarView {
    /// The view of the stretch from `from` up to `to` (Unix seconds), as `shape` says. A stretch
    /// longer than [`MAX_SPAN`] is cut short.
    pub fn new(from: Timestamp, to: Timestamp, shape: CalendarShape) -> Self {
        Self { from, to: to.min(from.saturating_add(MAX_SPAN)), shape }
    }

    /// The operation as the schema has it: `ItemShape` (the id and what [`CalendarShape`] says),
    /// the `CalendarView` and the `ParentFolderIds` of the folder `calendar`.
    pub fn element(&self) -> Element {
        let properties = match self.shape {
            CalendarShape::Full => FULL.as_slice(),
            CalendarShape::Lean => LEAN.as_slice(),
        };
        let extra = properties.iter().fold(Element::new("t:AdditionalProperties"), |all, name| all.child(Element::new("t:FieldURI").attr("FieldURI", name)));
        let shape = Element::new("m:ItemShape").child(Element::new("t:BaseShape").text("IdOnly")).child(extra);
        let view = Element::new("m:CalendarView")
            .attr("MaxEntriesReturned", &MAX_VIEW.to_string())
            .attr("StartDate", &instant(self.from))
            .attr("EndDate", &instant(self.to));
        let folders = Element::new("m:ParentFolderIds").child(Element::new("t:DistinguishedFolderId").attr("Id", MAIN));
        Element::new("m:FindItem").attr("Traversal", "Shallow").child(shape).child(view).child(folders)
    }

    /// The events of the answer. Every one that has an id and a start is taken in, up to what the
    /// model takes ([`MAX_EVENTS`]); a refusal is [`Error::Server`], a busy server [`Error::Busy`].
    pub fn answer(&self, reply: &Reply) -> Result<CalendarPage, Error> {
        let messages = reply.messages("FindItem")?;
        let [message] = messages.as_slice() else { return Err(Error::Unexpected) };
        let node = message.ok()?;
        let root = node.child_in(MESSAGES, "RootFolder").ok_or(Error::Unexpected)?;
        // (An `xs:boolean`: "0" is false as well. A server that says nothing gave all there is.)
        let last = !matches!(root.attribute("IncludesLastItemInRange").map(str::trim), Some("false" | "0"));
        let mut page = CalendarPage { last, ..CalendarPage::default() };
        let Some(items) = root.child_in(TYPES, "Items") else { return Ok(page) };
        for item in items.children.iter().filter(|item| item.is(TYPES, "CalendarItem")) {
            if page.events.len() >= MAX_EVENTS {
                page.last = false;
                break;
            }
            match read_event(item) {
                Some(event) => page.events.push(event),
                None => page.skipped = page.skipped.saturating_add(1),
            }
        }
        Ok(page)
    }
}

/// An instant as the schema's `xs:dateTime` in UTC (`2026-10-14T09:30:00Z`).
fn instant(at: Timestamp) -> String {
    format!("{}Z", DateTime::from_timestamp(at, 0).iso())
}

/// The event in a `CalendarItem`, when it has an id and a start that can be read.
fn read_event(item: &Node) -> Option<RemoteEvent> {
    let id_node = item.child_in(TYPES, "ItemId")?;
    let id = id_node.attribute("Id").filter(|id| valid_id(id))?;
    let change_key = id_node.attribute("ChangeKey").filter(|key| valid_id(key)).unwrap_or_default();
    let text = |name: &str| item.child_in(TYPES, name).map_or("", |n| n.text.trim());
    let kind = text("CalendarItemType");
    if kind == "RecurringMaster" {
        return None;
    }
    let start = item.child_in(TYPES, "Start").and_then(|n| mailcraft_time::iso_to_timestamp(n.text.trim(), 0))?;
    let end = Some(time(item, "End")).filter(|end| *end != 0).unwrap_or(start).max(start);
    let zone = |name: &str| {
        let node = item.child_in(TYPES, name);
        let named = node.and_then(|n| n.attribute("Id")).filter(|id| !id.trim().is_empty()).or_else(|| node.and_then(|n| n.attribute("Name")));
        line(named.unwrap_or_default(), MAX_ZONE)
    };
    let response = match text("MyResponseType") {
        "Accept" => Response::Accepted,
        "Tentative" => Response::Tentative,
        "Decline" => Response::Declined,
        _ => Response::None,
    };
    let is_organizer = match text("MyResponseType") {
        "Organizer" => Some(true),
        "Accept" | "Tentative" | "Decline" | "NoResponseReceived" => Some(false),
        _ => None,
    };
    let show_as = match text("LegacyFreeBusyStatus") {
        "Free" => ShowAs::Free,
        "Tentative" => ShowAs::Tentative,
        "OOF" => ShowAs::OutOfOffice,
        "WorkingElsewhere" => ShowAs::WorkingElsewhere,
        _ => ShowAs::Busy,
    };
    let reminder_minutes = if flag(item, "ReminderIsSet") { text("ReminderMinutesBeforeStart").parse::<u32>().ok() } else { None };
    let mut attendees = people(item, "RequiredAttendees", false);
    attendees.extend(people(item, "OptionalAttendees", true));
    let categories = item
        .child_in(TYPES, "Categories")
        .map(|all| all.children.iter().take(MAX_CATEGORIES).map(|name| line(&name.text, MAX_CATEGORY)).filter(|name| !name.is_empty()).collect())
        .unwrap_or_default();
    // (An occurrence has the series' UID, which no other occurrence of it may be told apart by.)
    let uid = if kind == "Occurrence" || kind == "Exception" { String::new() } else { line(text("UID"), MAX_UID) };
    Some(RemoteEvent {
        id: id.to_owned(),
        change_key: change_key.to_owned(),
        uid,
        title: line(text("Subject"), MAX_TITLE),
        location: line(text("Location"), MAX_PLACE),
        start,
        end,
        all_day: flag(item, "IsAllDayEvent"),
        start_zone: zone("StartTimeZone"),
        end_zone: zone("EndTimeZone"),
        organizer: item.child_in(TYPES, "Organizer").and_then(|organizer| organizer.child_in(TYPES, "Mailbox")).and_then(mailbox),
        attendees,
        response,
        show_as,
        private: text("Sensitivity") == "Private",
        cancelled: flag(item, "IsCancelled"),
        reminder_minutes,
        modified: time(item, "LastModifiedTime"),
        is_organizer,
        categories,
        ..RemoteEvent::default()
    })
}

/// The longest `UID` kept.
const MAX_UID: usize = 512;

/// The people of a list of attendees (`RequiredAttendees`, `OptionalAttendees`), with how each
/// answered. One with no name and no address is passed over.
fn people(item: &Node, name: &str, optional: bool) -> Vec<Attendee> {
    let Some(list) = item.child_in(TYPES, name) else { return Vec::new() };
    let one = |attendee: &Node| {
        let address: Address = attendee.child_in(TYPES, "Mailbox").and_then(mailbox)?;
        let response = match attendee.child_in(TYPES, "ResponseType").map_or("", |n| n.text.trim()) {
            "Accept" => Response::Accepted,
            "Tentative" => Response::Tentative,
            "Decline" => Response::Declined,
            _ => Response::None,
        };
        Some(Attendee { address, optional, response })
    };
    list.children.iter().filter(|attendee| attendee.is(TYPES, "Attendee")).take(MAX_PEOPLE).filter_map(one).collect()
}

/// Whether a code says the server doesn't know a property that was asked for.
fn lacks_property(code: &ResponseCode, client: &Client) -> bool {
    match code {
        ResponseCode::InvalidPropertyRequest | ResponseCode::InvalidPropertyForOperation => true,
        // (A schema fault is read as a missing property only from a server older than Exchange
        // 2013: a newer one's has another cause, and isn't hidden by asking for less.)
        ResponseCode::SchemaValidation => !client.version().has_preview(),
        _ => false,
    }
}

/// Reads the account's main calendar in the stretch `request` names: the events and the calendar
/// they are in, as a [`EwsCalendarResult`] says them. `cancel` is read before every request, and
/// `wait` is as for [`crate::sync_mail`]. It never fails as a whole: a read that couldn't be done
/// comes back without events, with a line of why.
pub async fn sync_calendar<E: HttpExchange>(
    client: &Client,
    exchange: &E,
    request: &EwsCalendarRequest,
    cancel: &AtomicBool,
    wait: &mut dyn FnMut(u32) -> bool,
) -> EwsCalendarResult {
    let mut run = Run::new(client, exchange, cancel, wait);
    let email = request.email.trim().to_owned();
    let mut out = EwsCalendarResult { account: request.account, email: email.clone(), ..EwsCalendarResult::default() };
    let to = request.to.min(request.from.saturating_add(MAX_SPAN));
    if to <= request.from {
        out.errors.push("The stretch of the calendar to read is empty".to_owned());
        return out;
    }
    let mut shape = CalendarShape::Full;
    let mut events: Vec<RemoteEvent> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let (mut at, mut complete, mut views) = (request.from, true, 0usize);
    loop {
        views = views.saturating_add(1);
        if views > MAX_VIEWS {
            complete = false;
            break;
        }
        let view = FindCalendarView::new(at, to, shape);
        match run.ask(&view.element(), &|reply| view.answer(reply)).await {
            Ok(page) => {
                let before = events.len();
                let mut latest = at;
                for event in page.events {
                    latest = latest.max(event.start);
                    if seen.insert(event.id.clone()) {
                        events.push(event);
                    }
                }
                if page.last {
                    break;
                }
                // The next view starts where this one's last item does; one that brings nothing
                // new (more items start at one moment than a view holds) can't go on.
                if events.len() >= MAX_EVENTS || (latest <= at && events.len() == before) {
                    complete = false;
                    break;
                }
                at = latest;
            }
            Err(Asked::Code(code)) if shape == CalendarShape::Full && lacks_property(&code, client) => {
                log::info!("ews calendar: the server lacks a property of the calendar; asking for the rest");
                shape = CalendarShape::Lean;
                events.clear();
                seen.clear();
                at = request.from;
                views = 0;
            }
            Err(Asked::Stop(stop)) => {
                match stop {
                    Stop::Cancelled => {}
                    Stop::Auth => out.auth_refused = true,
                    Stop::Busy(seconds) => out.busy_for = Some(seconds.max(1)),
                    Stop::Tls => out.errors.push("Couldn't set up a secure connection with the server".to_owned()),
                    Stop::Unreachable => out.errors.push("Couldn't reach the server".to_owned()),
                    Stop::Line(text) => out.errors.push(text.to_owned()),
                }
                return out;
            }
            Err(Asked::Code(ResponseCode::AccessDenied)) => {
                out.errors.push("The server doesn't let this account read its calendar".to_owned());
                return out;
            }
            Err(Asked::Code(_)) => {
                out.errors.push("The server refused to list the calendar".to_owned());
                return out;
            }
            Err(Asked::Bad | Asked::Lost | Asked::Unreadable) => {
                out.errors.push("The server's answer about the calendar can't be read".to_owned());
                return out;
            }
        }
    }
    out.events = Some(EventsDownload {
        account: request.account,
        email: email.clone(),
        calendar: String::new(),
        from: request.from,
        to,
        complete,
        events,
        has_categories: true,
        ..EventsDownload::default()
    });
    // (The account's other calendars aren't listed: what isn't said is left as it is.)
    out.calendars = Some(CalendarsDownload {
        account: request.account,
        email,
        complete: false,
        calendars: vec![RemoteCalendar {
            id: MAIN.to_owned(),
            name: CALENDAR.to_owned(),
            rights: Rights::Read,
            main: true,
            ..RemoteCalendar::default()
        }],
        ..CalendarsDownload::default()
    });
    out
}
