// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! An outgoing server with sign-in details of its own (#1089): its user name is kept with the
//! account, its password never is.

use serde_json::json;

use crate::sync::SyncRequest;
use crate::*;

fn relay_account(username: &str) -> Account {
    Account {
        email: "ada@example.org".into(),
        username: "ada".into(),
        kind: AccountKind::Imap,
        incoming: Some(Server { host: "imap.example.org".into(), port: 993, security: Security::Tls }),
        outgoing: Some(Server { host: "relay.example.net".into(), port: 587, security: Security::StartTls }),
        outgoing_sign_in: Some(OutgoingSignIn { username: username.into() }),
        ..Default::default()
    }
}

#[test]
fn the_outgoing_server_signs_in_with_its_own_name_or_else_the_incoming_one() {
    assert_eq!(relay_account("relay-user").outgoing_login(), "relay-user");
    assert_eq!(relay_account("  ").outgoing_login(), "ada", "no name of its own: the incoming server's");
    let same = Account { outgoing_sign_in: None, ..relay_account("relay-user") };
    assert_eq!(same.outgoing_login(), "ada");
    let by_address = Account { username: String::new(), ..relay_account("") };
    assert_eq!(by_address.outgoing_login(), "ada@example.org");
}

#[test]
fn only_a_password_account_whose_outgoing_server_signs_in_has_a_password_of_its_own_for_it() {
    assert!(relay_account("relay-user").outgoing_has_own_password());
    assert!(!Account { outgoing_sign_in: None, ..relay_account("x") }.outgoing_has_own_password());
    assert!(!Account { outgoing_without_sign_in: true, ..relay_account("x") }.outgoing_has_own_password());
    assert!(!Account { outgoing: None, ..relay_account("x") }.outgoing_has_own_password());
    let oauth = Account { oauth: Some(OAuth { provider: OAuthProvider::Google, ..Default::default() }), ..relay_account("x") };
    assert!(!oauth.outgoing_has_own_password(), "a token always goes, to both servers");
}

#[test]
fn the_outgoing_server_is_shown_its_own_password_and_the_incoming_one_never_is() {
    let request = SyncRequest {
        account: relay_account("relay-user"),
        password: "incoming-secret".into(),
        outgoing_password: "outgoing-secret".into(),
        ..Default::default()
    };
    assert_eq!(request.secret(), "incoming-secret");
    assert_eq!(request.outgoing_secret(), "outgoing-secret");
    // Without sign-in details of its own, the outgoing server is shown the incoming server's.
    let same = SyncRequest { account: Account { outgoing_sign_in: None, ..relay_account("") }, ..request.clone() };
    assert_eq!(same.outgoing_secret(), "incoming-secret");
    // Neither password is written anywhere, nor shown in debug output.
    let written = serde_json::to_string(&request).unwrap();
    assert!(!written.contains("secret"), "{written}");
    let debugged = format!("{request:?}");
    assert!(!debugged.contains("secret"), "{debugged}");
}

#[test]
fn the_choice_is_kept_in_the_mailbox_without_a_password_and_an_older_file_has_none() {
    let a = relay_account("relay-user");
    let written = serde_json::to_value(&a).unwrap();
    assert_eq!(written["outgoingSignIn"], json!({"username": "relay-user"}));
    let back: Account = serde_json::from_value(written).unwrap();
    assert_eq!(back, a);
    // Its own name left empty: nothing but that it signs in by itself.
    assert_eq!(serde_json::to_value(relay_account("")).unwrap()["outgoingSignIn"], json!({}));
    // A file from before there was the choice, and one where it is junk, sign in as before.
    let older: Account = serde_json::from_value(json!({"email": "ada@example.org"})).unwrap();
    assert_eq!(older.outgoing_sign_in, None);
    for junk in [json!(7), json!("yes"), json!([1, 2]), json!({"username": 3})] {
        let read: Account = serde_json::from_value(json!({"email": "ada@example.org", "outgoingSignIn": junk})).unwrap();
        assert_eq!(read.outgoing_sign_in, None, "{junk}");
    }
}

#[test]
fn an_outgoing_refusal_is_kept_when_the_pieces_of_a_run_are_put_together() {
    let mut first = crate::sync::SyncResult { outgoing_refused: true, ..Default::default() };
    first.absorb(crate::sync::SyncResult::default());
    assert!(first.outgoing_refused);
    let mut later = crate::sync::SyncResult::default();
    later.absorb(crate::sync::SyncResult { outgoing_refused: true, ..Default::default() });
    assert!(later.outgoing_refused);
}
