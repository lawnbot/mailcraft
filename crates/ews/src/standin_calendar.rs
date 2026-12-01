// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! The calendar half of the stand-in: `FindItem` with a `CalendarView` over the folder
//! `calendar`, held to the schema of [MS-OXWSCORE] and to what the walk-through on Microsoft Learn
//! says of it: the stretch is `StartDate` and `EndDate`, no longer than two years
//! (`ErrorCalendarDurationIsTooLong`), at most `MaxEntriesReturned` items come (a thousand at
//! the most), in the order they start, and `IncludesLastItemInRange` says whether that was all of
//! them. Each series is listed by its occurrences, never by its master.
//!
//! The test fills [`State::calendar`] with made-up appointments (`example.org` addresses and
//! invented people).

use crate::soap::MESSAGES;
use crate::standin::{Check, Refusal, State, error_message, invalid, response};
use crate::standin_mail::ok_message;
use crate::xml::{Node, escape};
use mailcraft_time::{DateTime, Timestamp};

/// The properties a calendar view may ask for besides the id (the ones this stand-in knows).
const KNOWN: &[&str] = &[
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

/// The ones a server with [`State::lacks_calendar_properties`] doesn't know.
const NEWER: &[&str] = &["calendar:RequiredAttendees", "calendar:OptionalAttendees", "calendar:StartTimeZone", "calendar:EndTimeZone", "calendar:MyResponseType"];

/// What the service refuses a view longer than.
const MOST_SPAN: i64 = 2 * 366 * mailcraft_time::DAY;

/// An item of the stand-in's calendar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Appointment {
    /// Its id.
    pub id: String,
    pub subject: String,
    /// When it starts and ends (Unix seconds, UTC); a whole-day one starts at its zone's midnight.
    pub start: Timestamp,
    pub end: Timestamp,
    pub all_day: bool,
    pub location: String,
    /// `Single`, `Occurrence`, `Exception` or `RecurringMaster` (which a view never lists).
    pub kind: String,
    /// The organizer: name and address.
    pub organizer: (String, String),
    /// The people invited: name, address, what they answered (`Accept`, `Decline`, `Tentative`,
    /// `Unknown`), and whether they are optional.
    pub attendees: Vec<(String, String, String, bool)>,
    /// What the account's owner answered (`Organizer`, `Accept`, `Decline`, `Tentative`,
    /// `NoResponseReceived`, `Unknown`).
    pub my_response: String,
    /// `Free`, `Tentative`, `Busy`, `OOF`, `WorkingElsewhere`.
    pub free_busy: String,
    /// `Normal` or `Private`.
    pub sensitivity: String,
    pub cancelled: bool,
    /// The Windows name of the zone it was made in.
    pub zone: String,
    pub reminder: Option<u32>,
    pub categories: Vec<String>,
}

impl Appointment {
    /// A single appointment of the account's owner, busy, from `start` for `minutes`.
    pub fn new(id: &str, subject: &str, start: Timestamp, minutes: i64) -> Self {
        Self {
            id: id.into(),
            subject: subject.into(),
            start,
            end: start.saturating_add(minutes.saturating_mul(mailcraft_time::MINUTE)),
            all_day: false,
            location: String::new(),
            kind: "Single".into(),
            organizer: ("Ada Example".into(), "ada@example.org".into()),
            attendees: Vec::new(),
            my_response: "Organizer".into(),
            free_busy: "Busy".into(),
            sensitivity: "Normal".into(),
            cancelled: false,
            zone: "W. Europe Standard Time".into(),
            reminder: Some(15),
            categories: Vec::new(),
        }
    }
}

fn instant(at: Timestamp) -> String {
    format!("{}Z", DateTime::from_timestamp(at, 0).iso())
}

fn mailbox(name: &str, email: &str) -> String {
    format!(
        "<t:Mailbox><t:Name>{}</t:Name><t:EmailAddress>{}</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType><t:MailboxType>Mailbox</t:MailboxType></t:Mailbox>",
        escape(name),
        escape(email)
    )
}

impl State {
    /// `FindItem` over the calendar.
    pub(crate) fn find_calendar(&self, operation: &Node) -> Result<(u16, String, String), Refusal> {
        Check::is(operation, MESSAGES, "FindItem", &["Traversal"])?;
        if Check::attribute(operation, "Traversal")? != "Shallow" {
            return Err(invalid("Traversal is Shallow for a calendar view"));
        }
        let parts = Check::children(operation, MESSAGES, &["ItemShape", "CalendarView", "ParentFolderIds"])?;
        let shape = Check::required(operation, parts.first().copied().flatten(), "ItemShape")?;
        Check::is(shape, MESSAGES, "ItemShape", &[])?;
        let inside = Check::children(shape, crate::soap::TYPES, &["BaseShape", "AdditionalProperties"])?;
        let base = Check::required(shape, inside.first().copied().flatten(), "BaseShape")?;
        Check::no_children(base)?;
        if !["IdOnly", "Default", "AllProperties"].contains(&base.text.trim()) {
            return Err(invalid("BaseShape is IdOnly, Default or AllProperties"));
        }
        let mut asked: Vec<String> = Vec::new();
        if let Some(extra) = inside.get(1).copied().flatten() {
            Check::no_text(extra)?;
            for uri in &extra.children {
                Check::is(uri, crate::soap::TYPES, "FieldURI", &["FieldURI"])?;
                Check::empty(uri)?;
                let name = Check::attribute(uri, "FieldURI")?;
                if !KNOWN.contains(&name) {
                    return Err(Refusal { code: "ErrorInvalidPropertyRequest", why: format!("{name} is not asked for here") });
                }
                if self.lacks_calendar_properties && NEWER.contains(&name) {
                    return Ok((200, "ErrorInvalidPropertyRequest".into(), response("FindItem", &error_message("FindItem", "ErrorInvalidPropertyRequest"))));
                }
                asked.push(name.to_owned());
            }
        }
        let view = Check::required(operation, parts.get(1).copied().flatten(), "CalendarView")?;
        Check::is(view, MESSAGES, "CalendarView", &["MaxEntriesReturned", "StartDate", "EndDate"])?;
        Check::empty(view)?;
        let date = |name: &str| {
            let text = Check::attribute(view, name)?;
            mailcraft_time::iso_to_timestamp(text.trim(), 0).ok_or_else(|| invalid(format!("{name} is not a date and time")))
        };
        let (from, to) = (date("StartDate")?, date("EndDate")?);
        let asked_max = match view.attribute("MaxEntriesReturned") {
            Some(n) => n.trim().parse::<usize>().ok().filter(|n| *n >= 1).ok_or_else(|| invalid("MaxEntriesReturned is a positive number"))?,
            None => 1_000,
        };
        if to <= from {
            return Ok((200, "ErrorInvalidRequest".into(), response("FindItem", &error_message("FindItem", "ErrorInvalidRequest"))));
        }
        if to.saturating_sub(from) > MOST_SPAN {
            return Ok((200, "ErrorCalendarDurationIsTooLong".into(), response("FindItem", &error_message("FindItem", "ErrorCalendarDurationIsTooLong"))));
        }
        let parents = Check::required(operation, parts.get(2).copied().flatten(), "ParentFolderIds")?;
        let Some(folder) = self.folder_of(parents)? else {
            return Ok((200, "ErrorFolderNotFound".into(), response("FindItem", &error_message("FindItem", "ErrorFolderNotFound"))));
        };
        if folder.class != "IPF.Appointment" {
            return Err(Refusal { code: "ErrorInvalidRequest", why: "a calendar view is of a calendar folder".into() });
        }
        let mut inside: Vec<&Appointment> = self
            .calendar
            .iter()
            .filter(|a| a.kind != "RecurringMaster")
            .filter(|a| if a.end > a.start { a.end > from && a.start < to } else { a.start >= from && a.start < to })
            .collect();
        inside.sort_by(|a, b| (a.start, &a.id).cmp(&(b.start, &b.id)));
        let most = if self.calendar_view_max > 0 { asked_max.min(self.calendar_view_max) } else { asked_max }.min(1_000);
        let total = inside.len();
        let items: String = inside.iter().take(most).map(|a| item(a, &asked)).collect();
        let inner = format!(
            "<m:RootFolder TotalItemsInView=\"{total}\" IncludesLastItemInRange=\"{}\"><t:Items>{items}</t:Items></m:RootFolder>",
            total <= most
        );
        Ok((200, "NoError".into(), response("FindItem", &ok_message("FindItem", &inner))))
    }
}

/// An appointment as a `CalendarItem` with the properties `asked`.
fn item(a: &Appointment, asked: &[String]) -> String {
    let wants = |name: &str| asked.iter().any(|have| have == name);
    let mut xml = format!("<t:CalendarItem><t:ItemId Id=\"{}\" ChangeKey=\"DwAAAA==\"/>", escape(&a.id));
    let mut put = |name: &str, body: String| {
        if wants(name) {
            xml.push_str(&body);
        }
    };
    put("item:Subject", format!("<t:Subject>{}</t:Subject>", escape(&a.subject)));
    put("item:Sensitivity", format!("<t:Sensitivity>{}</t:Sensitivity>", escape(&a.sensitivity)));
    if !a.categories.is_empty() {
        let all: String = a.categories.iter().map(|c| format!("<t:String>{}</t:String>", escape(c))).collect();
        put("item:Categories", format!("<t:Categories>{all}</t:Categories>"));
    }
    if let Some(minutes) = a.reminder {
        put("item:ReminderIsSet", "<t:ReminderIsSet>true</t:ReminderIsSet>".into());
        put("item:ReminderMinutesBeforeStart", format!("<t:ReminderMinutesBeforeStart>{minutes}</t:ReminderMinutesBeforeStart>"));
    } else {
        put("item:ReminderIsSet", "<t:ReminderIsSet>false</t:ReminderIsSet>".into());
    }
    put("item:LastModifiedTime", "<t:LastModifiedTime>2026-10-01T08:00:00Z</t:LastModifiedTime>".into());
    put("calendar:UID", format!("<t:UID>uid-of-{}</t:UID>", escape(&a.id)));
    put("calendar:Start", format!("<t:Start>{}</t:Start>", instant(a.start)));
    put("calendar:End", format!("<t:End>{}</t:End>", instant(a.end)));
    put("calendar:IsAllDayEvent", format!("<t:IsAllDayEvent>{}</t:IsAllDayEvent>", a.all_day));
    put("calendar:LegacyFreeBusyStatus", format!("<t:LegacyFreeBusyStatus>{}</t:LegacyFreeBusyStatus>", escape(&a.free_busy)));
    put("calendar:Location", format!("<t:Location>{}</t:Location>", escape(&a.location)));
    put("calendar:IsCancelled", format!("<t:IsCancelled>{}</t:IsCancelled>", a.cancelled));
    put("calendar:CalendarItemType", format!("<t:CalendarItemType>{}</t:CalendarItemType>", escape(&a.kind)));
    put("calendar:MyResponseType", format!("<t:MyResponseType>{}</t:MyResponseType>", escape(&a.my_response)));
    put("calendar:Organizer", format!("<t:Organizer>{}</t:Organizer>", mailbox(&a.organizer.0, &a.organizer.1)));
    for (name, optional) in [("calendar:RequiredAttendees", false), ("calendar:OptionalAttendees", true)] {
        let people: String = a
            .attendees
            .iter()
            .filter(|(.., opt)| *opt == optional)
            .map(|(who, email, answer, _)| format!("<t:Attendee>{}<t:ResponseType>{}</t:ResponseType></t:Attendee>", mailbox(who, email), escape(answer)))
            .collect();
        if !people.is_empty() {
            let tag = name.trim_start_matches("calendar:");
            put(name, format!("<t:{tag}>{people}</t:{tag}>"));
        }
    }
    put("calendar:StartTimeZone", format!("<t:StartTimeZone Id=\"{0}\" Name=\"{0}\"/>", escape(&a.zone)));
    put("calendar:EndTimeZone", format!("<t:EndTimeZone Id=\"{0}\" Name=\"{0}\"/>", escape(&a.zone)));
    xml.push_str("</t:CalendarItem>");
    xml
}
