// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! An Exchange server account's calendar, read by the window (#720): the appointments and meetings
//! its server keeps, brought down by the calendar's own job as a Microsoft account's are
//! ([`crate::calendar_sync`]), through Exchange Web Services rather than Microsoft Graph.
//!
//! The engine says which accounts are due and for which stretch
//! ([`mailcraft_engine::Session::calendar_due`]) and takes in what comes back
//! ([`mailcraft_engine::Session::calendar_answered`]); the host does the talking in between
//! ([`crate::Services::ews_calendar`]).
//!
//! **Read only.** What the owner makes or changes in such a calendar is refused by the engine,
//! which says why: nothing is sent to the server.
//!
//! **The password** is the one a Send/Receive of the account holds ([`MailApp::ews_secret`]): the
//! calendar never asks for one by itself. Without one at hand, the job waits for the owner's
//! next Send/Receive. A password the server turns down is forgotten, as a Send/Receive's is.
//!
//! **A certificate** the system doesn't trust, or one that is not the one trusted for the account,
//! stops the job before the password goes, and the question is asked as for a Send/Receive
//! (File › Info).
//!
//! **Work started for one mailbox stays with it**: a job under way when another mailbox takes its
//! place is called off, and nothing it still brings is taken in.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use mailcraft_engine::sync_driver::CalendarPlan;
use mailcraft_host::calendar_job::ExchangeSaid;
use mailcraft_model::Id;
use mailcraft_model::sync::EwsCalendarRequest;

use crate::MailApp;

/// What the host is asked to read ([`crate::Services::ews_calendar`]).
pub struct EwsCalendarJob {
    pub request: EwsCalendarRequest,
    /// The account's password, with the request's user name (or the account's address) the
    /// credential of a Basic sign-in over TLS. Never logged.
    pub secret: String,
    /// Set when the job is called off: it stops before its next request.
    pub cancel: Arc<AtomicBool>,
}

impl MailApp {
    /// Hand the host the calendar job `plan` says for the Exchange server account it is for. `false`
    /// when it can't be started now: no host for it, Work Offline, no password at hand (nothing is
    /// asked for by itself), or the last password was turned down.
    pub(crate) fn exchange_calendar_job(&mut self, plan: &CalendarPlan, now: f64) -> bool {
        let account = plan.account;
        let holder = self.ews_credential_account(account);
        if self.offline() || self.jmap_refused.contains(&holder) {
            return false;
        }
        let Some(secret) = self.ews_secret(account) else { return false };
        let unconfirmed = self.unconfirmed;
        let cancel = Arc::new(AtomicBool::new(false));
        let job_cancel = cancel.clone();
        let Some(read) = self.services.ews_calendar.as_ref() else { return false };
        let started = self.calendar.jobs.start_exchange(&mut self.session, plan, now, |mut request| {
            // A certificate a file trusts counts once the owner has confirmed the file (AU3-02).
            if unconfirmed {
                request.trusted.clear();
            }
            Some(read(EwsCalendarJob { request, secret, cancel: job_cancel }))
        });
        if started {
            self.calendar.exchange_cancel = Some(cancel);
        }
        started
    }

    /// An Exchange server's answer to the calendar job for `account` said more than the calendar:
    /// a password turned down is forgotten (the next Send/Receive asks again), and a certificate
    /// that needs the owner's say is kept for File › Info. What the owner is told is added to
    /// `errors`.
    pub(crate) fn exchange_calendar_said(&mut self, account: Id, said: &ExchangeSaid, errors: &mut Vec<String>) {
        if said.auth_refused {
            self.ews_password_refused(account);
            errors.push(tl!("The calendar couldn't be read: the server turned the password down").to_string());
        }
        if !said.untrusted.is_empty() {
            let holder = self.ews_credential_account(account);
            self.ews_certificate.insert(holder, said.untrusted.clone());
            // (The certificate question comes first: nothing by itself tries again.)
            self.jmap_refused.insert(holder);
            errors.push(tl!("The calendar couldn't be read: the server's certificate needs your say (File › Info)").to_string());
        }
    }
}
