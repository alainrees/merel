//! Signal as a mail store: the chats of a Signal account, read through the separate program
//! `merel-signal` and shown as messages in one folder, so the list, the reading pane, the chats
//! and search treat them like mail and say they came over Signal.
//!
//! `merel-signal` is AGPL (the Signal libraries are), so Merel never links it: it starts the
//! program and speaks JSON lines with it (see `apps/merel-signal`). The program keeps the
//! conversation in its own encrypted store and passes all of it on each start, then every new
//! message; this side keeps them in memory and only remembers which ones were read.
//!
//! People and groups get addresses under [`DOMAIN`], a reserved name nothing can be mailed to:
//! `<service id>@signal.invalid`, and a group's id as the chat's group id. A chat message to
//! one of them goes out over Signal instead.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use merel_mailbox::{Flag, Mailbox, MailboxError, RemoteFolder, RemoteHeader, Result};
use merel_model::FolderKind;
use merel_secrets::Secret;
use serde::{Deserialize, Serialize};

/// The domain of every Signal address. `.invalid` is reserved: mail to it goes nowhere.
pub const DOMAIN: &str = "signal.invalid";
/// The one folder a Signal account has.
pub const FOLDER: &str = "signal";
/// The environment variable that hands the store's key to the program.
const KEY_VAR: &str = "MEREL_SIGNAL_KEY";
/// How long the program may take to pass on what it stored and what waited on the server.
const FIRST_SYNC: Duration = Duration::from_secs(60);
/// How long a message may take to go out.
const SEND_WAIT: Duration = Duration::from_secs(30);
/// Longest message text kept, in bytes.
const MAX_TEXT: usize = 64 * 1024;
/// How long a call rings at most, after which it is no longer shown as ringing.
const RING_TIME: Duration = Duration::from_secs(120);
/// Most messages kept.
const MAX_MESSAGES: usize = 50_000;
/// Files up to this size come along when a message is opened; bigger ones only by name.
const FETCH_UP_TO: u64 = 25 * 1024 * 1024;
/// Most bytes of fetched files kept in memory; the oldest go first.
const KEEP_FILES: usize = 300 * 1024 * 1024;
/// How long a file may take to come.
const FETCH_WAIT: Duration = Duration::from_secs(90);

/// The program, next to Merel's own (in the app bundle, or `target/` while developing), unless
/// `MEREL_SIGNAL_HELPER` names another.
pub fn helper() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("MEREL_SIGNAL_HELPER").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(path);
    }
    let name = if cfg!(windows) { "merel-signal.exe" } else { "merel-signal" };
    std::env::current_exe().ok().map(|exe| exe.with_file_name(name)).filter(|p| p.is_file())
}

/// The address Merel gives the Signal user with service id `id`.
pub fn address_of(id: &str) -> String {
    // A PNI reads `PNI:<uuid>`; a colon has no place in an address.
    format!("{}@{DOMAIN}", id.trim().to_lowercase().replace(':', "."))
}

/// Whether `email` is a Signal address.
pub fn is_signal_address(email: &str) -> bool {
    email.rsplit_once('@').is_some_and(|(_, domain)| domain.eq_ignore_ascii_case(DOMAIN))
}

/// What the program says, one JSON object per line.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Said {
    Link {
        url: String,
    },
    Linked {
        number: Option<String>,
        id: String,
    },
    Message(Received),
    Reaction(Reaction),
    Receipt {
        sender: String,
        kind: String,
        #[serde(default)]
        timestamps: Vec<u64>,
    },
    Typing {
        sender: String,
        #[serde(default)]
        sender_name: String,
        typing: bool,
    },
    ReadElsewhere {
        #[serde(default)]
        read: Vec<(String, u64)>,
    },
    Settings {
        #[serde(default)]
        read_receipts: Option<bool>,
        #[serde(default)]
        typing_indicators: Option<bool>,
    },
    File {
        id: String,
        #[serde(default)]
        data: String,
        #[serde(default)]
        error: Option<String>,
    },
    /// The account's Signal contacts, to start a chat with.
    Contacts {
        #[serde(default)]
        people: Vec<Person>,
    },
    /// Which address book numbers Merel asked about are on Signal: `name` is empty, the
    /// address book has it.
    Found {
        #[serde(default)]
        people: Vec<Person>,
    },
    /// `calls` says whether this build of the program can call.
    Synced {
        #[serde(default)]
        calls: bool,
    },
    Sent {
        thread: String,
        timestamp: u64,
    },
    /// The chat `thread` was deleted on another device of the account's, as Signal's "Delete
    /// chat" does: it goes here too.
    ChatDeleted {
        thread: String,
    },
    /// The chats pinned on the phone, in its order, as threads.
    Pinned {
        #[serde(default)]
        threads: Vec<String>,
    },
    /// How a call goes.
    Call(CallUpdate),
    /// Whether calls can be made now: the calls program runs and has sound.
    Calls {
        available: bool,
    },
    Error {
        message: String,
    },
}

/// A Signal contact, as the phone shares them: `id` is their service id.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Person {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub number: String,
}

impl Person {
    /// Their address in Merel, as their messages come from.
    pub fn address(&self) -> String {
        address_of(&self.id)
    }
}

/// A message as the program passes it on.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Received {
    pub thread: String,
    #[serde(default)]
    pub thread_name: String,
    #[serde(default)]
    pub group: bool,
    pub sender: String,
    #[serde(default)]
    pub sender_name: String,
    #[serde(default)]
    pub mine: bool,
    pub timestamp: u64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<FileRef>,
    /// The message this one answers.
    #[serde(default)]
    pub quote: Option<QuoteOf>,
    /// For one's own message: how far it came, as the receipts said. Merel's own, not the
    /// program's.
    #[serde(skip)]
    pub delivery: Option<&'static str>,
    /// Set when this is a call rather than a message.
    #[serde(default)]
    pub call: Option<Call>,
    /// When the writer last changed the text; 0 when never.
    #[serde(default)]
    pub edited: u64,
    /// The writer deleted it for everyone: a line says so in its place.
    #[serde(default)]
    pub deleted: bool,
    /// The preview of the link in the text, as the sender's app made it.
    #[serde(default)]
    pub preview: Option<Box<PreviewOf>>,
}

/// A link's preview as the program passes it on: the picture is a file to fetch, like an
/// attachment.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct PreviewOf {
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub date: u64,
    #[serde(default)]
    pub image: Option<FileRef>,
}

/// Most bytes of a preview's picture that Merel fetches.
const PREVIEW_IMAGE_UP_TO: u64 = 2 * 1024 * 1024;

/// A Signal call in a chat. Merel cannot take part in it: it shows who calls and how it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct Call {
    /// Signal's id of the call: news about the same call replaces what was shown before.
    pub id: u64,
    pub kind: CallKind,
    pub state: CallState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallKind {
    Audio,
    Video,
    Group,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallState {
    Ringing,
    Answered,
    Missed,
    Started,
}

impl Call {
    /// What the chat shows for it, in the person's language.
    pub fn text(&self, mine: bool) -> String {
        let key = match (self.kind, self.state, mine) {
            (CallKind::Group, _, _) => "signal-call-group",
            (_, CallState::Ringing, _) => "signal-call-ringing",
            (CallKind::Video, CallState::Missed, false) => "signal-call-missed-video",
            (_, CallState::Missed, false) => "signal-call-missed",
            (CallKind::Video, _, true) => "signal-call-out-video",
            (_, _, true) => "signal-call-out",
            (CallKind::Video, _, false) => "signal-call-in-video",
            (_, _, false) => "signal-call-in",
        };
        format!("📞 {}", merel_i18n::tr(key))
    }

    /// A call that needs no attention: answered, made by the account, or a group call.
    fn settled(&self, mine: bool) -> bool {
        mine || matches!(self.state, CallState::Answered | CallState::Started)
    }
}

/// A file sent with a message: its id to fetch it with, and what it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub size: u64,
    /// A voice message, recorded in the app.
    #[serde(default)]
    pub voice: bool,
}

/// A file going out with a message, its contents in base64.
#[derive(Serialize)]
struct OutFile<'a> {
    name: &'a str,
    mime: &'a str,
    data: String,
    /// A voice message recorded in Merel: Signal shows it with a play button.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    voice: bool,
}

/// The message a message answers, as the program passes it on and is asked to send it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteOf {
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author_name: String,
    pub timestamp: u64,
    #[serde(default)]
    pub text: String,
}

/// A reaction as the program passes it on: `sender` reacted with `emoji` to the message
/// `target_author` sent at `target_timestamp`, or took it back.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Reaction {
    pub thread: String,
    pub sender: String,
    #[serde(default)]
    pub sender_name: String,
    #[serde(default)]
    pub mine: bool,
    pub timestamp: u64,
    pub emoji: String,
    #[serde(default)]
    pub remove: bool,
    pub target_author: String,
    pub target_timestamp: u64,
}

impl Reaction {
    /// The id of the message it is on, as [`Received::id`] makes them.
    fn target(&self) -> String {
        message_id(self.target_timestamp, &self.target_author)
    }
}

/// The id Merel lists a message under: unique, as Signal makes a sender's timestamps unique.
fn message_id(timestamp: u64, sender: &str) -> String {
    format!("{timestamp}.{}", sender.to_lowercase().replace(':', "."))
}

impl Received {
    /// The id Merel lists it under: unique, as Signal makes a sender's timestamps unique. A
    /// call keeps one id from ringing to its end, so its entry changes instead of adding up.
    pub fn id(&self) -> String {
        match self.call {
            Some(call) if call.kind != CallKind::Group => format!("call.{}", call.id),
            _ => message_id(self.timestamp, &self.sender),
        }
    }

    /// The text to show: the message, or what happened with the call.
    fn shown_text(&self) -> String {
        if self.deleted {
            return merel_i18n::tr("signal-deleted");
        }
        match self.call {
            // No news of how it ended (it may have been answered on the phone): just "a call".
            Some(mut call) if call.state == CallState::Ringing && self.age() > RING_TIME => {
                call.state = CallState::Answered;
                call.text(self.mine)
            }
            Some(call) => call.text(self.mine),
            None => self.text.clone(),
        }
    }

    fn age(&self) -> Duration {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        now.saturating_sub(Duration::from_millis(self.timestamp))
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Asked<'a> {
    Send {
        thread: &'a str,
        text: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        quote: Option<QuoteOf>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        files: Vec<OutFile<'a>>,
    },
    Fetch {
        id: &'a str,
    },
    MarkRead {
        author: &'a str,
        timestamps: Vec<u64>,
    },
    React {
        thread: &'a str,
        emoji: &'a str,
        remove: bool,
        target_author: &'a str,
        target_timestamp: u64,
    },
    Edit {
        thread: &'a str,
        timestamp: u64,
        text: &'a str,
    },
    Delete {
        thread: &'a str,
        timestamp: u64,
        everyone: bool,
    },
    Call {
        thread: &'a str,
    },
    Accept {
        call_id: u64,
    },
    HangUp,
    Mute {
        on: bool,
    },
    Discover {
        numbers: &'a [String],
    },
    DeleteChat {
        thread: &'a str,
    },
}

/// How a call in Merel goes, as the program says.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CallUpdate {
    /// The chat with the other person: their Signal address.
    #[serde(deserialize_with = "thread_address_of")]
    pub thread: String,
    #[serde(default)]
    pub name: String,
    pub call_id: u64,
    pub state: CallPhase,
}

fn thread_address_of<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    String::deserialize(d).map(|t| address_of(&t))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallPhase {
    /// Someone calls: ring, and offer to answer.
    Incoming,
    /// Merel calls someone.
    Outgoing,
    /// It rings at the other side.
    Ringing,
    Connecting,
    Connected,
    /// Answered on another device of the account.
    AnsweredElsewhere,
    /// Declined, or busy.
    Declined,
    Ended,
    Failed,
}

impl CallPhase {
    /// Whether the call is over.
    pub fn is_over(self) -> bool {
        matches!(self, CallPhase::AnsweredElsewhere | CallPhase::Declined | CallPhase::Ended | CallPhase::Failed)
    }
}

/// The line to each running program, by the account's own address, for calls: they go past
/// the mail jobs, as they cannot wait.
struct Line {
    stdin: Arc<Mutex<ChildStdin>>,
    messages: Arc<Mutex<Messages>>,
    calls: bool,
}

static LINES: Mutex<Option<HashMap<String, Line>>> = Mutex::new(None);
/// What the programs said about calls, by account address, until Merel takes it.
static UPDATES: Mutex<Vec<(String, CallUpdate)>> = Mutex::new(Vec::new());

fn lines() -> std::sync::MutexGuard<'static, Option<HashMap<String, Line>>> {
    LINES.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether the program of the Signal account with address `me` passed on all it had, and all
/// that waited while Merel was closed. Until then a listing holds only part of the chats, so
/// Merel keeps what it showed. An account without a program running counts as synced.
pub fn synced(me: &str) -> bool {
    catching_up(|set| !set.contains(&me.to_lowercase()))
}

/// Notes whether the program of `me` still passes on what it has.
pub fn set_catching_up(me: &str, on: bool) {
    catching_up(|set| {
        if on {
            set.insert(me.to_lowercase());
        } else {
            set.remove(&me.to_lowercase());
        }
    });
}

static CATCHING_UP: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);

fn catching_up<T>(f: impl FnOnce(&mut std::collections::HashSet<String>) -> T) -> T {
    f(CATCHING_UP.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_or_insert_with(Default::default))
}

/// Whether the Signal account with address `me` can call from here.
pub fn can_call(me: &str) -> bool {
    lines().as_ref().and_then(|l| l.get(&me.to_lowercase())).is_some_and(|l| l.calls)
}

/// The Signal contacts of the account with address `me`, by name, to start a chat with.
pub fn contacts(me: &str) -> Vec<Person> {
    lines().as_ref().and_then(|l| l.get(&me.to_lowercase())).map(|l| lock(&l.messages).contacts.clone()).unwrap_or_default()
}

/// What happened with calls since the last time, with the account address it is about.
pub fn take_call_updates() -> Vec<(String, CallUpdate)> {
    std::mem::take(&mut *UPDATES.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

fn ask(me: &str, asked: &Asked) -> std::result::Result<(), String> {
    let guard = lines();
    let line = guard.as_ref().and_then(|l| l.get(&me.to_lowercase())).ok_or_else(|| merel_i18n::tr("signal-stopped"))?;
    let text = serde_json::to_string(asked).map_err(|e| e.to_string())?;
    let mut stdin = line.stdin.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    writeln!(stdin, "{text}").and_then(|()| stdin.flush()).map_err(|_| merel_i18n::tr("signal-stopped"))
}

/// Calls the person behind the Signal address `to`, from the account `me`.
pub fn call(me: &str, to: &str) -> std::result::Result<(), String> {
    let thread = {
        let guard = lines();
        let line = guard.as_ref().and_then(|l| l.get(&me.to_lowercase())).ok_or_else(|| merel_i18n::tr("signal-stopped"))?;
        let thread = lock(&line.messages).threads.get(&to.to_lowercase()).cloned();
        thread.ok_or_else(|| merel_i18n::tr("signal-unknown"))?
    };
    ask(me, &Asked::Call { thread: &thread })
}

/// Deletes the whole chat with `with` (a person's Signal address, or a group's id) from the
/// account `me`: here, and on the account's other devices, as Signal's "Delete chat" does. The
/// others in the chat keep their messages.
pub fn delete_chat(me: &str, with: &str) -> std::result::Result<(), String> {
    let thread = {
        let guard = lines();
        let line = guard.as_ref().and_then(|l| l.get(&me.to_lowercase())).ok_or_else(|| merel_i18n::tr("signal-stopped"))?;
        let mut messages = lock(&line.messages);
        let thread = if is_signal_address(with) { messages.threads.get(&with.to_lowercase()).cloned() } else { Some(with.to_string()) };
        let thread = thread.ok_or_else(|| merel_i18n::tr("signal-unknown"))?;
        messages.forget(&thread);
        thread
    };
    ask(me, &Asked::DeleteChat { thread: &thread })
}

pub fn accept_call(me: &str, call_id: u64) -> std::result::Result<(), String> {
    ask(me, &Asked::Accept { call_id })
}

/// Ends the call going on, or declines the one ringing.
pub fn hang_up(me: &str) -> std::result::Result<(), String> {
    ask(me, &Asked::HangUp)
}

/// Asks Signal which of `numbers` (as +31612345678) are on Signal, for the account `me`; the
/// answer comes in [`found`].
pub fn discover(me: &str, numbers: &[String]) -> std::result::Result<(), String> {
    ask(me, &Asked::Discover { numbers })
}

/// A chat pinned on the phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pinned {
    /// A group, by its thread (Merel's group id).
    Group(String),
    /// The chat with one person, by their Signal address.
    Person(String),
}

/// The chats the account `me` has pinned on the phone, in its order: `None` until the program
/// could read them.
pub fn pinned(me: &str) -> Option<Vec<Pinned>> {
    let guard = lines();
    let threads = lock(&guard.as_ref()?.get(&me.to_lowercase())?.messages).pinned.clone()?;
    Some(threads.iter().map(|t| pinned_of(t)).collect())
}

/// A group's thread is `g` and 32 hex digits; a person's is their service id, a UUID that
/// may start with `PNI:`.
fn pinned_of(thread: &str) -> Pinned {
    let group = thread.len() == 33 && thread.starts_with('g') && thread[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if group { Pinned::Group(thread.to_string()) } else { Pinned::Person(address_of(thread)) }
}

/// The address book numbers found on Signal so far for the account `me`, with their service id.
pub fn found(me: &str) -> Vec<Person> {
    lines().as_ref().and_then(|l| l.get(&me.to_lowercase())).map(|l| lock(&l.messages).found.clone()).unwrap_or_default()
}

pub fn mute(me: &str, on: bool) -> std::result::Result<(), String> {
    ask(me, &Asked::Mute { on })
}

/// The program running, and what it said so far.
struct Program {
    child: Child,
    said: Receiver<Said>,
}

impl Program {
    fn start(helper: &Path, args: &[&std::ffi::OsStr], key: &Secret) -> std::io::Result<(Program, Option<ChildStdin>)> {
        let mut child =
            Command::new(helper).args(args).env(KEY_VAR, key.expose()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no output"))?;
        let (tx, rx) = channel();
        std::thread::Builder::new().name("signal".into()).spawn(move || read(stdout, &tx))?;
        // What the program notes along the way (never message text) goes to Merel's log.
        if let Some(stderr) = child.stderr.take() {
            std::thread::Builder::new().name("signal-log".into()).spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(std::result::Result::ok) {
                    log::warn!("{}", clean(&line));
                }
            })?;
        }
        Ok((Program { child, said: rx }, stdin))
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read(out: impl std::io::Read, tx: &Sender<Said>) {
    for line in BufReader::new(out).lines() {
        let Ok(line) = line else { break };
        match serde_json::from_str::<Said>(&line) {
            Ok(said) => {
                if tx.send(said).is_err() {
                    break;
                }
            }
            Err(e) => log::warn!("signal: a line Merel does not understand: {e}"),
        }
    }
}

/// Linking Merel to a Signal account, as Signal Desktop does: the program gives a link, the
/// Signal app on the phone scans it as a QR code, and the account is linked.
pub struct Linking {
    program: Program,
}

/// How far linking has come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkStep {
    /// Show this as a QR code.
    Scan(String),
    /// Linked to the account with this phone number and service id.
    Linked {
        number: Option<String>,
        id: String,
    },
    Failed(String),
}

impl Linking {
    /// Starts linking a new store in `dir`, encrypted with `key`; the phone lists the computer
    /// as `device`.
    pub fn start(helper: &Path, dir: &Path, key: &Secret, device: &str) -> std::result::Result<Linking, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let args = [std::ffi::OsStr::new("link"), dir.as_os_str(), std::ffi::OsStr::new(device)];
        let (program, _) = Program::start(helper, &args, key).map_err(|e| e.to_string())?;
        Ok(Linking { program })
    }

    /// What happened since the last call, if anything.
    pub fn poll(&mut self) -> Option<LinkStep> {
        match self.program.said.try_recv() {
            Ok(Said::Link { url }) => Some(LinkStep::Scan(url)),
            Ok(Said::Linked { number, id }) => Some(LinkStep::Linked { number, id }),
            Ok(Said::Error { message }) => Some(LinkStep::Failed(message)),
            Ok(_) => None,
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(LinkStep::Failed(merel_i18n::tr("signal-stopped"))),
        }
    }
}

/// The messages of a Signal account, as far as they came in.
#[derive(Default)]
struct Messages {
    by_id: HashMap<String, Received>,
    /// Who each Signal address is, for sending: the address to the program's thread.
    threads: HashMap<String, String>,
    /// The latest name each person was given, by service id: a name may come only with a later
    /// message (once the phone shared its contacts), and then goes for the earlier ones too.
    names: HashMap<String, String>,
    /// The reactions on each message, by its id: one per person, the latest.
    reactions: HashMap<String, Vec<Reaction>>,
    /// The account's own service id, once a message of its own came.
    me_id: Option<String>,
    /// What the program said since the last listing about receipts, reading elsewhere and
    /// settings, for the mailbox to keep.
    news: Vec<Said>,
    /// The account's Signal contacts, by name.
    contacts: Vec<Person>,
    /// Address book numbers found on Signal.
    found: Vec<Person>,
    /// The chats pinned on the phone, as threads, once the program read them.
    pinned: Option<Vec<String>>,
}

impl Messages {
    fn add(&mut self, m: Received) {
        if self.by_id.len() >= MAX_MESSAGES && !self.by_id.contains_key(&m.id()) {
            return;
        }
        if !m.group {
            self.threads.insert(address_of(&m.thread), m.thread.clone());
            if is_name(&m.thread_name, &m.thread) {
                self.names.insert(m.thread.clone(), m.thread_name.clone());
            }
        }
        if !m.mine && is_name(&m.sender_name, &m.sender) {
            self.names.insert(m.sender.clone(), m.sender_name.clone());
        }
        // News of a call can come in any order (the store passes the newest first): once any
        // device says it was answered, it was.
        if let (Some(new), Some(Received { call: Some(old), .. })) = (m.call, self.by_id.get(&m.id()))
            && old.state == CallState::Answered
            && new.state != CallState::Answered
        {
            return;
        }
        // The store keeps a message and each change to it apart, in any order: a deletion holds,
        // and of the texts the newest.
        if let Some(old) = self.by_id.get(&m.id())
            && (old.deleted || (!m.deleted && old.edited > m.edited))
        {
            return;
        }
        if m.mine {
            self.me_id = Some(m.sender.clone());
        }
        let mut m = m;
        if m.text.len() > MAX_TEXT {
            let mut cut = MAX_TEXT;
            while !m.text.is_char_boundary(cut) {
                cut -= 1;
            }
            m.text.truncate(cut);
        }
        self.by_id.insert(m.id(), m);
    }
}

impl Messages {
    /// Lets go of every message of chat `thread` and the reactions on them.
    fn forget(&mut self, thread: &str) {
        let gone: Vec<String> = self.by_id.iter().filter(|(_, m)| m.thread == thread).map(|(id, _)| id.clone()).collect();
        for id in gone {
            self.by_id.remove(&id);
            self.reactions.remove(&id);
        }
    }

    /// Takes in a reaction: it replaces the sender's earlier one on that message, unless that
    /// one is newer; one taken back goes.
    fn react(&mut self, r: Reaction) {
        if !self.reactions.contains_key(&r.target()) && self.reactions.len() >= MAX_MESSAGES {
            return;
        }
        if !r.mine && is_name(&r.sender_name, &r.sender) {
            self.names.insert(r.sender.clone(), r.sender_name.clone());
        }
        let on = self.reactions.entry(r.target()).or_default();
        if on.iter().any(|o| o.sender == r.sender && o.timestamp > r.timestamp) {
            return;
        }
        on.retain(|o| o.sender != r.sender);
        if !r.remove && on.len() < merel_model::MAX_REACTIONS {
            on.push(r);
        }
    }

    /// The reactions on `m`, named, oldest first.
    fn reactions_on(&self, m: &Received, me: &str) -> Vec<merel_model::Reacted> {
        let mut on: Vec<&Reaction> = self.reactions.get(&m.id()).map(|v| v.iter().collect()).unwrap_or_default();
        on.sort_by_key(|r| r.timestamp);
        on.into_iter()
            .map(|r| merel_model::Reacted {
                emoji: r.emoji.clone(),
                name: if r.mine {
                    me.to_string()
                } else {
                    self.names
                        .get(&r.sender)
                        .cloned()
                        .unwrap_or_else(|| if r.sender_name.is_empty() { r.sender.clone() } else { r.sender_name.clone() })
                },
                mine: r.mine,
            })
            .collect()
    }

    /// `m` with the best names known now: the account's own for what it sent.
    fn named(&self, m: &Received, me: &str) -> Received {
        let name = |id: &str, given: &str| match self.names.get(id) {
            Some(known) if !is_name(given, id) => known.clone(),
            _ => given.to_string(),
        };
        let mut m = m.clone();
        m.sender_name = if m.mine { me.to_string() } else { name(&m.sender, &m.sender_name) };
        if !m.group {
            m.thread_name = name(&m.thread, &m.thread_name);
        }
        if let Some(q) = m.quote.as_mut() {
            q.author_name = if self.me_id.as_deref() == Some(q.author.as_str()) { me.to_string() } else { name(&q.author, &q.author_name) };
        }
        m
    }
}

/// Who is typing now, by service id: their name and when they said so.
static TYPING: Mutex<Option<HashMap<String, (String, Instant)>>> = Mutex::new(None);
/// How long "is typing" holds without news: Signal repeats it every few seconds.
const TYPING_HOLDS: Duration = Duration::from_secs(15);

/// The name of whoever with Signal address `address` is typing to the account now, if anyone.
pub fn typing(address: &str) -> Option<String> {
    let map = TYPING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    map.as_ref()?
        .iter()
        .find(|(id, (_, at))| address_of(id).eq_ignore_ascii_case(address) && at.elapsed() < TYPING_HOLDS)
        .map(|(_, (name, _))| name.clone())
}

fn note_typing(sender: &str, name: &str, on: bool) {
    let mut map = TYPING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let map = map.get_or_insert_with(HashMap::new);
    if on {
        map.insert(sender.to_string(), (name.to_string(), Instant::now()));
    } else {
        map.remove(sender);
    }
}

/// Takes in what the program said that is not a message or a reply to a request.
fn take_news(messages: &Mutex<Messages>, said: Said) -> Option<Said> {
    match said {
        Said::Message(m) => lock(messages).add(m),
        Said::Reaction(r) => lock(messages).react(r),
        Said::Typing { sender, sender_name, typing } => note_typing(&sender, &sender_name, typing),
        Said::ChatDeleted { thread } => lock(messages).forget(&thread),
        Said::Pinned { threads } => lock(messages).pinned = Some(threads),
        news @ (Said::Receipt { .. } | Said::ReadElsewhere { .. } | Said::Settings { .. }) => lock(messages).news.push(news),
        Said::Contacts { people } => {
            let mut m = lock(messages);
            // A chat with any of them can start: their address is their thread.
            for p in &people {
                m.threads.entry(p.address()).or_insert_with(|| p.id.clone());
            }
            m.contacts = people;
        }
        Said::Found { people } => {
            let mut m = lock(messages);
            for p in people {
                m.threads.entry(p.address()).or_insert_with(|| p.id.clone());
                if !m.found.iter().any(|f| f.id == p.id) {
                    m.found.push(p);
                }
            }
        }
        other => return Some(other),
    }
    None
}

/// Whether `name` is a name, not empty or the service id it stands for.
fn is_name(name: &str, id: &str) -> bool {
    !name.trim().is_empty() && !name.eq_ignore_ascii_case(id)
}

/// A linked Signal account, read through the program.
pub struct SignalMailbox {
    program: Program,
    stdin: Arc<Mutex<ChildStdin>>,
    messages: Arc<Mutex<Messages>>,
    /// What came from the program besides messages, for [`SignalMailbox::send`].
    replies: Receiver<Said>,
    /// The account's own address and name.
    me: String,
    me_name: String,
    flags: Flags,
    /// Set when the program stopped, with why: the next listing fails, so Merel connects again.
    stopped: Arc<Mutex<Option<String>>>,
    /// Files fetched, by id, oldest first.
    files: std::collections::VecDeque<(String, Arc<[u8]>)>,
}

impl SignalMailbox {
    /// Starts the program on the store in `dir` and waits until it passed on everything it has.
    pub fn connect(helper: &Path, dir: &Path, key: &Secret, me: &merel_model::Address) -> Result<SignalMailbox> {
        let unreachable = |reason: String| MailboxError::Connect { host: "Signal".into(), reason };
        let args = [std::ffi::OsStr::new("run"), dir.as_os_str()];
        let (mut program, stdin) = Program::start(helper, &args, key).map_err(|e| unreachable(e.to_string()))?;
        let stdin = stdin.ok_or_else(|| unreachable("no input".into()))?;
        let messages = Arc::new(Mutex::new(Messages::default()));
        let deadline = Instant::now() + FIRST_SYNC;
        let mut calls = false;
        let mut synced = false;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match program.said.recv_timeout(left) {
                Ok(Said::Synced { calls: c }) => {
                    calls = c;
                    synced = true;
                    break;
                }
                Ok(Said::Error { message }) => return Err(unreachable(message)),
                Ok(said) => {
                    take_news(&messages, said);
                }
                // Slow, not broken: what came so far is shown, the rest follows.
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return Err(unreachable(merel_i18n::tr("signal-stopped"))),
            }
        }
        // From here on a thread takes in the messages as they come; the rest is for `send`.
        let (tx, replies) = channel();
        let said = std::mem::replace(&mut program.said, channel().1);
        let into = messages.clone();
        let account = me.email().to_lowercase();
        let stdin = Arc::new(Mutex::new(stdin));
        lines().get_or_insert_with(HashMap::new).insert(account.clone(), Line { stdin: stdin.clone(), messages: messages.clone(), calls });
        set_catching_up(&account, !synced);
        let stopped = Arc::new(Mutex::new(None));
        let stop = stopped.clone();
        std::thread::Builder::new()
            .name("signal-in".into())
            .spawn(move || {
                let mut last_error = None;
                for s in said {
                    let s = match s {
                        Said::Call(update) => {
                            UPDATES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((account.clone(), update));
                            continue;
                        }
                        Said::Synced { calls } => {
                            if let Some(line) = lines().as_mut().and_then(|l| l.get_mut(&account)) {
                                line.calls = calls;
                            }
                            set_catching_up(&account, false);
                            continue;
                        }
                        Said::Calls { available: calls } => {
                            if let Some(line) = lines().as_mut().and_then(|l| l.get_mut(&account)) {
                                line.calls = calls;
                            }
                            continue;
                        }
                        s => s,
                    };
                    match take_news(&into, s) {
                        None => {}
                        Some(other) => {
                            if let Said::Error { message } = &other {
                                log::warn!("signal: {}", clean(message));
                                last_error = Some(message.clone());
                            }
                            // Nobody waits for a reply between sends; that is fine.
                            let _ = tx.send(other);
                        }
                    }
                }
                *stop.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(last_error.unwrap_or_else(|| merel_i18n::tr("signal-stopped")));
            })
            .map_err(|e| unreachable(e.to_string()))?;
        Ok(SignalMailbox {
            program,
            stdin,
            messages,
            replies,
            me: me.email().to_string(),
            me_name: me.display().to_string(),
            flags: Flags::open(dir),
            stopped,
            files: std::collections::VecDeque::new(),
        })
    }

    fn header(&self, messages: &Messages, m: &Received) -> RemoteHeader {
        let id = m.id();
        let mut named = messages.named(m, &self.me_name);
        named.delivery = self.delivery(&named);
        let raw = message(&named, &self.me, &messages.reactions_on(m, &self.me_name));
        RemoteHeader {
            seen: m.mine || m.call.is_some_and(|c| c.settled(m.mine)) || self.flags.has(Flag::Seen, &id),
            flagged: self.flags.has(Flag::Flagged, &id),
            answered: false,
            size: u32::try_from(raw.len()).unwrap_or(u32::MAX),
            has_attachments: !m.attachments.is_empty(),
            header: merel_mime::parse_header(&raw),
            date: i64::try_from(m.timestamp / 1000).unwrap_or_default(),
            categories: Vec::new(),
            id,
        }
    }

    fn listed(&self, keep: impl Fn(&Received) -> bool, offset: u32, limit: u32) -> Vec<RemoteHeader> {
        let messages = lock(&self.messages);
        let mut all: Vec<&Received> = messages.by_id.values().filter(|m| keep(m)).collect();
        all.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then_with(|| a.sender.cmp(&b.sender)));
        all.into_iter().skip(offset as usize).take(limit as usize).map(|m| self.header(&messages, m)).collect()
    }

    /// Passes `asked` to the program and waits until what it sent to `thread` went out.
    fn ask(&mut self, asked: &Asked<'_>, thread: &str) -> Result<bool> {
        let line = serde_json::to_string(asked).map_err(|e| MailboxError::Protocol(e.to_string()))?;
        self.write_line(&line).map_err(|_| MailboxError::Protocol(merel_i18n::tr("signal-stopped")))?;
        let deadline = Instant::now() + SEND_WAIT;
        loop {
            match self.replies.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Said::Sent { thread: t, .. }) if t == thread => return Ok(true),
                Ok(Said::Error { message }) => return Err(MailboxError::Protocol(message)),
                Ok(_) => {}
                Err(_) => return Err(MailboxError::Protocol(merel_i18n::tr("signal-no-answer"))),
            }
        }
    }

    /// How far one's own message `m` came: `read`, `delivered` or nothing yet.
    fn delivery(&self, m: &Received) -> Option<&'static str> {
        if !m.mine {
            None
        } else if self.flags.has_tag("read", &m.id()) {
            Some("read")
        } else if self.flags.has_tag("delivered", &m.id()) {
            Some("delivered")
        } else {
            None
        }
    }

    /// Keeps what the program said about receipts, reading on the phone and settings, in the
    /// file next to the store, so it holds after a restart.
    fn keep_news(&mut self) {
        let (news, me_id) = {
            let mut messages = lock(&self.messages);
            (std::mem::take(&mut messages.news), messages.me_id.clone())
        };
        for said in news {
            match said {
                Said::Receipt { kind, timestamps, .. } => {
                    let Some(me) = me_id.as_deref() else { continue };
                    for ts in timestamps {
                        let id = message_id(ts, me);
                        self.flags.set_tag("delivered", &id, true);
                        if kind == "read" {
                            self.flags.set_tag("read", &id, true);
                        }
                    }
                }
                Said::ReadElsewhere { read } => {
                    for (author, ts) in read {
                        self.flags.set(Flag::Seen, &message_id(ts, &author), true);
                    }
                }
                Said::Settings { read_receipts: Some(on), .. } => self.flags.set_tag("on", "read-receipts", on),
                _ => {}
            }
        }
    }

    /// Writes one line to the program; calls write to it from other threads too.
    fn write_line(&self, line: &str) -> std::io::Result<()> {
        let mut stdin = self.stdin.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        writeln!(stdin, "{line}").and_then(|()| stdin.flush())
    }

    /// The contents of file `id`, from memory or from the program; `None` when it cannot come.
    fn fetch(&mut self, id: &str) -> Option<Arc<[u8]>> {
        if let Some((_, bytes)) = self.files.iter().find(|(f, _)| f == id) {
            return Some(bytes.clone());
        }
        let line = serde_json::to_string(&Asked::Fetch { id }).ok()?;
        self.write_line(&line).ok()?;
        let deadline = Instant::now() + FETCH_WAIT;
        loop {
            match self.replies.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Said::File { id: got, data, error }) if got == id => {
                    if let Some(e) = error {
                        log::warn!("signal: a file did not come: {}", clean(&e));
                        return None;
                    }
                    let bytes: Arc<[u8]> = base64::engine::general_purpose::STANDARD.decode(data.as_bytes()).ok()?.into();
                    self.files.push_back((id.to_string(), bytes.clone()));
                    while self.files.iter().map(|(_, b)| b.len()).sum::<usize>() > KEEP_FILES && self.files.len() > 1 {
                        self.files.pop_front();
                    }
                    return Some(bytes);
                }
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }

    /// Reacts with `emoji` to the message with Message-ID `to`; no emoji takes the account's
    /// reaction on it back.
    fn react(&mut self, to: &str, emoji: &str) -> Result<bool> {
        let id = to.trim().trim_matches(['<', '>']).strip_suffix(&format!("@{DOMAIN}")).unwrap_or_default().to_string();
        let (thread, author, timestamp, emoji, remove) = {
            let messages = lock(&self.messages);
            let m = messages.by_id.get(&id).ok_or_else(|| MailboxError::NotFound(id.clone()))?;
            // Signal takes a reaction back by naming its emoji.
            let mine = messages.reactions.get(&id).and_then(|on| on.iter().find(|r| r.mine)).map(|r| r.emoji.clone());
            let (emoji, remove) = match (emoji.is_empty(), mine) {
                (false, _) => (emoji.to_string(), false),
                (true, Some(old)) => (old, true),
                (true, None) => return Ok(true),
            };
            (m.thread.clone(), m.sender.clone(), m.timestamp, emoji, remove)
        };
        if emoji.len() > merel_model::MAX_EMOJI {
            return Err(MailboxError::Protocol(merel_i18n::tr("signal-cannot")));
        }
        self.ask(&Asked::React { thread: &thread, emoji: &emoji, remove, target_author: &author, target_timestamp: timestamp }, &thread)
    }
}

impl SignalMailbox {
    /// The chat and time of the account's own message with Message-ID `of`, to change it.
    fn own(&self, of: &str) -> Result<(String, u64)> {
        let id = of.trim().trim_matches(['<', '>']).strip_suffix(&format!("@{DOMAIN}")).unwrap_or_default();
        let messages = lock(&self.messages);
        let m = messages.by_id.get(id).ok_or_else(|| MailboxError::NotFound(id.to_string()))?;
        if !m.mine || m.deleted || m.call.is_some() {
            return Err(not_here());
        }
        Ok((m.thread.clone(), m.timestamp))
    }
}

fn lock(m: &Mutex<Messages>) -> std::sync::MutexGuard<'_, Messages> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn only_folder(folder: &str) -> Result<()> {
    if folder == FOLDER { Ok(()) } else { Err(MailboxError::NotFound(folder.to_string())) }
}

fn not_here() -> MailboxError {
    MailboxError::Protocol(merel_i18n::tr("signal-cannot"))
}

impl Mailbox for SignalMailbox {
    fn folders(&mut self) -> Result<Vec<RemoteFolder>> {
        Ok(vec![RemoteFolder { path: FOLDER.into(), name: "Signal".into(), kind: FolderKind::Inbox, selectable: true, parent: None }])
    }

    fn headers(&mut self, folder: &str, offset: u32, limit: u32) -> Result<Vec<RemoteHeader>> {
        only_folder(folder)?;
        if let Some(why) = self.stopped.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() {
            return Err(MailboxError::Connect { host: "Signal".into(), reason: why });
        }
        self.keep_news();
        Ok(self.listed(|_| true, offset, limit))
    }

    fn search(&mut self, folder: &str, query: &str, limit: u32) -> Result<Vec<RemoteHeader>> {
        only_folder(folder)?;
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let found = |m: &Received| {
            let text = format!("{} {} {}", m.text, m.sender_name, m.thread_name).to_lowercase();
            words.iter().all(|w| text.contains(w.as_str()))
        };
        Ok(self.listed(found, 0, limit))
    }

    fn body(&mut self, folder: &str, id: &str) -> Result<Vec<u8>> {
        only_folder(folder)?;
        let (m, reactions) = {
            let messages = lock(&self.messages);
            let m = messages.by_id.get(id).ok_or_else(|| MailboxError::NotFound(id.to_string()))?;
            (messages.named(m, &self.me_name), messages.reactions_on(m, &self.me_name))
        };
        let mut m = m;
        m.delivery = self.delivery(&m);
        // The files come along, as Signal shows pictures in the chat; very big ones by name only.
        let files: Vec<(FileRef, Option<Arc<[u8]>>)> =
            m.attachments.iter().map(|f| (f.clone(), if f.size <= FETCH_UP_TO { self.fetch(&f.id) } else { None })).collect();
        // The picture the sender's app took from the page, never the page itself.
        // Signal apps do not always say what kind of picture it is: the bytes say it.
        let image = m.preview.as_ref().and_then(|p| p.image.clone()).filter(|f| f.size <= PREVIEW_IMAGE_UP_TO);
        let fetched = image.and_then(|f| {
            let bytes = self.fetch(&f.id)?;
            let mime = picture_kind(&bytes)?;
            Some((FileRef { mime: mime.into(), ..f }, bytes))
        });
        let fetched = fetched.as_ref().map(|(f, b)| (f, b.clone()));
        Ok(message_with(&m, &self.me, &reactions, &files, fetched))
    }

    fn set_flag(&mut self, folder: &str, id: &str, flag: Flag, on: bool) -> Result<()> {
        only_folder(folder)?;
        let newly_read = flag == Flag::Seen && on && !self.flags.has(Flag::Seen, id);
        self.flags.set(flag, id, on);
        // As Signal does, the sender hears it was read, unless the account turned read
        // receipts off on the phone (or Merel has not heard the setting yet).
        if newly_read && self.flags.has_tag("on", "read-receipts") {
            let theirs = lock(&self.messages).by_id.get(id).filter(|m| !m.mine).map(|m| (m.sender.clone(), m.timestamp));
            if let Some((author, ts)) = theirs
                && let Ok(line) = serde_json::to_string(&Asked::MarkRead { author: &author, timestamps: vec![ts] })
            {
                let _ = self.write_line(&line);
            }
        }
        Ok(())
    }

    fn move_to(&mut self, _folder: &str, _id: &str, _dest: &str) -> Result<()> {
        Err(not_here())
    }

    fn append(&mut self, _folder: &str, _message: &[u8]) -> Result<()> {
        Err(not_here())
    }

    /// Sends the text of a chat message over Signal, to the group it names or the one person
    /// it is to.
    fn send(&mut self, raw: &[u8]) -> Result<bool> {
        let header = merel_mime::parse_header(raw);
        if let Some(to) = header.chat.as_ref().and_then(|c| c.reaction_to.clone()) {
            return self.react(&to, merel_mime::parse_body(raw).text.trim());
        }
        if let Some(of) = header.chat.as_ref().and_then(|c| c.edit_of.clone()) {
            let (thread, timestamp) = self.own(&of)?;
            let text = merel_mime::parse_body(raw).text.trim_end().to_string();
            return self.ask(&Asked::Edit { thread: &thread, timestamp, text: &text }, &thread);
        }
        if let Some(of) = header.chat.as_ref().and_then(|c| c.delete_of.clone()) {
            let (thread, timestamp) = self.own(&of)?;
            return self.ask(&Asked::Delete { thread: &thread, timestamp, everyone: true }, &thread);
        }
        let thread = match header.chat.as_ref().and_then(|c| c.group_id.clone()) {
            Some(group) => group,
            None => {
                let [to] = header.to.as_slice() else { return Err(MailboxError::Protocol(merel_i18n::tr("signal-one-person"))) };
                let threads = &lock(&self.messages).threads;
                threads.get(&to.email().to_lowercase()).cloned().ok_or_else(|| MailboxError::Protocol(merel_i18n::tr("signal-unknown")))?
            }
        };
        let text = merel_mime::parse_body(raw).text.trim_end().to_string();
        let quote = header.chat.as_ref().and_then(|c| c.quote.as_ref()).and_then(|q| {
            let id = q.message_id.trim().trim_matches(['<', '>']).strip_suffix(&format!("@{DOMAIN}"))?.to_string();
            let messages = lock(&self.messages);
            let m = messages.by_id.get(&id)?;
            Some(QuoteOf {
                author: m.sender.clone(),
                author_name: String::new(),
                timestamp: m.timestamp,
                text: m.text.chars().take(merel_model::MAX_QUOTE).collect(),
            })
        });
        let body = merel_mime::parse_body(raw);
        let voice = header.chat.as_ref().is_some_and(|c| c.voice);
        let files: Vec<OutFile<'_>> = body
            .attachments
            .iter()
            .map(|a| OutFile {
                name: &a.name,
                mime: &a.mime,
                data: base64::engine::general_purpose::STANDARD.encode(&a.bytes),
                voice: voice && a.mime.starts_with("audio/"),
            })
            .collect();
        self.ask(&Asked::Send { thread: &thread, text: &text, quote, files }, &thread)
    }

    fn create_folder(&mut self, _parent: Option<&str>, _name: &str) -> Result<()> {
        Err(not_here())
    }

    fn rename_folder(&mut self, _folder: &str, _name: &str) -> Result<()> {
        Err(not_here())
    }

    fn delete_folder(&mut self, _folder: &str) -> Result<()> {
        Err(not_here())
    }

    /// Deletes the message on this device only, as Signal's "Delete for me": it stays with
    /// the others in the chat.
    fn delete_message(&mut self, folder: &str, id: &str) -> Result<()> {
        only_folder(folder)?;
        let (thread, timestamp) = {
            let messages = lock(&self.messages);
            let m = messages.by_id.get(id).ok_or_else(|| MailboxError::NotFound(id.to_string()))?;
            (m.thread.clone(), m.timestamp)
        };
        self.ask(&Asked::Delete { thread: &thread, timestamp, everyone: false }, &thread)?;
        lock(&self.messages).by_id.remove(id);
        Ok(())
    }

    fn empty_folder(&mut self, _folder: &str) -> Result<()> {
        Err(not_here())
    }

    fn set_categories(&mut self, _folder: &str, _id: &str, _categories: &[String], _removed: &[String]) -> Result<()> {
        Err(not_here())
    }

    fn logout(mut self: Box<Self>) {
        if let Some(lines) = lines().as_mut() {
            lines.remove(&self.me.to_lowercase());
        }
        self.program.stop();
    }
}

/// The message as mail: the text as a plain part, from the sender to the account, with the
/// chat headers that put it in its chat.
fn message(m: &Received, me: &str, reactions: &[merel_model::Reacted]) -> Vec<u8> {
    let files: Vec<(FileRef, Option<Arc<[u8]>>)> = m.attachments.iter().map(|f| (f.clone(), None)).collect();
    message_with(m, me, reactions, &files, None)
}

/// The message with its files: those fetched as attachments, the others named in the text.
fn message_with(
    m: &Received,
    me: &str,
    reactions: &[merel_model::Reacted],
    files: &[(FileRef, Option<Arc<[u8]>>)],
    preview_image: Option<(&FileRef, Arc<[u8]>)>,
) -> Vec<u8> {
    let from = if m.mine { me.to_string() } else { address_of(&m.sender) };
    let to = if m.mine { thread_address(m) } else { me.to_string() };
    let from_name = if m.sender_name.is_empty() { &m.sender } else { &m.sender_name };
    let date = chrono::DateTime::from_timestamp_millis(i64::try_from(m.timestamp).unwrap_or_default()).unwrap_or_default().to_rfc2822();
    let mut text = m.shown_text();
    for (f, bytes) in files {
        if bytes.is_none() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("[{}: {}]", merel_i18n::tr("signal-attachment"), clean(&file_name(f))));
        }
    }
    let mut out = String::new();
    out.push_str(&format!("From: {} <{from}>\r\n", word(from_name)));
    if m.group || !m.mine {
        out.push_str(&format!("To: <{to}>\r\n"));
    } else {
        out.push_str(&format!("To: {} <{to}>\r\n", word(&m.thread_name)));
    }
    out.push_str(&format!("Subject: {}\r\n", word(&merel_mime::preview(&m.shown_text(), 80))));
    out.push_str(&format!("Date: {date}\r\n"));
    out.push_str(&format!("Message-ID: <{}@{DOMAIN}>\r\n", m.id()));
    out.push_str("Chat-Version: 1.0\r\n");
    if m.group {
        out.push_str(&format!("Chat-Group-ID: {}\r\n", m.thread));
        if !m.thread_name.is_empty() {
            out.push_str(&format!("Chat-Group-Name: {}\r\n", word(&m.thread_name)));
        }
    }
    if let Some(d) = m.delivery {
        out.push_str(&format!("Merel-Delivery: {d}\r\n"));
    }
    if m.edited > 0 {
        out.push_str("Merel-Edited: yes\r\n");
    }
    if m.deleted {
        out.push_str("Merel-Deleted: yes\r\n");
    }
    if m.attachments.iter().any(|f| f.voice) {
        out.push_str("Merel-Voice: yes\r\n");
    }
    if let Some(q) = &m.quote {
        let name = if q.author_name.is_empty() { q.author.clone() } else { q.author_name.clone() };
        let text: String = q.text.chars().take(merel_model::MAX_QUOTE).collect();
        let quoted = merel_model::Quoted { message_id: format!("<{}@{DOMAIN}>", message_id(q.timestamp, &q.author)), name, text };
        out.push_str(&format!("Merel-Quote: {}\r\n", fold(&quoted.header())));
    }
    if let Some(p) = m.preview.as_ref().filter(|_| !m.deleted) {
        let preview = merel_model::LinkPreview {
            url: p.url.clone(),
            title: p.title.chars().take(merel_model::MAX_PREVIEW_TEXT).collect(),
            description: p.description.chars().take(merel_model::MAX_PREVIEW_TEXT).collect(),
            date: i64::try_from(p.date).unwrap_or_default(),
            image: preview_image.as_ref().map(|(f, _)| preview_name(f)).unwrap_or_default(),
        };
        out.push_str(&format!("Merel-Preview: {}\r\n", fold(&preview.header())));
        // Says there is a picture to fetch. It also makes the listed size differ from 0.1.44's,
        // which kept such messages without their picture, so Merel fetches them again.
        if p.image.is_some() {
            out.push_str("Merel-Preview-Picture: yes\r\n");
        }
    }
    if !reactions.is_empty() {
        let value = merel_model::Reacted::header(reactions);
        out.push_str(&format!("Merel-Reactions: {}\r\n", fold(&value)));
    }
    out.push_str("MIME-Version: 1.0\r\n");
    let mut fetched: Vec<(&FileRef, &Arc<[u8]>)> = files.iter().filter_map(|(f, b)| b.as_ref().map(|b| (f, b))).collect();
    if let Some((f, b)) = preview_image.as_ref().filter(|_| m.preview.is_some() && !m.deleted) {
        fetched.push((f, b));
    }
    let boundary = format!("merel-signal-{}", m.id().replace(['.', '-'], ""));
    if !fetched.is_empty() {
        out.push_str(&format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n"));
    }
    out.push_str("Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
    push_base64(&mut out, text.replace('\n', "\r\n").as_bytes());
    for (f, bytes) in &fetched {
        let mime = if f.mime.contains('/') && f.mime.chars().all(|c| c.is_ascii_graphic()) { f.mime.as_str() } else { "application/octet-stream" };
        out.push_str(&format!(
            "--{boundary}\r\nContent-Type: {mime}\r\nContent-Disposition: attachment; filename*=utf-8''{}\r\nContent-Transfer-Encoding: base64\r\n\r\n",
            percent(&if m.preview.as_ref().and_then(|p| p.image.as_ref()).is_some_and(|p| p.id == f.id) { preview_name(f) } else { file_name(f) })
        ));
        push_base64(&mut out, bytes);
    }
    if !fetched.is_empty() {
        out.push_str(&format!("--{boundary}--\r\n"));
    }
    out.into_bytes()
}

/// `bytes` in base64, in lines of 76.
fn push_base64(out: &mut String, bytes: &[u8]) {
    let body = base64::engine::general_purpose::STANDARD.encode(bytes);
    for chunk in body.as_bytes().chunks(76) {
        out.push_str(&String::from_utf8_lossy(chunk));
        out.push_str("\r\n");
    }
}

/// A file's name, or one made from its kind when it came without (a photo taken in Signal).
/// The kind of picture `bytes` hold, from their first bytes; `None` when they hold none Merel
/// shows.
fn picture_kind(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// The attachment name a preview's picture travels under, so the chat finds it and does not
/// list it among the files.
fn preview_name(f: &FileRef) -> String {
    let ext = match f.mime.as_str() {
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "jpg",
    };
    format!("{}.{ext}", merel_model::PREVIEW_IMAGE)
}

fn file_name(f: &FileRef) -> String {
    let name = clean(f.name.trim());
    if !name.is_empty() {
        return name;
    }
    let ext = match f.mime.as_str() {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "video/mp4" => "mp4",
        "audio/aac" => "aac",
        "audio/mp4" | "audio/x-m4a" => "m4a",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "application/pdf" => "pdf",
        _ => "bin",
    };
    let kind = if f.voice {
        "spraakbericht"
    } else if f.mime.starts_with("image/") {
        "foto"
    } else if f.mime.starts_with("audio/") {
        "audio"
    } else if f.mime.starts_with("video/") {
        "video"
    } else {
        "bestand"
    };
    format!("{kind}.{ext}")
}

/// `s` for a `filename*` parameter (RFC 2231): everything but plain letters, digits and a few
/// marks as `%XX`.
fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_') { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// A long base64 header value over several lines.
fn fold(value: &str) -> String {
    value.as_bytes().chunks(76).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("\r\n ")
}

/// Where a message sent in a chat between two people went: the other person.
fn thread_address(m: &Received) -> String {
    if m.group { format!("{}@{DOMAIN}", m.thread) } else { address_of(&m.thread) }
}

/// Names and file names without line breaks or other control characters.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// `s` as an encoded word, so any name or text fits in a header.
fn word(s: &str) -> String {
    format!("=?utf-8?b?{}?=", base64::engine::general_purpose::STANDARD.encode(clean(s)))
}

/// Which messages were read or flagged, kept in a file next to the store. Only hashes of the
/// ids go there, so the file says nothing about who wrote.
struct Flags {
    path: Option<PathBuf>,
    on: HashSet<String>,
}

impl Flags {
    fn open(dir: &Path) -> Flags {
        let path = dir.join("merel-flags.json");
        let on = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Flags { path: Some(path), on }
    }

    fn key(flag: Flag, id: &str) -> String {
        Flags::tag_key(
            match flag {
                Flag::Seen => "seen",
                Flag::Flagged => "flagged",
            },
            id,
        )
    }

    fn tag_key(tag: &str, id: &str) -> String {
        use sha2::Digest as _;
        let hash = sha2::Sha256::digest(format!("{tag}:{id}").as_bytes());
        hash[..12].iter().map(|b| format!("{b:02x}")).collect()
    }

    fn has(&self, flag: Flag, id: &str) -> bool {
        self.on.contains(&Flags::key(flag, id))
    }

    fn set(&mut self, flag: Flag, id: &str, on: bool) {
        self.set_key(Flags::key(flag, id), on);
    }

    /// Whether `id` carries `tag`: `delivered` and `read` for one's own messages, `on` for
    /// a setting.
    fn has_tag(&self, tag: &str, id: &str) -> bool {
        self.on.contains(&Flags::tag_key(tag, id))
    }

    fn set_tag(&mut self, tag: &str, id: &str, on: bool) {
        self.set_key(Flags::tag_key(tag, id), on);
    }

    fn set_key(&mut self, key: String, on: bool) {
        let changed = if on { self.on.insert(key) } else { self.on.remove(&key) };
        if changed
            && let Some(path) = &self.path
            && let Ok(bytes) = serde_json::to_vec(&self.on)
            && let Err(e) = std::fs::write(path, bytes)
        {
            log::warn!("signal: could not keep what was read: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn received(text: &str) -> Received {
        Received {
            thread: "1b2c".into(),
            thread_name: "Jan".into(),
            group: false,
            sender: "1b2c".into(),
            sender_name: "Jan de Vries".into(),
            mine: false,
            timestamp: 1_761_681_600_123,
            text: text.into(),
            attachments: Vec::new(),
            call: None,
            quote: None,
            delivery: None,
            edited: 0,
            deleted: false,
            preview: None,
        }
    }

    #[test]
    fn the_phones_pins_are_kept_and_tell_groups_from_people() {
        let messages = Mutex::new(Messages::default());
        let group = format!("g{}", "0a".repeat(16));
        let said: Said = serde_json::from_str(&format!(r#"{{"type":"pinned","threads":["{group}","PNI:1B2C"]}}"#)).unwrap();
        assert_eq!(take_news(&messages, said), None);
        let pinned: Vec<Pinned> = lock(&messages).pinned.clone().unwrap().iter().map(|t| pinned_of(t)).collect();
        assert_eq!(pinned, vec![Pinned::Group(group), Pinned::Person(address_of("PNI:1B2C"))]);
        // A person whose id happens to start with a g is no group.
        assert_eq!(pinned_of("gabc"), Pinned::Person(address_of("gabc")));
    }

    #[test]
    fn a_change_holds_whichever_order_the_store_passes_it_in() {
        let mut messages = Messages::default();
        let first = received("Tot morgen");
        let mut changed = received("Tot overmorgen");
        changed.edited = 1_761_681_700_000;
        messages.add(changed.clone());
        messages.add(first.clone());
        assert_eq!(messages.by_id[&first.id()].text, "Tot overmorgen");
        let mut gone = received("");
        gone.deleted = true;
        messages.add(gone);
        messages.add(changed);
        messages.add(first.clone());
        let left = &messages.by_id[&first.id()];
        assert!(left.deleted);
        let raw = message(left, "me@signal.invalid", &[]);
        let header = merel_mime::parse_header(&raw);
        assert!(header.chat.as_ref().is_some_and(|c| c.deleted && !c.edited));
        assert_eq!(merel_mime::parse_body(&raw).text.trim_end(), merel_i18n::tr("signal-deleted"));
    }

    #[test]
    fn a_chat_deleted_on_the_phone_goes_here_too_and_only_that_chat() {
        let messages = Mutex::new(Messages::default());
        let jan = received("Tot morgen");
        let mut piet = received("Hoi");
        piet.thread = "3d4e".into();
        piet.sender = "3d4e".into();
        take_news(&messages, Said::Message(jan.clone()));
        take_news(&messages, Said::Message(piet.clone()));
        let r = Reaction {
            thread: "1b2c".into(),
            sender: "1b2c".into(),
            sender_name: String::new(),
            mine: false,
            timestamp: 1,
            emoji: "👍".into(),
            remove: false,
            target_author: jan.sender.clone(),
            target_timestamp: jan.timestamp,
        };
        take_news(&messages, Said::Reaction(r));
        assert_eq!(take_news(&messages, Said::ChatDeleted { thread: "1b2c".into() }), None);
        let left = lock(&messages);
        assert!(!left.by_id.contains_key(&jan.id()) && !left.reactions.contains_key(&jan.id()));
        assert!(left.by_id.contains_key(&piet.id()), "the other chat stays");
    }

    #[test]
    fn a_voice_message_says_so_and_gets_a_name() {
        let mut m = received("");
        m.attachments = vec![FileRef { id: "v1".into(), name: String::new(), mime: "audio/aac".into(), size: 9000, voice: true }];
        let header = merel_mime::parse_header(&message(&m, "me@signal.invalid", &[]));
        assert!(header.chat.is_some_and(|c| c.voice));
        assert_eq!(file_name(&m.attachments[0]), "spraakbericht.aac");
    }

    #[test]
    fn a_changed_message_says_so() {
        let mut m = received("Tot overmorgen");
        m.edited = 1_761_681_700_000;
        let header = merel_mime::parse_header(&message(&m, "me@signal.invalid", &[]));
        assert!(header.chat.is_some_and(|c| c.edited && !c.deleted));
    }

    #[test]
    fn a_message_reads_as_a_chat_message_from_the_sender() {
        let raw = message(&received("Hoi, kom je morgen ook?\nGroet"), "me@signal.invalid", &[]);
        let header = merel_mime::parse_header(&raw);
        assert_eq!(header.from.as_ref().map(|a| a.email().to_string()).as_deref(), Some("1b2c@signal.invalid"));
        assert_eq!(header.from.as_ref().map(|a| a.display().to_string()).as_deref(), Some("Jan de Vries"));
        assert_eq!(header.date, Some(1_761_681_600));
        assert!(header.chat.is_some_and(|c| c.group_id.is_none()));
        assert_eq!(merel_mime::parse_body(&raw).text.replace("\r\n", "\n").trim_end(), "Hoi, kom je morgen ook?\nGroet");
    }

    #[test]
    fn a_group_message_carries_the_group() {
        let mut m = received("Wie neemt de taart mee?");
        m.group = true;
        m.thread = "g0123abcd".into();
        m.thread_name = "Familie".into();
        let header = merel_mime::parse_header(&message(&m, "me@signal.invalid", &[]));
        let chat = header.chat.unwrap_or_default();
        assert_eq!(chat.group_id.as_deref(), Some("g0123abcd"));
        assert_eq!(chat.group_name.as_deref(), Some("Familie"));
    }

    #[test]
    fn a_name_cannot_add_a_header() {
        let mut m = received("x");
        m.sender_name = "Jan\r\nBcc: a@b.nl".into();
        let raw = String::from_utf8(message(&m, "me@signal.invalid", &[])).unwrap_or_default();
        assert!(!raw.lines().any(|l| l.starts_with("Bcc")));
    }

    #[test]
    fn a_name_that_comes_later_names_the_earlier_messages_too() {
        let mut messages = Messages::default();
        let mut first = received("Heb ik de borrel gemist?");
        first.mine = true;
        first.sender = "me".into();
        first.sender_name = "me".into();
        first.thread_name = "1b2c".into();
        messages.add(first.clone());
        let mut answer = received("Die komt nog.");
        answer.sender_name = "Maarten".into();
        answer.thread_name = "1b2c".into();
        answer.timestamp += 1;
        messages.add(answer);
        let named = messages.named(&first, "+31612345678");
        assert_eq!(named.thread_name, "Maarten");
        assert_eq!(named.sender_name, "+31612345678");
        let header = merel_mime::parse_header(&message(&named, "me@signal.invalid", &[]));
        assert_eq!(header.to.first().map(|a| a.display().to_string()).as_deref(), Some("Maarten"));
    }

    fn reaction(sender: &str, emoji: &str, timestamp: u64) -> Reaction {
        Reaction {
            thread: "1b2c".into(),
            sender: sender.into(),
            sender_name: "Jan de Vries".into(),
            mine: sender == "me",
            timestamp,
            emoji: emoji.into(),
            remove: false,
            target_author: "1b2c".into(),
            target_timestamp: 1_761_681_600_123,
        }
    }

    #[test]
    fn a_reaction_shows_on_its_message_one_per_person() {
        let mut messages = Messages::default();
        let m = received("Kom je ook?");
        messages.add(m.clone());
        messages.react(reaction("1b2c", "👍", 10));
        messages.react(reaction("1b2c", "❤️", 12));
        // An older one that arrives late changes nothing.
        messages.react(reaction("1b2c", "😂", 11));
        messages.react(reaction("me", "🎉", 13));
        let on = messages.reactions_on(&m, "Alain");
        assert_eq!(on.iter().map(|r| r.emoji.as_str()).collect::<Vec<_>>(), ["❤️", "🎉"]);
        assert!(on[1].mine && on[1].name == "Alain");
        let header = merel_mime::parse_header(&message(&m, "me@signal.invalid", &on));
        assert_eq!(header.chat.map(|c| c.reactions), Some(on));
        let mut back = reaction("me", "🎉", 14);
        back.remove = true;
        messages.react(back);
        assert_eq!(messages.reactions_on(&m, "Alain").len(), 1);
    }

    #[test]
    fn a_reaction_the_program_passes_on_is_read() {
        let line = r#"{"type":"reaction","thread":"1b2c","sender":"1b2c","sender_name":"Jan","mine":false,"timestamp":9,"emoji":"👍","remove":false,"target_author":"1b2c","target_timestamp":5}"#;
        let Ok(Said::Reaction(r)) = serde_json::from_str::<Said>(line) else { panic!("not read") };
        assert_eq!(r.target(), "5.1b2c");
    }

    #[test]
    fn an_answer_carries_the_message_it_quotes_with_its_writer() {
        let mut messages = Messages::default();
        let mut mine = received("Kom je ook?");
        mine.mine = true;
        mine.sender = "me".into();
        messages.add(mine.clone());
        let mut answer = received("Ja, om acht uur.");
        answer.timestamp += 5;
        answer.quote = Some(QuoteOf { author: "me".into(), author_name: "me".into(), timestamp: mine.timestamp, text: "Kom je ook?".into() });
        messages.add(answer.clone());
        let named = messages.named(&answer, "Alain");
        let header = merel_mime::parse_header(&message(&named, "me@signal.invalid", &[]));
        let quote = header.chat.and_then(|c| c.quote).unwrap_or_default();
        assert_eq!(quote.name, "Alain");
        assert_eq!(quote.text, "Kom je ook?");
        assert_eq!(quote.message_id, format!("<{}@signal.invalid>", mine.id()));
    }

    #[test]
    fn a_fetched_file_comes_as_an_attachment_and_one_not_fetched_by_name() {
        let mut m = received("Kijk!");
        let photo = FileRef { id: "a1".into(), name: String::new(), mime: "image/png".into(), size: 4, voice: false };
        let big = FileRef { id: "b2".into(), name: "film.mp4".into(), mime: "video/mp4".into(), size: 900_000_000, voice: false };
        m.attachments = vec![photo.clone(), big.clone()];
        let bytes: Arc<[u8]> = vec![1u8, 2, 3, 4].into();
        let raw = message_with(&m, "me@signal.invalid", &[], &[(photo, Some(bytes)), (big, None)], None);
        let body = merel_mime::parse_body(&raw);
        assert_eq!(body.attachments.len(), 1);
        assert_eq!(body.attachments[0].name, "foto.png");
        assert_eq!(&body.attachments[0].bytes[..], [1, 2, 3, 4]);
        assert!(body.text.contains("Kijk!") && body.text.contains("film.mp4"), "{}", body.text);
    }

    #[test]
    fn a_link_preview_travels_as_a_header_with_its_picture_apart_from_the_files() {
        let mut m = received("https://blog.example.com/artikel Lees dit");
        let image = FileRef { id: "p1".into(), name: String::new(), mime: "image/jpeg".into(), size: 3, voice: false };
        m.preview = Some(Box::new(PreviewOf {
            url: "https://blog.example.com/artikel".into(),
            title: "Een artikel".into(),
            description: "Waar het over gaat".into(),
            date: 1_763_337_600_000,
            image: Some(image.clone()),
        }));
        let bytes: Arc<[u8]> = vec![7u8, 8, 9].into();
        let raw = message_with(&m, "me@signal.invalid", &[], &[], Some((&image, bytes)));
        let preview = merel_mime::parse_header(&raw).chat.and_then(|c| c.preview).unwrap_or_default();
        assert_eq!(preview.title, "Een artikel");
        assert_eq!(preview.description, "Waar het over gaat");
        assert_eq!(preview.site(), "blog.example.com");
        assert_eq!(preview.date, 1_763_337_600_000);
        assert_eq!(preview.image, "merel-link-preview.jpg");
        let body = merel_mime::parse_body(&raw);
        assert_eq!(body.attachments.len(), 1);
        assert_eq!(body.attachments[0].name, preview.image);
        assert!(!body.text.contains("merel-link-preview"), "the picture is not named in the text: {}", body.text);
        // Listed without the picture, the preview still has its words.
        let listed = merel_mime::parse_header(&message(&m, "me@signal.invalid", &[])).chat.and_then(|c| c.preview).unwrap_or_default();
        assert_eq!((listed.title.as_str(), listed.image.as_str()), ("Een artikel", ""));
    }

    #[test]
    fn a_picture_is_known_by_its_first_bytes_whatever_the_app_called_it() {
        assert_eq!(picture_kind(&[0xFF, 0xD8, 0xFF, 0xE0, 0]), Some("image/jpeg"));
        assert_eq!(picture_kind(b"\x89PNG\r\n"), Some("image/png"));
        assert_eq!(picture_kind(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(picture_kind(b"<html>"), None);
    }

    #[test]
    fn typing_holds_until_it_stops_and_receipts_wait_for_the_mailbox() {
        let messages = Mutex::new(Messages::default());
        assert!(take_news(&messages, Said::Typing { sender: "t1".into(), sender_name: "Sanne".into(), typing: true }).is_none());
        assert_eq!(typing("t1@signal.invalid").as_deref(), Some("Sanne"));
        take_news(&messages, Said::Typing { sender: "t1".into(), sender_name: "Sanne".into(), typing: false });
        assert_eq!(typing("t1@signal.invalid"), None);
        take_news(&messages, Said::Receipt { sender: "t1".into(), kind: "read".into(), timestamps: vec![5] });
        assert_eq!(lock(&messages).news.len(), 1);
        assert!(take_news(&messages, Said::Synced { calls: false }).is_some());
    }

    #[test]
    fn a_message_of_ones_own_says_how_far_it_came() {
        let mut m = received("Kom je?");
        m.mine = true;
        m.delivery = Some("read");
        let header = merel_mime::parse_header(&message(&m, "me@signal.invalid", &[]));
        assert_eq!(header.chat.and_then(|c| c.delivery), Some(merel_model::Delivery::Read));
    }

    #[test]
    fn what_the_program_says_is_read() {
        let line = r#"{"type":"message","thread":"1b2c","thread_name":"Jan","group":false,"sender":"1b2c","sender_name":"Jan","mine":false,"timestamp":5,"text":"hoi","attachments":[{"id":"ab12","name":"foto.jpg","mime":"image/jpeg","size":3}]}"#;
        let Ok(Said::Message(m)) = serde_json::from_str::<Said>(line) else { panic!("not read") };
        assert_eq!(m.attachments.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["foto.jpg"]);
        assert_eq!(m.id(), "5.1b2c");
        assert_eq!(serde_json::from_str::<Said>(r#"{"type":"synced"}"#).ok(), Some(Said::Synced { calls: false }));
        let line = r#"{"type":"call","thread":"1B2C","name":"Jan","call_id":7,"state":"incoming"}"#;
        let Ok(Said::Call(update)) = serde_json::from_str::<Said>(line) else { panic!("not read") };
        assert_eq!(update.thread, "1b2c@signal.invalid");
        assert_eq!(update.state, CallPhase::Incoming);
        assert!(!update.state.is_over() && CallPhase::Declined.is_over());
    }

    #[test]
    fn a_call_keeps_one_entry_from_ringing_to_its_end() {
        let line = |state: &str, ts: u64| {
            format!(
                r#"{{"type":"message","thread":"1b2c","sender":"1b2c","timestamp":{ts},"text":"","call":{{"id":77,"kind":"audio","state":"{state}"}}}}"#
            )
        };
        let mut messages = Messages::default();
        for (state, ts) in [("ringing", 5), ("missed", 9)] {
            let Ok(Said::Message(m)) = serde_json::from_str::<Said>(&line(state, ts)) else { panic!("not read") };
            messages.add(m);
        }
        assert_eq!(messages.by_id.len(), 1);
        let m = messages.by_id.values().next().cloned().unwrap_or_else(|| received(""));
        assert_eq!(m.call.map(|c| c.state), Some(CallState::Missed));
        let raw = message(&m, "me@signal.invalid", &[]);
        let text = merel_mime::parse_body(&raw).text;
        assert!(text.starts_with("📞 ") && text.trim().len() > "📞 ".len(), "{text}");
        for (state, ts) in [("answered", 6), ("missed", 9)] {
            let Ok(Said::Message(m)) = serde_json::from_str::<Said>(&line(state, ts)) else { panic!("not read") };
            messages.add(m);
        }
        assert_eq!(messages.by_id.values().next().and_then(|m| m.call).map(|c| c.state), Some(CallState::Answered));
    }

    #[test]
    fn a_missed_call_is_unread_and_an_answered_one_is_not() {
        let call = |state| Call { id: 1, kind: CallKind::Video, state };
        assert!(!call(CallState::Missed).settled(false));
        assert!(!call(CallState::Ringing).settled(false));
        assert!(call(CallState::Answered).settled(false));
        assert!(call(CallState::Missed).settled(true));
    }

    #[test]
    fn addresses_are_under_the_reserved_domain() {
        assert_eq!(address_of("PNI:AB-12"), "pni.ab-12@signal.invalid");
        assert!(is_signal_address("x@Signal.Invalid"));
        assert!(!is_signal_address("x@gmail.com"));
    }

    #[test]
    fn flags_keep_only_hashes() {
        let dir = std::env::temp_dir().join(format!("merel-signal-flags-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut flags = Flags::open(&dir);
        flags.set(Flag::Seen, "5.1b2c", true);
        let kept = std::fs::read_to_string(dir.join("merel-flags.json")).unwrap_or_default();
        assert!(!kept.contains("1b2c"));
        assert!(Flags::open(&dir).has(Flag::Seen, "5.1b2c"));
        assert!(!Flags::open(&dir).has(Flag::Flagged, "5.1b2c"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
