//! Blocked and safe senders, kept in `junk.json` next to the accounts file (one list for every
//! account) and applied to the messages a refresh finds new in an inbox. A blocked sender's
//! mail goes to the account's Junk folder the way "Ongewenst" does it by hand: the header
//! moves in the session at once and the server gets the job. A safe sender, or a contact, is
//! never filed, whatever the blocked list says. The server's own filter stays the first line.
//!
//! Beside the lists, the learning filter ([`merel_model::Learned`]) learns from what the
//! person files as junk and takes back out of the Junk folder, and from mail of safe senders,
//! and files new mail that looks like the junk; it stays on this computer.

use serde_json::Value;

use merel_model::{FolderKind, JunkLists, NotPhishing, Warning, junk_entry};

use crate::{CommandError, Job, SAMPLE_ACCOUNT, Session, commands::move_message};
use merel_model::JunkLevel;

impl Session {
    pub fn set_junk(&mut self, lists: JunkLists) {
        self.junk = lists;
    }

    pub fn junk_data(&self) -> JunkLists {
        self.junk.clone()
    }

    pub fn set_learned(&mut self, learned: merel_model::Learned) {
        self.learned = learned;
    }

    /// Whether the learning filter learned something since the last call.
    pub fn take_learned_dirty(&mut self) -> bool {
        std::mem::take(&mut self.learned_dirty)
    }

    /// Teaches the learning filter that `message_id` is junk (or good mail), unless it is off.
    pub(crate) fn learn_junk(&mut self, message_id: &str, junk: bool) {
        if self.junk.learning_off {
            return;
        }
        let Some(m) = self.message(message_id).cloned() else { return };
        self.learned.learn(&m, junk, rand::random());
        self.learned_dirty = true;
    }

    /// Whether a command changed the lists since the last call.
    pub fn take_junk_dirty(&mut self) -> bool {
        std::mem::take(&mut self.junk_dirty)
    }

    /// Whether mail from `email` is let through whatever the blocked list says: a safe sender,
    /// or one of the contacts.
    pub fn sender_safe(&self, email: &str) -> bool {
        self.junk.is_safe(email) || self.contact_with_email(email).is_some()
    }

    /// Whether mail from `email` is filed as junk on arrival.
    pub fn sender_blocked(&self, email: &str) -> bool {
        !self.sender_safe(email) && self.junk.is_blocked(email)
    }

    /// Whether a message with this sender is filed as junk on arrival: a blocked sender, and
    /// beyond that what the level says. Safe senders, contacts and your own addresses never are.
    pub fn files_as_junk(&self, from: &merel_model::Address) -> bool {
        let email = from.email();
        let own: Vec<&str> = self.accounts.iter().map(|a| a.address.email()).collect();
        if self.sender_safe(email) || own.iter().any(|o| o.eq_ignore_ascii_case(email)) {
            return false;
        }
        if self.junk.is_blocked(email) {
            return true;
        }
        match self.junk.level {
            JunkLevel::Standard => false,
            JunkLevel::High => !merel_model::sender_warnings(from, &self.contacts, &own).is_empty(),
            JunkLevel::SafeOnly => true,
        }
    }

    /// A message new in an inbox that [`Self::files_as_junk`] goes to the account's Junk folder;
    /// true when it did (the rules then do not see it).
    /// Mail from a safe sender teaches the learning filter what good mail looks like, and
    /// beyond the lists the learning filter files what looks like the junk it learned.
    pub(crate) fn apply_junk(&mut self, message_id: &str) -> bool {
        let Some(m) = self.message(message_id) else { return false };
        let Some(folder) = self.folder(&m.folder_id) else { return false };
        if folder.kind != FolderKind::Inbox {
            return false;
        }
        if !self.files_as_junk(&m.from) {
            let email = m.from.email();
            let trusted = self.sender_safe(email) || self.accounts.iter().any(|a| a.address.email().eq_ignore_ascii_case(email));
            if trusted {
                if m.chat.is_none() {
                    self.learn_junk(message_id, false);
                }
                return false;
            }
            if self.junk.learning_off || m.chat.is_some() || !self.learned.is_junk(m) {
                return false;
            }
        }
        let Some(junk) = self.folder_of_kind(&folder.account_id, FolderKind::Junk).map(|f| f.id.clone()) else { return false };
        move_message(self, message_id, &junk).is_ok()
    }
}

/// The signs of phishing in a message, as the reading pane shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhishingSigns {
    /// The signs to point out.
    pub shown: Vec<Warning>,
    /// Signs the person said were nothing in mail from this sender, left out of `shown`.
    pub waved: Vec<Warning>,
    /// Whether the receiving server vouches that the mail comes from the sender's address.
    pub verified: bool,
    /// Whether the person waved signs away for this sender, while this message cannot be
    /// shown to come from there: the signs are shown again, with a word why.
    pub unverified_trust: bool,
}

impl PhishingSigns {
    /// Whether "Dit is geen phishing" is offered: the sender is vouched for, and at least one
    /// sign shown is of a kind that can be waved away.
    pub fn can_wave(&self) -> bool {
        self.verified && self.shown.iter().any(|w| w.trust_key().is_some())
    }
}

impl Session {
    /// What the reading pane warns about in `message_id`: the sender's name and address (against
    /// the contacts and your own addresses) and, once fetched, the body's authentication results,
    /// links and attachments. Signs waved away for this sender are left out only when the mail
    /// server vouches the mail comes from there; anyone can put a trusted address in "From".
    pub fn phishing_signs(&self, message_id: &str) -> PhishingSigns {
        let Some(m) = self.message(message_id) else { return PhishingSigns::default() };
        let own: Vec<&str> = self.accounts.iter().map(|a| a.address.email()).collect();
        let mut all = merel_model::sender_warnings(&m.from, &self.contacts, &own);
        let body = self.bodies.get(message_id);
        if let Some(b) = body {
            all.extend(merel_model::authentication_warning(&b.authentication));
            all.extend(merel_model::link_warnings(&b.rich.as_ref().map(|d| d.links()).unwrap_or_default()));
            all.extend(merel_model::attachment_warnings(b.attachments.iter().map(|a| a.name.as_str())));
        }
        let email = m.from.email();
        let verified = body.is_some_and(|b| merel_model::sender_verified(&b.authentication, email));
        let mut signs = PhishingSigns { verified, ..PhishingSigns::default() };
        for w in all {
            if verified && self.junk.waved_away(email, &w) {
                signs.waved.push(w);
            } else {
                signs.shown.push(w);
            }
        }
        signs.unverified_trust =
            !verified && !signs.shown.is_empty() && self.junk.not_phishing.iter().any(|n| n.sender.eq_ignore_ascii_case(email.trim()));
        signs
    }
}

/// `junk.not_phishing { id? }`: "Dit is geen phishing" for the given (else the selected)
/// message. Each sign it shows that can be waved away is not pointed out again in mail from
/// this sender; failed server checks and attachments that run code always are. Refused
/// (`id`) when the mail server does not vouch that the mail comes from the sender.
pub fn not_phishing(s: &mut Session, params: &Value) -> Result<(), CommandError> {
    let id = params.get("id").and_then(Value::as_str).map(str::to_string).or_else(|| s.selected_message.clone()).ok_or(CommandError::NoSelection)?;
    let sender = s.message(&id).ok_or(CommandError::NotFound)?.from.email().trim().to_lowercase();
    let signs = s.phishing_signs(&id);
    if !signs.can_wave() {
        return Err(CommandError::Param("id"));
    }
    for sign in signs.shown.iter().filter_map(Warning::trust_key) {
        let n = NotPhishing { sender: sender.clone(), sign };
        if !s.junk.not_phishing.contains(&n) {
            s.junk.not_phishing.push(n);
        }
    }
    s.junk_dirty = true;
    Ok(())
}

/// `junk.phishing_again { sender }`: undoes "Dit is geen phishing" for every sign of `sender`.
pub fn phishing_again(s: &mut Session, params: &Value) -> Result<(), CommandError> {
    let sender = params.get("sender").and_then(Value::as_str).map(|e| e.trim().to_lowercase()).ok_or(CommandError::Param("sender"))?;
    let before = s.junk.not_phishing.len();
    s.junk.not_phishing.retain(|n| n.sender != sender);
    if s.junk.not_phishing.len() != before {
        s.junk_dirty = true;
    }
    Ok(())
}

/// Queues the word to the server that `message_id` is junk (or not), for the stores that take
/// it (IMAP keywords, Exchange's `MarkAsJunk`); before any move, while the message is where
/// the session says. Sample mail has no server.
pub(crate) fn report(s: &mut Session, message_id: &str, junk: bool) {
    s.learn_junk(message_id, junk);
    let Some(m) = s.message(message_id) else { return };
    let Some(folder) = s.folder(&m.folder_id) else { return };
    if folder.account_id == SAMPLE_ACCOUNT {
        return;
    }
    s.pending.push(Job::Junk { account_id: folder.account_id.clone(), path: folder.path.clone(), id: m.remote_id.clone(), junk });
}

/// The entry a command works on, and the message it came from: `entry` as typed, else the
/// sender of the given (else the selected) message.
fn entry_param(s: &Session, params: &Value) -> Result<(String, Option<String>), CommandError> {
    if let Some(text) = params.get("entry").and_then(Value::as_str) {
        return junk_entry(text).map(|e| (e, None)).ok_or(CommandError::Param("entry"));
    }
    let id = params.get("id").and_then(Value::as_str).map(str::to_string).or_else(|| s.selected_message.clone()).ok_or(CommandError::NoSelection)?;
    let m = s.message(&id).ok_or(CommandError::NotFound)?;
    let entry = junk_entry(m.from.email()).ok_or(CommandError::Param("entry"))?;
    Ok((entry, Some(id)))
}

/// Moves `id` to the account's folder of `kind` unless it is there already.
fn file_as(s: &mut Session, id: &str, kind: FolderKind, what: &'static str) -> Result<(), CommandError> {
    let m = s.message(id).ok_or(CommandError::NotFound)?;
    let folder = s.folder(&m.folder_id).ok_or(CommandError::NotFound)?;
    if folder.kind == kind {
        return Ok(());
    }
    let target = s.folder_of_kind(&folder.account_id, kind).map(|f| f.id.clone()).ok_or(CommandError::NoFolder(what))?;
    move_message(s, id, &target)
}

/// `junk.block { entry? | id? }`: blocks an address or a domain ("example.org" covers every
/// address there). Without `entry`, the sender of the given (else the selected) message is
/// blocked and the message goes to the Junk folder. The entry leaves the safe list.
pub fn block(s: &mut Session, params: &Value) -> Result<(), CommandError> {
    let (entry, message) = entry_param(s, params)?;
    s.junk.safe.retain(|e| e != &entry);
    if !s.junk.blocked.contains(&entry) {
        s.junk.blocked.push(entry);
    }
    s.junk_dirty = true;
    match message {
        Some(id) => {
            report(s, &id, true);
            file_as(s, &id, FolderKind::Junk, "Junk")
        }
        None => Ok(()),
    }
}

/// `junk.trust { entry? | id? }`: a safe sender, never filed as junk. Without `entry`, the
/// sender of the given (else the selected) message, and a message in the Junk folder comes
/// back to the inbox ("Geen ongewenste e-mail"). The entry leaves the blocked list.
pub fn trust(s: &mut Session, params: &Value) -> Result<(), CommandError> {
    let (entry, message) = entry_param(s, params)?;
    s.junk.blocked.retain(|e| e != &entry);
    if !s.junk.safe.contains(&entry) {
        s.junk.safe.push(entry);
    }
    s.junk_dirty = true;
    if let Some(id) = message
        && s.message(&id).and_then(|m| s.folder(&m.folder_id)).is_some_and(|f| f.kind == FolderKind::Junk)
    {
        report(s, &id, false);
        file_as(s, &id, FolderKind::Inbox, "Inbox")?;
    }
    Ok(())
}

/// `junk.level { level }`: how far the filing goes ("standard", "high" or "safe_only").
pub fn level(s: &mut Session, params: &Value) -> Result<(), CommandError> {
    let level = params.get("level").and_then(Value::as_str).and_then(JunkLevel::from_id).ok_or(CommandError::Param("level"))?;
    if s.junk.level != level {
        s.junk.level = level;
        s.junk_dirty = true;
    }
    Ok(())
}

/// `junk.learning { on }`: turns the learning filter on or off. Off, it neither learns nor
/// files; what it learned stays until `junk.unlearn`.
pub fn learning(s: &mut Session, params: &Value) -> Result<(), CommandError> {
    let on = params.get("on").and_then(Value::as_bool).ok_or(CommandError::Param("on"))?;
    if s.junk.learning_off == on {
        s.junk.learning_off = !on;
        s.junk_dirty = true;
    }
    Ok(())
}

/// `junk.unlearn`: forgets everything the learning filter learned.
pub fn unlearn(s: &mut Session, _: &Value) -> Result<(), CommandError> {
    s.learned = merel_model::Learned::default();
    s.learned_dirty = true;
    Ok(())
}

/// `junk.forget { entry }`: takes an entry off both lists.
pub fn forget(s: &mut Session, params: &Value) -> Result<(), CommandError> {
    let entry = params.get("entry").and_then(Value::as_str).and_then(junk_entry).ok_or(CommandError::Param("entry"))?;
    let before = s.junk.blocked.len() + s.junk.safe.len();
    s.junk.blocked.retain(|e| e != &entry);
    s.junk.safe.retain(|e| e != &entry);
    if s.junk.blocked.len() + s.junk.safe.len() != before {
        s.junk_dirty = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use merel_mailbox::{RemoteFolder, RemoteHeader};
    use serde_json::json;

    use super::*;
    use crate::{Event, HEADER_LIMIT};

    /// The body of a message from news@example.org with a link that shows another site, an
    /// attachment that is a program, and what the mail server said about the sender.
    fn phishy_body(results: &str) -> merel_mime::Body {
        let raw = format!(
            "Authentication-Results: {results}\r\nFrom: news@example.org\r\nContent-Type: text/html\r\n\r\n<p><a href=\"https://c.gle/x\">https://admin.google.com</a></p>"
        );
        let mut body = merel_mime::parse_body(raw.as_bytes());
        body.attachments.push(merel_mime::Attachment {
            name: "tool.exe".into(),
            mime: "application/octet-stream".into(),
            size: 1,
            bytes: std::sync::Arc::from(&b"x"[..]),
        });
        body
    }

    #[test]
    fn not_phishing_waves_away_the_signs_of_a_vouched_sender_but_never_the_dangerous_ones() {
        let mut s = Session::sample();
        let link = Warning::MisleadingLink { shown: "admin.google.com".into(), host: "c.gle".into() };
        let exe = Warning::RiskyAttachment { name: "tool.exe".into() };

        s.bodies.insert("m3".into(), phishy_body("mx.example; spf=pass; dmarc=none"));
        let signs = s.phishing_signs("m3");
        assert_eq!(signs.shown, [link.clone(), exe.clone()]);
        assert!(!signs.can_wave(), "the server does not vouch for the sender");
        assert_eq!(s.run("junk.not_phishing", &json!({ "id": "m3" })), Err(CommandError::Param("id")));

        s.bodies.insert("m3".into(), phishy_body("mx.example; dkim=pass header.d=example.org; dmarc=pass header.from=example.org"));
        assert!(s.phishing_signs("m3").can_wave());
        s.run("junk.not_phishing", &json!({ "id": "m3" })).unwrap();
        assert!(s.take_junk_dirty());
        assert_eq!(s.junk_data().not_phishing, [NotPhishing { sender: "news@example.org".into(), sign: "link:google.com>c.gle".into() }]);
        let signs = s.phishing_signs("m3");
        assert_eq!((signs.shown.as_slice(), signs.waved.as_slice()), (&[exe.clone()][..], &[link.clone()][..]), "a program is always pointed out");
        assert!(!signs.can_wave());

        // A link to yet another site is new, and pointed out.
        let mut other = phishy_body("mx.example; dmarc=pass header.from=example.org");
        other.rich = merel_mime::parse_body(b"Content-Type: text/html\r\n\r\n<a href=\"https://evil.example\">https://admin.google.com</a>").rich;
        s.bodies.insert("m3".into(), other);
        assert!(s.phishing_signs("m3").shown.iter().any(|w| matches!(w, Warning::MisleadingLink { host, .. } if host == "evil.example")));

        // Someone else putting this address in From is not vouched for: the signs come back, with a word why.
        s.bodies.insert("m3".into(), phishy_body("mx.example; spf=fail; dmarc=fail header.from=example.org"));
        let signs = s.phishing_signs("m3");
        assert!(signs.shown.contains(&link) && signs.waved.is_empty() && signs.unverified_trust);

        s.run("junk.phishing_again", &json!({ "sender": "News@Example.org" })).unwrap();
        assert!(s.junk_data().not_phishing.is_empty() && s.take_junk_dirty());
        assert_eq!(s.run("junk.phishing_again", &Value::Null), Err(CommandError::Param("sender")));
    }

    #[test]
    fn a_sender_is_blocked_from_a_message_and_trusted_back() {
        let mut s = Session::sample();
        s.run("junk.block", &json!({ "id": "m3" })).unwrap();
        assert_eq!(s.junk_data().blocked, ["news@example.org"]);
        assert!(s.take_junk_dirty());
        assert_eq!(s.message("m3").map(|m| m.folder_id.as_str()), Some("junk"), "the message is filed");
        assert!(s.sender_blocked("NEWS@example.org"));
        assert!(!s.sender_blocked("sanne@example.org"));

        s.run("junk.block", &json!({ "entry": " @Example.org " })).unwrap();
        assert_eq!(s.junk_data().blocked, ["news@example.org", "example.org"]);
        assert!(s.sender_blocked("x@mail.example.org"), "a domain covers its subdomains");
        assert!(!s.sender_blocked("sanne@example.org"), "a contact is never blocked");
        assert_eq!(s.message("m1").map(|m| m.folder_id.as_str()), Some("inbox"), "blocking by entry moves nothing");

        s.run("message.select", &json!({ "id": "m3" })).unwrap();
        s.run("junk.trust", &Value::Null).unwrap();
        let lists = s.junk_data();
        assert_eq!((lists.blocked.as_slice(), lists.safe.as_slice()), (&["example.org".to_string()][..], &["news@example.org".to_string()][..]));
        assert_eq!(s.message("m3").map(|m| m.folder_id.as_str()), Some("inbox"), "not junk: back to the inbox");
        assert!(!s.sender_blocked("news@example.org"), "safe wins over a blocked domain");

        s.run("junk.forget", &json!({ "entry": "example.org" })).unwrap();
        assert_eq!(s.junk_data().blocked.len(), 0);
        assert!(s.take_junk_dirty());
        s.run("junk.forget", &json!({ "entry": "nobody@nowhere.example" })).unwrap();
        assert!(!s.take_junk_dirty(), "forgetting what is not listed changes nothing");

        assert_eq!(s.run("junk.block", &json!({ "entry": "not an address" })), Err(CommandError::Param("entry")));
        assert_eq!(s.run("junk.forget", &Value::Null), Err(CommandError::Param("entry")));
        assert_eq!(s.run("junk.block", &json!({ "id": "nope" })), Err(CommandError::NotFound));
        s.selected_message = None;
        assert_eq!(s.run("junk.block", &Value::Null), Err(CommandError::NoSelection));
    }

    fn header(n: u32, from: &str) -> RemoteHeader {
        RemoteHeader {
            id: n.to_string(),
            seen: false,
            flagged: false,
            answered: false,
            size: 1,
            has_attachments: false,
            categories: Vec::new(),
            header: merel_mime::parse_header(format!("From: {from}\r\nSubject: Hallo\r\n\r\n").as_bytes()),
            date: i64::from(n),
        }
    }

    #[test]
    fn new_inbox_mail_from_a_blocked_sender_is_filed_as_junk_with_a_job_for_the_server() {
        let mut s = Session::with_accounts(vec![crate::tests::account("a")]);
        s.apply(Event::Connected {
            account_id: "a".into(),
            folders: vec![
                RemoteFolder { path: "INBOX".into(), name: "Inbox".into(), kind: FolderKind::Inbox, selectable: true, parent: None },
                RemoteFolder { path: "Junk".into(), name: "Junk".into(), kind: FolderKind::Junk, selectable: true, parent: None },
            ],
            syncs_items: false,
        });
        s.take_jobs();
        s.run("junk.block", &json!({ "entry": "spam.example" })).unwrap();
        let list = |headers: Vec<RemoteHeader>| Event::Headers { folder_id: "a/INBOX".into(), headers, offset: 0, limit: HEADER_LIMIT };
        // The first listing is not "new mail": nothing is filed.
        s.apply(list(vec![header(1, "old@spam.example")]));
        assert_eq!(s.message("a/INBOX#1").map(|m| m.folder_id.as_str()), Some("a/INBOX"));
        s.apply(list(vec![header(1, "old@spam.example"), header(2, "new@spam.example"), header(3, "friend@example.org")]));
        assert_eq!(s.message("a/INBOX#2").map(|m| m.folder_id.as_str()), Some("a/Junk"), "the arrival from the blocked domain is filed");
        assert_eq!(s.message("a/INBOX#3").map(|m| m.folder_id.as_str()), Some("a/INBOX"));
        let jobs = s.take_jobs();
        assert!(jobs.iter().any(|j| matches!(j, Job::Move { dest, id, .. } if dest == "Junk" && id == "2")), "{jobs:?}");
        assert!(!jobs.iter().any(|j| matches!(j, Job::Junk { .. })), "filing by the list is not the person's word");

        // The person's own word goes to the server first, then the move; and back again.
        s.run("junk.block", &json!({ "id": "a/INBOX#3" })).unwrap();
        let jobs = s.take_jobs();
        let junk = |j: &Job| matches!(j, Job::Junk { path, id, junk: true, .. } if path == "INBOX" && id == "3");
        let moved = |j: &Job| matches!(j, Job::Move { dest, id, .. } if dest == "Junk" && id == "3");
        assert!(jobs.iter().position(junk) < jobs.iter().position(moved) && jobs.iter().any(moved), "{jobs:?}");
        s.run("junk.trust", &json!({ "id": "a/INBOX#3" })).unwrap();
        let jobs = s.take_jobs();
        assert!(jobs.iter().any(|j| matches!(j, Job::Junk { path, junk: false, .. } if path == "Junk")), "{jobs:?}");
        assert!(jobs.iter().any(|j| matches!(j, Job::Move { dest, .. } if dest == "INBOX")), "{jobs:?}");
        assert_eq!(s.message("a/INBOX#3").map(|m| m.folder_id.as_str()), Some("a/INBOX"));

        // "Ongewenst" by hand says the same.
        s.run("message.select", &json!({ "id": "a/INBOX#1" })).unwrap();
        s.run("message.junk", &Value::Null).unwrap();
        let jobs = s.take_jobs();
        assert!(
            jobs.iter().position(|j| matches!(j, Job::Junk { junk: true, .. })) < jobs.iter().position(|j| matches!(j, Job::Move { .. })),
            "{jobs:?}"
        );
        assert!(jobs.iter().any(|j| matches!(j, Job::Move { .. })));
    }

    fn mail(n: u32, from: &str, subject: &str) -> RemoteHeader {
        RemoteHeader { header: merel_mime::parse_header(format!("From: {from}\r\nSubject: {subject}\r\n\r\n").as_bytes()), ..header(n, from) }
    }

    #[test]
    fn the_learning_filter_learns_from_the_person_and_files_look_alikes() {
        let mut s = Session::with_accounts(vec![crate::tests::account("a")]);
        s.apply(Event::Connected {
            account_id: "a".into(),
            folders: vec![
                RemoteFolder { path: "INBOX".into(), name: "Inbox".into(), kind: FolderKind::Inbox, selectable: true, parent: None },
                RemoteFolder { path: "Junk".into(), name: "Junk".into(), kind: FolderKind::Junk, selectable: true, parent: None },
            ],
            syncs_items: false,
        });
        s.run("junk.trust", &json!({ "entry": "werk.nl" })).unwrap();
        let mut shown = vec![mail(1, "first@werk.nl", "Hallo")];
        let list =
            |headers: &Vec<RemoteHeader>| Event::Headers { folder_id: "a/INBOX".into(), headers: headers.clone(), offset: 0, limit: HEADER_LIMIT };
        s.apply(list(&shown));
        for n in 2..12 {
            shown.push(mail(n, &format!("collega{n}@werk.nl"), "Planning overleg ontwerp donderdag"));
            shown.push(mail(100 + n, &format!("promo{n}@lucky-prize.biz"), "You won a FREE cash prize, claim now"));
            s.apply(list(&shown));
            s.run("message.select", &json!({ "id": format!("a/INBOX#{}", 100 + n) })).unwrap();
            s.run("message.junk", &Value::Null).unwrap();
        }
        assert!(s.take_learned_dirty());
        assert_eq!((s.learned.junk, s.learned.good), (10, 10), "junk from the person, good mail from the safe senders");
        assert!(s.message("a/INBOX#5").is_some_and(|m| m.folder_id == "a/INBOX"), "a safe sender stays");

        shown.push(mail(200, "deals@lucky-prize.biz", "Claim your FREE prize"));
        shown.push(mail(201, "iemand@elders.de", "Vraag over de offerte"));
        s.apply(list(&shown));
        assert_eq!(s.message("a/INBOX#200").map(|m| m.folder_id.as_str()), Some("a/Junk"), "it looks like the junk");
        assert_eq!(s.message("a/INBOX#201").map(|m| m.folder_id.as_str()), Some("a/INBOX"), "a stranger with other words stays");

        // Dragged back out of Junk: a change of mind it learns from.
        s.run("message.move", &json!({ "id": "a/INBOX#200", "folder_id": "a/INBOX" })).unwrap();
        assert_eq!((s.learned.junk, s.learned.good), (10, 11));

        // Off, it neither files nor learns; forgetting empties it.
        s.run("junk.learning", &json!({ "on": false })).unwrap();
        assert!(s.junk_data().learning_off && s.take_junk_dirty());
        shown.push(mail(202, "more@lucky-prize.biz", "You won a FREE cash prize"));
        s.apply(list(&shown));
        assert_eq!(s.message("a/INBOX#202").map(|m| m.folder_id.as_str()), Some("a/INBOX"));
        s.run("junk.unlearn", &Value::Null).unwrap();
        assert_eq!(s.learned, merel_model::Learned::default());
        assert!(s.take_learned_dirty());
    }

    #[test]
    fn the_level_says_how_far_the_filing_goes() {
        let mut s = Session::with_accounts(vec![crate::tests::account("a")]);
        s.apply(Event::Connected {
            account_id: "a".into(),
            folders: vec![
                RemoteFolder { path: "INBOX".into(), name: "Inbox".into(), kind: FolderKind::Inbox, selectable: true, parent: None },
                RemoteFolder { path: "Junk".into(), name: "Junk".into(), kind: FolderKind::Junk, selectable: true, parent: None },
            ],
            syncs_items: false,
        });
        s.contacts.push(merel_model::Contact {
            id: "c1".into(),
            name: "Sanne de Vries".into(),
            emails: vec!["sanne@example.org".into()],
            ..Default::default()
        });
        let list = |headers: Vec<RemoteHeader>| Event::Headers { folder_id: "a/INBOX".into(), headers, offset: 0, limit: HEADER_LIMIT };
        s.apply(list(vec![header(1, "old@example.org")]));
        let folder = |s: &Session, n: u32| s.message(&format!("a/INBOX#{n}")).map(|m| m.folder_id.clone()).unwrap_or_default();

        // Standard: only the blocked list.
        s.apply(list(vec![header(1, "old@example.org"), header(2, "\"Sanne de Vries\" <sanne@examp1e.org>"), header(3, "shop@store.example")]));
        assert_eq!((folder(&s, 2), folder(&s, 3)), ("a/INBOX".to_string(), "a/INBOX".to_string()));

        assert_eq!(s.run("junk.level", &json!({ "level": "loud" })), Err(CommandError::Param("level")));
        s.run("junk.level", &json!({ "level": "high" })).unwrap();
        assert!(s.take_junk_dirty());
        s.run("junk.level", &json!({ "level": "high" })).unwrap();
        assert!(!s.take_junk_dirty(), "the same level again changes nothing");
        // High: a sender with signs of phishing in the header, not an unknown shop.
        s.apply(list(vec![header(1, "old@example.org"), header(4, "\"Sanne de Vries\" <sanne@examp1e.org>"), header(5, "shop@store.example")]));
        assert_eq!((folder(&s, 4), folder(&s, 5)), ("a/Junk".to_string(), "a/INBOX".to_string()));

        // Safe lists only: everything not from a contact, a safe sender or yourself.
        s.run("junk.level", &json!({ "level": "safe_only" })).unwrap();
        s.run("junk.trust", &json!({ "entry": "store.example" })).unwrap();
        s.apply(list(vec![
            header(1, "old@example.org"),
            header(6, "sanne@example.org"),
            header(7, "shop@store.example"),
            header(8, "A@voorbeeld.nl"),
            header(9, "stranger@elsewhere.example"),
        ]));
        assert_eq!(folder(&s, 6), "a/INBOX", "a contact");
        assert_eq!(folder(&s, 7), "a/INBOX", "a safe sender");
        assert_eq!(folder(&s, 8), "a/INBOX", "your own address");
        assert_eq!(folder(&s, 9), "a/Junk", "a stranger");
        assert!(!s.take_jobs().iter().any(|j| matches!(j, Job::Junk { .. })), "filing by the level is not the person's word");
    }
}
