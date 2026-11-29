// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! #1089: an outgoing server may take sign-in details of its own (a relay with its own user name
//! and password), from the window, the CLI and an agent alike. The user name is kept through a
//! save and a load; the password never is a setting.

use mailcraft_model::{Account, Mailbox, OutgoingSignIn};
use serde_json::{Value, json};

use crate::Session;

fn session() -> Session {
    Session::new(Mailbox::with_local_account("Ada Lovelace", "ada@example.org"))
}

fn refusal(s: &mut Session, id: &str, params: Value) -> String {
    match s.run(id, &params) {
        Err(e) => e.to_string(),
        Ok(answer) => panic!("{id} {params} wasn't refused: {answer}"),
    }
}

/// The account `id` as the mailbox file has it after a save and a load.
fn reloaded(s: &Session, id: u64) -> Account {
    let file = crate::io::write_mailbox(&s.mailbox).unwrap();
    crate::io::read_mailbox(&file).unwrap().accounts.into_iter().find(|a| a.id == id).unwrap()
}

fn own(username: &str) -> Option<OutgoingSignIn> {
    Some(OutgoingSignIn { username: username.into() })
}

fn self_hosted(s: &mut Session, sign_in: Value) -> u64 {
    let account = json!({"email": "ada@home.example", "username": "ada", "incoming": {"host": "imap.home.example"},
        "outgoing": {"host": "relay.example.net", "port": 587, "security": "starttls"}, "outgoingSignIn": sign_in});
    s.run("account.add", &account).unwrap()["id"].as_u64().unwrap()
}

#[test]
fn an_outgoing_server_with_a_user_name_of_its_own_is_kept_and_listed() {
    let mut s = session();
    let id = self_hosted(&mut s, json!({"username": " relay-user "}));
    let kept = reloaded(&s, id);
    assert_eq!(kept.outgoing_sign_in, own("relay-user"));
    assert_eq!((kept.login(), kept.outgoing_login()), ("ada", "relay-user"));
    assert!(kept.outgoing_has_own_password());
    let listed = s.run("account.list", &json!({})).unwrap();
    let shown = listed["accounts"].as_array().unwrap().iter().find(|a| a["id"] == id).unwrap().clone();
    assert_eq!(shown["outgoingSignIn"], json!({"username": "relay-user"}));
    // No password is ever a setting, nor kept.
    let file = String::from_utf8(crate::io::write_mailbox(&s.mailbox).unwrap()).unwrap();
    assert!(!file.to_lowercase().contains("password\":"), "{file}");
}

#[test]
fn without_a_user_name_of_its_own_it_signs_in_with_the_incoming_one_and_its_own_password() {
    let mut s = session();
    let id = self_hosted(&mut s, json!({}));
    let kept = reloaded(&s, id);
    assert_eq!(kept.outgoing_sign_in, own(""));
    assert_eq!(kept.outgoing_login(), "ada");
    assert!(kept.outgoing_has_own_password());
}

#[test]
fn turned_off_it_signs_in_as_the_incoming_server_again() {
    let mut s = session();
    let id = self_hosted(&mut s, json!({"username": "relay-user"}));
    // Another name, then off.
    s.run("account.edit", &json!({"id": id, "outgoingSignIn": {"username": "other"}})).unwrap();
    assert_eq!(reloaded(&s, id).outgoing_sign_in, own("other"));
    s.run("account.edit", &json!({"id": id, "outgoingSignIn": null})).unwrap();
    let kept = reloaded(&s, id);
    assert_eq!(kept.outgoing_sign_in, None);
    assert_eq!(kept.outgoing_login(), "ada");
    // An edit that doesn't name it leaves it as it is.
    s.run("account.edit", &json!({"id": id, "outgoingSignIn": {"username": "relay-user"}})).unwrap();
    s.run("account.edit", &json!({"id": id, "displayName": "Ada L."})).unwrap();
    assert_eq!(reloaded(&s, id).outgoing_sign_in, own("relay-user"));
    // So does another outgoing host: its password, kept under that host's name, is asked again.
    s.run("account.edit", &json!({"id": id, "outgoing": {"host": "smtp.other.example"}})).unwrap();
    assert_eq!(reloaded(&s, id).outgoing_sign_in, own("relay-user"));
}

#[test]
fn it_is_refused_where_it_makes_no_sense_and_for_junk() {
    let mut s = session();
    let id = self_hosted(&mut s, json!({"username": "relay-user"}));
    for junk in [json!(true), json!("relay-user"), json!(7), json!([]), json!({"username": 3}), json!({"user": "x"}), json!({"password": "x"})] {
        let why = refusal(&mut s, "account.edit", json!({"id": id, "outgoingSignIn": junk}));
        assert!(why.contains("outgoingSignIn"), "{junk}: {why}");
        assert_eq!(s.mailbox.account(id).unwrap().outgoing_sign_in, own("relay-user"), "{junk}: left as it was");
    }
    // Not with a relay that takes no sign-in, in one call.
    let both = refusal(&mut s, "account.edit", json!({"id": id, "outgoingWithoutSignIn": true, "outgoingSignIn": {}}));
    assert!(both.contains("not both"), "{both}");
    // A token always goes to both servers: no sign-in of its own for an account that signs in on the provider's page.
    let cloud = json!({"email": "ada@cloud.example", "incoming": {"host": "imap.cloud.example"}, "outgoing": {"host": "smtp.cloud.example"},
        "auth": "oauth2", "outgoingSignIn": {"username": "x"}});
    assert!(refusal(&mut s, "account.add", cloud).contains("password"));
}

#[test]
fn the_relay_tick_and_a_sign_in_of_its_own_put_each_other_aside() {
    let mut s = session();
    let id = self_hosted(&mut s, json!({"username": "relay-user"}));
    // The relay tick on: no sign-in at all, so none of its own.
    s.run("account.edit", &json!({"id": id, "outgoingWithoutSignIn": true})).unwrap();
    let kept = reloaded(&s, id);
    assert!(kept.outgoing_without_sign_in);
    assert_eq!(kept.outgoing_sign_in, None);
    // A sign-in of its own again: the relay tick goes.
    s.run("account.edit", &json!({"id": id, "outgoingSignIn": {"username": "relay-user"}})).unwrap();
    let kept = reloaded(&s, id);
    assert!(!kept.outgoing_without_sign_in);
    assert_eq!(kept.outgoing_sign_in, own("relay-user"));
    // Without an outgoing server, and once it signs in on the provider's page, there is none.
    s.run("account.edit", &json!({"id": id, "outgoing": null})).unwrap();
    assert_eq!(s.mailbox.account(id).unwrap().outgoing_sign_in, None);
    s.run("account.edit", &json!({"id": id, "outgoing": {"host": "relay.example.net"}, "outgoingSignIn": {}})).unwrap();
    s.run("account.edit", &json!({"id": id, "auth": "oauth2"})).unwrap();
    assert_eq!(s.mailbox.account(id).unwrap().outgoing_sign_in, None);
}

#[test]
fn a_user_name_is_one_line_and_never_too_long() {
    let mut s = session();
    let id = self_hosted(&mut s, json!({"username": format!("relay\r\nRCPT TO:<x@example.org>\0{}", "u".repeat(5000))}));
    let name = reloaded(&s, id).outgoing_sign_in.unwrap().username;
    assert!(!name.chars().any(char::is_control), "{name:?}");
    assert!(name.chars().count() <= 254);
}
