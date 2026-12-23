// notify -- what the person at the main machine is told: the settings of it, and the message to
// their phone
//
//   load / change          <config>/notify.json: whether the app goes on without its window and
//                          tells, what it tells, and the phone's address.  Written like
//                          main.json, for its owner's eyes only: whoever has the address can
//                          read what is sent there, or write there.
//   target                 an address -> where a message goes and how: ntfy (text with a title
//                          header) or a Discord webhook (JSON)
//   send                   one message, one try
//   nobody_tells           why `bb run --notify` would tell nothing
//   Memory, Window         what the app in the background told already, and what its window
//                          shows right now (two small files beside notify.json)
//
// The watching is the app's (gui/src/watch.rs): these programs only send jobs and settings.
// No error and no text made here holds the address.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use agent_core::record;
use bb_core::j::{self, Value};
use netio::{Client, Headers, Url};

record! {
    /// (missing members read as "no": what is on by default is kept as its opposite)
    pub struct Settings {
        /// the app goes on without its window, shows its symbol and tells
        pub background: bool,
        /// nothing for now (the symbol's menu)
        pub muted: bool,
        pub no_jobs: bool,
        /// which jobs: "" the ones someone asked for (JobRec::notify), "failed" these and
        /// every one that went wrong, "all"
        pub which: String,
        pub no_machines: bool,
        pub no_space: bool,
        /// where messages go besides the screen ("": nowhere)
        pub url: String,
        /// "ntfy" or "discord" ("": what the address looks like)
        pub kind: String,
    }
}

record! {
    /// What was told, so that nothing is told twice -- also not after the app started again.
    pub struct Memory {
        pub time: i64,
        /// the jobs that had not ended yet
        pub open: Vec<String>,
        /// ended jobs that are done with, the newest last
        pub told: Vec<String>,
        /// the machines told of as gone (ids), and the places told of as full
        pub gone: Vec<String>,
        pub full: Vec<String>,
        /// the machines told of as not getting on (ids)
        pub stuck: Vec<String>,
        /// why the last message did not reach the phone ("": it did)
        pub phone_error: String,
    }
}

record! {
    /// the app's window: which job the person looks at right now ("": none, or the window
    /// does not have the keyboard)
    pub struct Window {
        pub pid: u32,
        pub time: i64,
        pub job: String,
    }
}

pub fn file(dir: &str) -> String {
    plat::fs::join(dir, "notify.json")
}

pub fn memory_file(dir: &str) -> String {
    plat::fs::join(dir, "notify-state.json")
}

pub fn window_file(dir: &str) -> String {
    plat::fs::join(dir, "window.json")
}

pub fn load(dir: &str) -> Settings {
    let path = file(dir);
    // (a file that is replaced at this moment does not open for an instant)
    for _ in 0..4 {
        match j::load(&path) {
            Some(s) => return s,
            None if plat::file_exists(&path) == 0 => break,
            None => plat::sleep_ms(20),
        }
    }
    Settings::default()
}

/// Change the settings as the file holds them now (`bb`, the window and the symbol's menu all
/// write them) -> what they are then
pub fn change(dir: &str, f: &mut dyn FnMut(&mut Settings)) -> Result<Settings, String> {
    let (path, lock_path) = (file(dir), plat::fs::join(dir, "notify.lock"));
    let mut lock = plat::FileLock::acquire(&lock_path);
    for _ in 0..60 {
        if lock.is_some() {
            break;
        }
        plat::sleep_ms(50);
        lock = plat::FileLock::acquire(&lock_path);
    }
    let _lock = lock.ok_or_else(|| format!("{} is held by another program for too long", lock_path))?;
    if let Some(why) = bb_core::util::unreadable(&path) {
        return Err(why);
    }
    let mut s = load(dir);
    f(&mut s);
    if !j::save(&path, &s) {
        return Err(format!("{} cannot be written", path));
    }
    Ok(s)
}

impl Settings {
    /// whether someone is told of anything right now
    pub fn tells(&self) -> bool {
        self.background && !self.muted
    }
}

/// why a job sent with --notify would be told to nobody (None: it is told)
pub fn nobody_tells(dir: &str) -> Option<&'static str> {
    let s = load(dir);
    if !s.background {
        Some("nobody tells you when this job ended yet: switch on \"Im Hintergrund weiterlaufen und benachrichtigen\" (\"Keep running in the background and notify me\") in the app's settings")
    } else if s.muted || s.no_jobs {
        Some("messages about jobs are switched off in the app: this job's end is not told")
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Ntfy,
    Discord,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Ntfy => "ntfy",
            Kind::Discord => "discord",
        }
    }
}

/// where a message goes
pub struct Target {
    url: Url,
    pub kind: Kind,
}

impl Target {
    /// for people: the service and its host -- never the rest, which is the secret part
    pub fn shown(&self) -> String {
        match self.kind {
            Kind::Ntfy => format!("ntfy ({})", self.url.host),
            Kind::Discord => String::from("Discord"),
        }
    }
}

/// A machine of one's own network, or this one: there a message may go without TLS (an ntfy
/// at home seldom has a certificate).
fn at_home(host: &str) -> bool {
    let v4: Vec<u8> = host.split('.').filter_map(|p| p.parse().ok()).collect();
    if v4.len() == 4 && host.split('.').count() == 4 {
        return matches!((v4[0], v4[1]), (127 | 10, _) | (192, 168) | (169, 254) | (172, 16..=31) | (100, 64..=127));
    }
    if host.contains(':') {
        return host == "::1" || ["fe80:", "fc", "fd"].iter().any(|p| host.starts_with(p));
    }
    !host.contains('.') || [".localhost", ".local", ".lan", ".home.arpa", ".internal"].iter().any(|e| host.ends_with(e))
}

/// An address and the service someone chose for it ("": by the address) -> where messages go.
/// (The errors do not repeat the address: they end up on screens and in logs.)
pub fn target(url: &str, kind: &str) -> Result<Target, String> {
    let u = Url::parse(url.trim()).ok_or("this is no address of a web service: it begins with https://, like https://ntfy.sh/TOPIC or the address of a Discord webhook")?;
    if !u.is_https() && !at_home(&u.host) {
        return Err(String::from("an address outside your own network has to begin with https://: anyone on the way could read the messages otherwise"));
    }
    let discord_host = ["discord.com", "discordapp.com"].iter().any(|h| u.host == *h || u.host.strip_suffix(h).is_some_and(|r| r.ends_with('.')));
    let kind = match kind {
        "ntfy" => Kind::Ntfy,
        "discord" => Kind::Discord,
        "" if discord_host => Kind::Discord,
        "" => Kind::Ntfy,
        _ => return Err(String::from("the service is ntfy or discord")),
    };
    let path = u.target.split('?').next().unwrap_or("").trim_matches('/');
    match kind {
        Kind::Discord if discord_host && !path.starts_with("api/webhooks/") => Err(String::from("this is not the address of a Discord webhook (https://discord.com/api/webhooks/...): Discord shows it in the channel's settings, under Integrations")),
        Kind::Ntfy if path.is_empty() => Err(String::from("the topic is missing: the address of ntfy is https://ntfy.sh/TOPIC, with a topic nobody can guess")),
        _ => Ok(Target { url: u, kind }),
    }
}

/// why a message did not go out, and whether another try may help
pub struct Unsent {
    pub why: String,
    pub again: bool,
}

/// a text for one line of a header or a title: no control characters, `max` characters at most
fn one_line(s: &str, max: usize) -> String {
    let clean: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if clean.chars().count() <= max { clean } else { clean.chars().take(max - 1).chain(['…']).collect() }
}

/// a header's value: as it is while it is ASCII, else as RFC 2047 writes it (ntfy reads both)
fn header_text(s: &str) -> String {
    if s.is_ascii() && !s.contains("=?") {
        return String::from(s);
    }
    // (a word holds 75 characters: 45 bytes of the text at most, and no character cut in two)
    let mut words: Vec<String> = Vec::new();
    let mut part = String::new();
    for c in s.chars() {
        if part.len() + c.len_utf8() > 45 {
            words.push(format!("=?UTF-8?B?{}?=", crypto::b64::encode(part.as_bytes())));
            part.clear();
        }
        part.push(c);
    }
    words.push(format!("=?UTF-8?B?{}?=", crypto::b64::encode(part.as_bytes())));
    words.join(" ")
}

/// A text that shows in Discord as it is: a name there that looks like a link, or like bold
/// letters, is none.
fn as_it_is(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if "\\*_~`|<>[]()#@".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    // (an address becomes a link by itself)
    out.replace("://", ":\\//")
}

/// Send one message: one try, at most some seconds.
pub fn send(t: &Target, title: &str, text: &str) -> Result<(), Unsent> {
    let mut c = Client::new().with_connector(netio::trust::system_connector(Vec::new()));
    c.connect_ms = 5000;
    c.timeout_ms = 8000;
    c.max_body = 64 << 10;
    c.user_agent = String::from("BuildBalancer");
    let title = one_line(title, 120);
    // (Discord takes 2000 characters, and each of these may need a second one)
    let text: String = text.chars().filter(|c| *c == '\n' || !c.is_control()).take(800).collect();
    let mut h = Headers::new();
    let body = match t.kind {
        Kind::Ntfy => {
            h.set("Title", &header_text(&title));
            h.set("Content-Type", "text/plain; charset=utf-8");
            text
        }
        Kind::Discord => {
            h.set("Content-Type", "application/json");
            let text = as_it_is(&format!("{}\n{}", title, text));
            // (a project's name with an @ in it calls nobody)
            j::text(&j::obj([("content", j::s(&text)), ("allowed_mentions", j::obj([("parse", Value::Array(Vec::new()))]))]))
        }
    };
    match c.request("POST", &t.url, &h, body.as_bytes()) {
        Ok(r) if (200..300).contains(&r.status) => Ok(()),
        Ok(r) => Err(Unsent {
            again: r.status == 429 || r.status >= 500,
            why: match r.status {
                401 | 403 | 404 => format!("{} does not take messages at this address (answer {}): is it complete, and still valid?", t.kind.name(), r.status),
                s => format!("{} answers {}", t.kind.name(), s),
            },
        }),
        // (this one repeats the address)
        Err(netio::HttpError::Url(_)) => Err(Unsent { why: String::from("this address cannot be used"), again: false }),
        Err(e) => Err(Unsent { why: format!("{} is not reached: {}", t.kind.name(), e), again: true }),
    }
}
