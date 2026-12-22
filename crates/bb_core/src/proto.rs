// proto -- the records that travel between the machines
//
// At the relay (plain JSON, it has to route by them):
//   RelayInfo       GET /v1/info
//   Device          the relay's list of admitted devices (its token only as a hash)
//
// Sealed between two machines (the relay sees bytes):
//   Hello, Welcome  the two messages of a pairing, under the pairing code's key
//   WorkerStatus    what a worker offers and does right now, to the main machine
//   JobSpec         a job, main machine -> worker (the worker's inbox channel)
//   OfferChange     what a worker is to lend from now on, main machine -> worker (its inbox)
//   ORDER_NAME      what the main machine calls a worker from now on (its inbox)
//   Shot            a picture of a worker's screen, asked for by the main machine (its status)
//   Input           the mouse and keyboard on a worker's screen, main machine -> worker
//   LiveFrame       the live view of a worker's screen, worker -> main machine
//   ClipReply       what became of a text pasted or copied in it, worker -> main machine
//   FilesReply      the folder a worker shares: what is in it, files brought and taken
//   Event           what happens to a job, worker -> main machine (the job's channel)
//
// Channel names: "<worker id>/in" is a worker's inbox, "<main id>/job/<job id>" a job's
// events.  The first part is the device that reads the channel.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use agent_core::record;

use crate::j::{self, Json, Value};
use crate::util::size_text;

record! {
    /// what a relay says about itself to anyone who asks
    pub struct RelayInfo {
        pub product: String,
        pub version: String,
        pub protocol: u32,
        /// made once per relay; the salt of pairing codes
        pub relay_id: String,
        /// a main machine has taken this relay (its setup key is used up)
        pub claimed: bool,
        pub time: i64,
    }
}

/// a device's role at the relay: it may admit and remove devices and read every channel
pub const ROLE_MAIN: &str = "main";
/// a device's role at the relay: it reads its own channels and writes into others'
pub const ROLE_WORKER: &str = "worker";

record! {
    /// a device the relay admits
    pub struct Device {
        pub id: String,
        pub name: String,
        pub role: String,
        /// hex of BLAKE3 of its access token ("" in listings)
        pub token_hash: String,
        pub added: i64,
        /// when the relay last heard from it (any request, also a waiting long poll)
        pub last_seen: i64,
        /// its sealed status (base64), opaque to the relay
        pub status: String,
        pub status_time: i64,
        /// since when it has been heard from without a break of ONLINE_SECS (0: never, or a relay
        /// before 0.1.18): one that is there and sends no status is measured from here
        pub since: i64,
    }
}

record! {
    /// pairing, worker -> main machine, sealed with the pairing code's key
    pub struct Hello {
        pub protocol: u32,
        pub name: String,
        /// the worker's X25519 public key (hex)
        pub public: String,
        pub os: String,
        pub arch: String,
        pub host: String,
        pub version: String,
        /// the certificate the worker saw at the relay (hex of its SHA-256; "" over plain http)
        pub relay_fp: String,
    }
}

record! {
    /// pairing, main machine -> worker, sealed with the pairing code's key
    pub struct Welcome {
        pub protocol: u32,
        /// why the main machine refuses ("" when it accepts)
        pub error: String,
        pub relay_id: String,
        /// the certificate the main machine pins: the worker compares it with the one it saw
        pub relay_fp: String,
        pub main_id: String,
        pub main_name: String,
        pub main_public: String,
        pub worker_id: String,
        pub worker_token: String,
        /// the fleet's data key (hex)
        pub data_key: String,
    }
}

record! {
    /// what a worker lends: logical processors, memory and disk space in bytes, jobs at once
    pub struct Offer {
        pub cpu: u32,
        pub ram: u64,
        pub disk: u64,
        pub jobs: u32,
    }
}

record! {
    /// a build tool a worker found on its PATH
    pub struct Tool {
        pub name: String,
        /// the first line of its version output ("" when it did not answer)
        pub version: String,
        pub path: String,
    }
}

record! {
    /// a job in a worker's status
    pub struct JobBrief {
        pub id: String,
        pub project: String,
        pub slot: String,
        pub state: String,
        pub cpu: u32,
        pub ram: u64,
        pub started: i64,
        pub command: String,
        /// it waits at so many workers, and the first with room for it runs it (0: here only)
        pub shared: u32,
        /// it goes before the jobs that are not
        pub urgent: bool,
    }
}

record! {
    /// a project folder a worker keeps between jobs
    pub struct Workspace {
        pub project_id: String,
        pub project: String,
        pub slot: String,
        pub bytes: u64,
        pub used: i64,
    }
}

record! {
    /// a place a worker keeps projects in, as its status tells the main machine
    pub struct DriveOffer {
        /// the drive (or folder) its owner named; "": the data folder
        pub path: String,
        /// bytes lent there (0: nothing new goes there)
        pub lent: u64,
        /// what the projects there take
        pub used: u64,
        /// its volume's free and total bytes (0 while it is not there)
        pub free: u64,
        pub total: u64,
        /// plugged in (and mounted) right now
        pub there: bool,
    }
}

record! {
    /// A program on a worker, as its task list tells it: every process of one name together.
    pub struct TaskBrief {
        pub name: String,
        /// how many processes
        pub count: u32,
        /// what they take of all processors together, in tenths of a percent
        pub cpu: u32,
        /// resident memory in bytes
        pub ram: u64,
        /// what they take of a graphics processor, in percent (Windows workers only)
        pub gpu: u32,
        /// they belong to jobs of this worker
        pub job: bool,
    }
}

record! {
    /// a graphics processor of a worker right now
    pub struct GpuLoad {
        pub name: String,
        /// how busy it is, in percent
        pub busy: u32,
        /// its own memory in bytes (0: not known)
        pub mem_used: u64,
        pub mem_total: u64,
    }
}

record! {
    /// What a worker is to lend from now on, main machine -> worker (ORDER_OFFER): the power
    /// it lends, not what jobs may do there.  Each value is written as `bb-worker config` takes
    /// it ("8", "50%", "16G", "low"), and "" leaves it as it is.  The worker checks it as it
    /// checks its own command line, and its status says whether it took it.
    pub struct OfferChange {
        /// names the change: the worker's status names the last one it handled
        pub id: String,
        pub cpu: String,
        pub ram: String,
        /// in the data folder
        pub disk: String,
        /// other drives: "PATH=SIZE", "PATH=off"
        pub stores: Vec<String>,
        pub jobs: String,
        pub priority: String,
        /// "yes": lend by itself what the machine has free (Config::auto); "no": what is set
        pub auto: String,
    }
}

impl OfferChange {
    /// whether it changes nothing
    pub fn is_empty(&self) -> bool {
        [&self.cpu, &self.ram, &self.disk, &self.jobs, &self.priority, &self.auto].iter().all(|v| v.trim().is_empty()) && self.stores.is_empty()
    }
}

record! {
    /// what a worker is, offers and does right now
    pub struct WorkerStatus {
        pub time: i64,
        pub id: String,
        pub name: String,
        pub version: String,
        pub protocol: u32,
        pub os: String,
        pub arch: String,
        pub host: String,
        pub cpu_model: String,
        /// the machine: logical processors, memory, and what of it is free right now
        pub cpu_total: u32,
        pub ram_total: u64,
        pub ram_free: u64,
        /// how busy all processors are, in percent (other programs included)
        pub cpu_busy: u32,
        /// the volume of the workspaces
        pub disk_total: u64,
        pub disk_free: u64,
        /// what the owner lends
        pub offer: Offer,
        /// what running jobs hold of it (ram_reserved: what they asked for with --ram)
        pub cpu_reserved: u32,
        pub ram_reserved: u64,
        pub disk_used: u64,
        /// the memory running jobs hold: each what it asked for or, when more, what its
        /// processes take (measured).  A worker before 0.1.4 does not say: 0.
        pub ram_used: u64,
        /// whether its owner lets jobs start programs that outlive them (bb run --leave-running)
        pub leave_running: bool,
        /// "low": jobs run below the normal priority there, "normal" ("": a worker before 0.1.7)
        pub priority: String,
        /// It lends by itself what the machine has free (Config::auto): `offer` is what that
        /// is right now, and follows what other programs there take.
        pub auto: bool,
        /// What is set there of processors and memory: what `offer` says, unless it lends by
        /// itself -- then what it goes back to when that is switched off.  (0: a worker
        /// before 0.1.8.)
        pub set_cpu: u32,
        pub set_ram: u64,
        /// The machine as a task manager shows it, measured at `load_time` (0: a worker before
        /// 0.1.8, which does not tell): how busy all processors together were and what this
        /// worker's jobs took of them (tenths of a percent), the programs that take the most
        /// (of the processors, and of the memory) out of `procs` processes, and the graphics
        /// processors (Windows: all; Linux: NVIDIA's and AMD's; macOS: none).
        pub load_time: i64,
        pub load_cpu: u32,
        pub jobs_cpu: u32,
        /// the memory the jobs' processes take, as measured -- `ram_used` is what they hold of
        /// what is lent, which is what they asked for where that is more
        pub jobs_ram: u64,
        pub tasks: Vec<TaskBrief>,
        pub procs: u32,
        pub gpus: Vec<GpuLoad>,
        /// every place projects are kept in, the data folder first.  A worker before 0.1.7
        /// does not say (empty), and cannot be told to lend something else either.
        pub drives: Vec<DriveOffer>,
        /// only its owner there sets what it lends: a change of the main machine's is refused
        pub offer_locked: bool,
        /// the last change of the main machine's it handled (OfferChange::id), and why it did
        /// not take it ("": it did)
        pub offer_change: String,
        pub offer_error: String,
        /// Why the update it was asked for did not work, and what its owner can do about it
        /// ("": it did, none was asked for, or a worker before 0.1.17, which does not say).
        pub update_error: String,
        /// It does not get on: what its scheduler has been at, and for how many seconds, when
        /// this was sent ("": it gets on, or a worker before 0.1.18, which does not say).  All
        /// else here is as old as `time`.
        pub stuck: String,
        pub stuck_secs: u64,
        /// it takes a picture of its screen when the main machine asks (ORDER_SHOT; false: its
        /// owner switched that off, or a worker before 0.1.10), and the last one it took
        pub shots: bool,
        pub shot: Shot,
        /// the main machine may use its mouse and keyboard in the live view (ORDER_LIVE; false:
        /// its owner switched that off, or a worker before 0.1.11)
        pub control: bool,
        /// the main machine may open a terminal there (ORDER_SHELL; false: its owner did not
        /// switch that on, or a worker before 0.1.16)
        pub terminal: bool,
        /// the folder it shares with the main machine (ORDER_FILES): its path, "all" (every
        /// drive), or "" (none: its owner switched it off, or a worker before 0.1.14)
        pub files: String,
        /// Its addresses in private networks (near.rs) -- and, where its owner lets the main
        /// machine connect to it there, the port its own server listens on at them and the
        /// SHA-256 of that server's certificate (0 and "": it listens nowhere).
        pub lan: Vec<String>,
        pub direct_port: u32,
        pub direct_fp: String,
        /// how each limit is held: "affinity", "job-object", "watchdog", "quota", "none"
        pub enforce_cpu: String,
        pub enforce_ram: String,
        pub enforce_disk: String,
        pub running: Vec<JobBrief>,
        /// the jobs that wait, STATUS_QUEUED of them at the most, and how many more there are
        pub queued: Vec<JobBrief>,
        pub queued_more: u32,
        pub workspaces: Vec<Workspace>,
        pub tools: Vec<Tool>,
        pub tags: Vec<String>,
        pub started: i64,
    }
}

impl WorkerStatus {
    /// processors and memory not held by a running job
    pub fn cpu_idle(&self) -> u32 {
        self.offer.cpu.saturating_sub(self.cpu_reserved)
    }

    /// the lent memory running jobs hold
    pub fn ram_held(&self) -> u64 {
        self.ram_reserved.max(self.ram_used)
    }

    /// The lent memory a job could still get: what the running jobs do not hold of it -- and
    /// not more than the machine has free right now, where other programs take their share.
    pub fn ram_idle(&self) -> u64 {
        let idle = self.offer.ram.saturating_sub(self.ram_held());
        if self.ram_free > 0 { idle.min(self.ram_free) } else { idle }
    }

    pub fn has_tool(&self, name: &str) -> bool {
        self.tools.iter().any(|t| t.name.eq_ignore_ascii_case(name))
    }

    /// whether its version is this one or a later one ("0.1.8", "v0.2.0-rc1"; false when it
    /// cannot be read)
    pub fn since(&self, major: u32, minor: u32, patch: u32) -> bool {
        let mut parts = self.version.trim().trim_start_matches('v').split(['.', '-', '+']).map(|p| p.parse::<u32>().ok());
        match (parts.next().flatten(), parts.next().flatten(), parts.next().flatten()) {
            (Some(a), Some(b), Some(c)) => (a, b, c) >= (major, minor, patch),
            _ => false,
        }
    }

    /// whether it knows the order to take a picture of its screen: a worker from 0.1.10 on
    pub fn knows_shots(&self) -> bool {
        self.since(0, 1, 10)
    }

    /// whether it shows its screen live and takes the mouse and keyboard (ORDER_LIVE): a
    /// worker from 0.1.11 on
    pub fn knows_live(&self) -> bool {
        self.since(0, 1, 11)
    }

    /// whether it shares a folder with the main machine (ORDER_FILES): a worker from 0.1.14 on
    pub fn knows_files(&self) -> bool {
        self.since(0, 1, 14)
    }

    /// whether it can be told what the main machine calls it (ORDER_NAME): a worker from
    /// 0.1.16 on
    pub fn knows_name(&self) -> bool {
        self.since(0, 1, 16)
    }

    /// whether it knows jobs shared with other workers, urgent ones, and the projects' turns: a
    /// worker from 0.1.16 on
    pub fn knows_shared(&self) -> bool {
        self.since(0, 1, 16)
    }

    /// whether it says why an update did not work (update_error): a worker from 0.1.17 on
    pub fn knows_update_error(&self) -> bool {
        self.since(0, 1, 17)
    }

    /// whether it says that it does not get on (stuck), and starts again when it is asked to
    /// update then: a worker from 0.1.18 on
    pub fn knows_stuck(&self) -> bool {
        self.since(0, 1, 18)
    }

    /// how many jobs wait there (its status names the first of them only)
    pub fn waiting(&self) -> usize {
        self.queued.len() + self.queued_more as usize
    }

    /// The jobs it has to do, in thousandths: a job that waits at three workers is a third of
    /// one at each.
    pub fn work(&self) -> u64 {
        let queued: u64 = self.queued.iter().map(|q| 1000 / q.shared.max(1) as u64).sum();
        // (those it does not name: like the ones it does)
        let more = if self.queued.is_empty() { 0 } else { self.queued_more as u64 * queued / self.queued.len() as u64 };
        self.running.len() as u64 * 1000 + queued + more
    }

    /// whether it can give the main machine a terminal (ORDER_SHELL): a worker from 0.1.16 on
    pub fn knows_terminal(&self) -> bool {
        self.since(0, 1, 16)
    }

    /// whether text is pasted and copied in its live view (Input "paste", "copy"): a worker
    /// from 0.1.16 on
    pub fn knows_clip(&self) -> bool {
        self.since(0, 1, 16)
    }

    /// whether it sets a project up before its first job (JobSpec::setup): a worker from 0.1.16 on
    pub fn knows_setup(&self) -> bool {
        self.since(0, 1, 16)
    }

    /// whether the main machine can connect to it in the same network where its owner allows
    /// that (near.rs), and it knows ORDER_BLOBS: a worker from 0.1.16 on
    pub fn knows_direct(&self) -> bool {
        self.since(0, 1, 16)
    }

    /// Whether it knows the load of its machine and how to lend by itself: a worker from
    /// 0.1.8 on.  What it can do, not whether it has measured yet (has_load).
    pub fn knows_load(&self) -> bool {
        self.since(0, 1, 8)
    }

    /// whether it has told its load: it knows how, and has looked at its machine
    pub fn has_load(&self) -> bool {
        self.load_time > 0
    }

    /// The machine as a task manager shows it, for a terminal: the processors, the memory,
    /// the graphics processors, and the programs that take the most.
    pub fn load_text(&self) -> String {
        let pct = |tenths: u32| format!("{}.{}%", tenths / 10, tenths % 10);
        let mut t = format!(
            "  processors   {} busy of {}   (jobs here: {})   lent: {}{}\n  memory       {} of {} used   (jobs here: {})   lent: {}\n",
            pct(self.load_cpu),
            self.cpu_total,
            pct(self.jobs_cpu),
            self.offer.cpu,
            if self.auto { ", by itself" } else { "" },
            size_text(self.ram_total.saturating_sub(self.ram_free)),
            size_text(self.ram_total),
            // (what their processes take, not what they asked for)
            size_text(self.jobs_ram),
            size_text(self.offer.ram)
        );
        for g in &self.gpus {
            let memory = if g.mem_total > 0 { format!(", {} of {} of its memory", size_text(g.mem_used), size_text(g.mem_total)) } else { String::new() };
            t += &format!("  graphics     {}: {}% busy{}\n", g.name, g.busy, memory);
        }
        if self.gpus.is_empty() {
            t += "  graphics     no reading (Windows: every graphics processor; Linux: NVIDIA with nvidia-smi, AMD; macOS: none)\n";
        }
        let any_gpu = self.tasks.iter().any(|b| b.gpu > 0);
        t += &format!("\n  {:<34} {:>7} {:>10}{}\n", "PROGRAM", "CPU", "MEMORY", if any_gpu { "   GPU" } else { "" });
        for b in &self.tasks {
            let mut name: String = b.name.chars().take(22).collect();
            if b.count > 1 {
                name += &format!(" x{}", b.count);
            }
            if b.job {
                name += " (job)";
            }
            let gpu = if b.gpu > 0 { format!("{:>5}%", b.gpu) } else { String::new() };
            t += &format!("  {:<34} {:>7} {:>10}{}\n", name, pct(b.cpu), size_text(b.ram), gpu);
        }
        t += &format!("  (the {} programs that take the most, of {} processes)\n", self.tasks.len(), self.procs);
        t
    }

    /// whether the main machine can change what it lends: a worker that knows the order
    /// (0.1.7 on), and whose owner lets it
    pub fn offer_settable(&self) -> bool {
        !self.drives.is_empty() && !self.offer_locked
    }
}

record! {
    pub struct EnvVar {
        pub name: String,
        pub value: String,
    }
}

record! {
    /// A tree of files as blobs: the manifest's text, cut into chunks (hex blob ids).  Empty
    /// chunks = no tree.
    pub struct TreeRef {
        pub chunks: Vec<String>,
        pub files: u64,
        pub bytes: u64,
    }
}

record! {
    /// A picture of a worker's screen (PNG), asked for by the main machine: as a tree of one
    /// file, screen.png, sealed and stored at the relay like a job's outputs.
    pub struct Shot {
        /// the id the main machine gave the order ("": none taken yet)
        pub id: String,
        pub time: i64,
        pub picture: TreeRef,
        pub width: u32,
        pub height: u32,
        /// why there is no picture ("": there is)
        pub error: String,
    }
}

/// the file of a Shot's tree
pub const SHOT_FILE: &str = "screen.png";

record! {
    /// Something done with the mouse or the keyboard on a worker's screen (ORDER_LIVE).  A
    /// place is a pixel of the picture the main machine got (LiveFrame), `w` x `h` its size
    /// (0: the screen's own pixels, as in a full picture); the worker maps it onto its screen.
    pub struct Input {
        /// "move", "down", "up", "click" (down and up), "wheel", "key", "text" -- and "paste",
        /// "copy" (ClipReply; to a worker that knows them only: WorkerStatus::knows_clip)
        pub kind: String,
        pub x: i32,
        pub y: i32,
        pub w: u32,
        pub h: u32,
        /// "left" (also ""), "right", "middle"
        pub button: String,
        /// the click's number in a row (2: the second click of a double click; 0 counts as 1)
        pub count: u32,
        /// the wheel: 120 is one notch, upwards and to the right positive
        pub dx: i32,
        pub dy: i32,
        /// "key": its name (KEYS, a letter, a digit), with the modifiers held for it
        pub key: String,
        /// "ctrl", "shift", "alt", "super" (the Windows key, Command on a Mac)
        pub mods: Vec<String>,
        /// "text": what to type; "paste": what to paste
        pub text: String,
        /// "paste", "copy": counted by the main machine, named again in the ClipReply
        pub id: u64,
        /// "paste": the text may be this old (ms: so long nobody can have copied anything at the
        /// main machine).  What was copied on the worker's screen since is newer and is pasted
        /// instead.  0: the text in any case
        pub age: u64,
        /// the screen whose picture the place is in (LiveFrame::screen; 0: all of them, as a
        /// main machine before 0.1.13 has it): the worker maps it with that picture
        pub screen: u32,
        /// the screens' layout that picture was taken with (LiveFrame::layout): a place on a
        /// picture of another one is passed over (a release goes where the pointer is)
        pub layout: u32,
    }
}

/// the keys Input::key names besides letters and digits
pub const KEYS: &[&str] = &[
    "enter", "tab", "escape", "backspace", "delete", "insert", "space", "up", "down", "left", "right", "home", "end", "pageup", "pagedown", "f1", "f2", "f3",
    "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12", "menu",
];

/// whether `key` is one Input::key may name: one of KEYS, a letter a-z or a digit
pub fn key_known(key: &str) -> bool {
    KEYS.contains(&key) || (key.len() == 1 && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

/// the modifiers Input::mods may name
pub const MODS: &[&str] = &["ctrl", "shift", "alt", "super"];
/// the most characters one Input may type
pub const INPUT_TEXT_MAX: usize = 4096;

record! {
    /// What became of a text that was to go from one clipboard into the other (Input "paste",
    /// "copy"), as a message of its own among those of the live view (clip_message).  Nothing
    /// tells of a clipboard that was not asked for this way.
    ///   "paste"  `text` goes into the worker's clipboard, then the keys (`key`, `mods`; none:
    ///            those its system pastes with) are pressed -- they are not when it could not
    ///   "copy"   the keys are pressed, and what they put into the worker's clipboard comes
    ///            back; without keys what is in it now
    pub struct ClipReply {
        pub session: String,
        /// Input::id and Input::kind of what it answers
        pub id: u64,
        pub kind: String,
        /// how many characters went over
        pub chars: u64,
        /// "copy": the text, its lines ended by \n
        pub text: String,
        /// "paste": the worker's clipboard had something newer (Input::age), which was pasted
        pub kept: bool,
        /// "copy": the keys copied nothing (or there is nothing in the clipboard), or nothing
        /// that is text; "paste": there was no text to paste
        pub nothing: bool,
        /// why it was not done ("": it was)
        pub error: String,
    }
}

/// the most text that goes from one clipboard to the other at once (bytes of UTF-8)
pub const CLIP_MAX: usize = 256 << 10;

/// Whether `text` is small enough to go over: CLIP_MAX, and room in a message for what JSON
/// makes of it (a control character is six there; the relay takes 1 MiB).
pub fn clip_fits(text: &str) -> bool {
    text.len() <= CLIP_MAX && text.bytes().map(|b| if b < 0x20 && !matches!(b, b'\n' | b'\r' | b'\t') { 6 } else { 2 }).sum::<usize>() <= 3 * CLIP_MAX
}

/// what a ClipReply's message begins with (a LiveFrame's begins with "{")
const CLIP_MARK: u8 = b'c';

pub fn clip_message(r: &ClipReply) -> Vec<u8> {
    let mut m = alloc::vec![CLIP_MARK];
    m.extend_from_slice(j::text(&r.to_json()).as_bytes());
    m
}

/// a message of the live view (opened) as a ClipReply (None: it is a frame, or damaged)
pub fn clip_message_read(m: &[u8]) -> Option<ClipReply> {
    let (&CLIP_MARK, text) = m.split_first()? else { return None };
    j::parse(text).and_then(|v| ClipReply::from_json(&v))
}

record! {
    /// One of a worker's screens (monitors) in the live view: where it lies in the picture of
    /// all of them together, in that picture's pixels.
    pub struct LiveScreen {
        pub x: i32,
        pub y: i32,
        pub width: u32,
        pub height: u32,
        /// what the system calls it ("DISPLAY2", "HDMI-1"; "": nothing)
        pub name: String,
        pub primary: bool,
    }
}

record! {
    /// A picture of a worker's screen in the live view, worker -> main machine (on the reply
    /// channel ORDER_LIVE names): the screen in tiles of LIVE_TILE x LIVE_TILE pixels, row by
    /// row, each a blob of the data key (screen::tile_encode).  A tile that did not change keeps
    /// its blob, so only what changed travels.  Where the order asks for it ("inline"), the
    /// tiles that are new travel in the message itself (live_message) instead of being stored at
    /// the relay one by one -- in messages of their own before the frame (`part`) when they do
    /// not fit into one.
    pub struct LiveFrame {
        pub session: String,
        /// counts the frames of the session, from 1
        pub n: u64,
        pub time: i64,
        pub width: u32,
        pub height: u32,
        /// the tiles' blob ids, 64 hex digits each, one after the other
        pub tiles: String,
        /// the uses of the mouse and keyboard done before this picture, counted in the view
        pub inputs: u64,
        /// why the mouse and keyboard did nothing ("": they did, or nothing was asked)
        pub input_error: String,
        /// why there is no picture ("": there is)
        pub error: String,
        /// the worker's run of the view, a random number: the mouse and keyboard of an order
        /// are used only when the order names it (ORDER_LIVE)
        pub run: u64,
        /// no frame: tiles of the frame that follows, which did not fit into its message
        /// (inline only; n is that frame's)
        pub part: bool,
        /// the machine's screens, where it tells them and has more than one (a worker before
        /// 0.1.13 tells none): in pixels of the picture of all of them
        pub screens: Vec<LiveScreen>,
        /// the screen the picture shows: 0 all of them, n the n-th of `screens`
        pub screen: u32,
        /// the layout of `screens` the picture was taken with: it counts up in the view
        /// whenever they change (Input::layout)
        pub layout: u32,
        /// a frame of a fluid view (the order's "fluid"): no tiles, the message holds the
        /// pieces of the picture that changed since the frame before (bb_exec::paint) -- each
        /// frame and part is to be used, in their order
        pub fluid: bool,
        /// fluid: how many parts went before this message, and whether frame and parts are all
        /// of the picture (else the frame before, n - 1, has to be in place)
        pub parts: u32,
        pub whole: bool,
    }
}

/// the side of a live view's tile (the last ones of a row and a column are smaller)
pub const LIVE_TILE: u32 = 256;
/// how long a live view goes on without hearing from the main machine (seconds)
pub const LIVE_SECS: u64 = 20;
/// frames a worker sends before the main machine says it has them
pub const LIVE_AHEAD: u64 = 3;
/// the same in a fluid view, whose frames are small
pub const LIVE_AHEAD_FLUID: u64 = 8;
/// the most a message of the live view holds with its tiles inline (the relay takes 1 MiB)
pub const LIVE_MSG_MAX: usize = 900 << 10;

/// A message of the live view with its tiles inline (ORDER_LIVE "inline"): the frame's JSON,
/// a 0 byte, and the tiles as a pack -- id, length (u32, little end first), the tile as
/// screen::tile_encode made it -- again and again.  Without tiles the JSON alone, as a worker
/// that sends none inline writes it.
pub fn live_message(frame: &LiveFrame, pack: &[u8]) -> Vec<u8> {
    let mut m = Vec::from(j::text(&frame.to_json()).as_bytes());
    if !pack.is_empty() {
        m.push(0);
        m.extend_from_slice(pack);
    }
    m
}

/// the tiles a message of the live view holds: id and the tile as it travels
pub type LiveTiles<'a> = Vec<([u8; 32], &'a [u8])>;

/// A message of the live view (opened) -> its frame and what follows it: a pack of tiles
/// (live_tiles), or the pieces of a fluid view (bb_exec::paint::read).  None: damaged.
pub fn live_message_read(m: &[u8]) -> Option<(LiveFrame, &[u8])> {
    let (text, pack) = match m.iter().position(|&b| b == 0) {
        Some(at) => (&m[..at], &m[at + 1..]),
        None => (m, &m[m.len()..]),
    };
    Some((j::parse(text).and_then(|v| LiveFrame::from_json(&v))?, pack))
}

/// the tiles of a message's pack (None: damaged)
pub fn live_tiles(mut pack: &[u8]) -> Option<LiveTiles<'_>> {
    let mut tiles = Vec::new();
    while !pack.is_empty() {
        if pack.len() < 36 {
            return None;
        }
        let id: [u8; 32] = pack[..32].try_into().ok()?;
        let len = u32::from_le_bytes(pack[32..36].try_into().ok()?) as usize;
        let rest = &pack[36..];
        if len > rest.len() {
            return None;
        }
        tiles.push((id, &rest[..len]));
        pack = &rest[len..];
    }
    Some(tiles)
}

record! {
    /// something in the folder a worker shares
    pub struct FileItem {
        pub name: String,
        pub dir: bool,
        pub size: u64,
        /// when it was changed last (seconds since 1970)
        pub time: i64,
    }
}

record! {
    /// A worker's answer to ORDER_FILES, on files_channel: several while files travel, the last
    /// one `done`.
    pub struct FilesReply {
        pub done: bool,
        /// why it was not done ("": it was), and what "put" had written by then (it stays)
        pub error: String,
        pub written: u64,
        pub bytes: u64,
        /// the folder it shares, as its own system names it
        pub root: String,
        /// "list": the folder asked for, below `root` ("": itself; '/' between the parts), what
        /// is in it, and whether that is not all of it
        pub path: String,
        pub items: Vec<FileItem>,
        pub more: bool,
        /// "put": what is there already and was to stay (nothing was written then): some of the
        /// names, how many there are, and what stands for them as they are now -- an order that
        /// names it as "what" may write over them
        pub there: Vec<String>,
        pub count: u64,
        pub what: String,
        /// "get": the files as a tree at the relay, and how many links and odd names are not
        /// among them; `near`: they lie at the worker (as Done::near)
        pub tree: TreeRef,
        pub near: bool,
        pub skipped: u64,
        /// how far it is (bytes)
        pub moved: u64,
        pub total: u64,
    }
}

/// the channel a worker answers one order for its files on
pub fn files_channel(main: &str, worker: &str, id: &str) -> String {
    format!("{}/files/{}/{}", main, worker, id)
}

/// the channel a worker sends the live view of its screen to: an inbox of the main machine
/// (the relay drops what was read of it), one per worker
pub fn live_channel(main: &str, worker: &str) -> String {
    format!("{}/live/{}/in", main, worker)
}

impl LiveFrame {
    /// the tiles across and down
    pub fn grid(&self) -> (u32, u32) {
        (self.width.div_ceil(LIVE_TILE), self.height.div_ceil(LIVE_TILE))
    }

    /// the blob ids of the tiles (None: the record is damaged)
    pub fn tile_ids(&self) -> Option<Vec<[u8; 32]>> {
        let (gx, gy) = self.grid();
        let b = self.tiles.as_bytes();
        // (reckoned in u64 and checked: a size from far beyond any screen does not wrap round)
        let want = (gx as u64).checked_mul(gy as u64).and_then(|n| n.checked_mul(64))?;
        if b.len() as u64 != want {
            return None;
        }
        b.chunks_exact(64).map(|h| core::str::from_utf8(h).ok().and_then(crate::crypt::key32)).collect()
    }
}

impl TreeRef {
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }
}

record! {
    /// a job as the main machine hands it to a worker
    pub struct JobSpec {
        pub protocol: u32,
        pub id: String,
        /// the main machine's device id (its events go to "<main>/job/<id>")
        pub main: String,
        pub project_id: String,
        pub project: String,
        /// which copy of the project on the worker: jobs of one slot run one after the other
        pub slot: String,
        /// the project's files (empty: run in the workspace as it is)
        pub tree: TreeRef,
        /// the program and its arguments, run without a shell ...
        pub argv: Vec<String>,
        /// ... or a script for a shell: "sh", "bash", "cmd", "powershell", "pwsh"
        pub shell: String,
        pub script: String,
        /// the folder inside the workspace to run in ("" = its root)
        pub cwd: String,
        pub env: Vec<EnvVar>,
        /// processors and memory to hold for it (0: all the worker lends / none in particular)
        pub cpu: u32,
        pub ram: u64,
        /// seconds until it is stopped (0: never)
        pub timeout: u64,
        /// A light job: it holds no processors and starts at once, beside the jobs that do --
        /// a screenshot, a look at a log.  LIGHT_AT_ONCE at a time, LIGHT_SECS at most.  (A
        /// worker before 0.1.4 does not know it: it runs one as a job of `cpu` processors.)
        pub light: bool,
        /// Start the program and leave it running: the job ends as soon as it has started, and
        /// the worker neither holds, watches nor ends the program.  Only where the worker's
        /// owner allows it (WorkerStatus::leave_running).  Always light.
        pub leave_running: bool,
        /// What the project needs on the worker's system, set up there before its first job
        /// (the worker's setup.rs).  A worker before 0.1.16 does not know it and runs the job.
        pub setup: Setup,
        /// files to send back: glob patterns inside the workspace
        pub outputs: Vec<String>,
        /// The main machine reaches the worker directly (near.rs): the outputs may stay there
        /// until it fetched them (Done::near).  A worker before 0.1.16 passes it over.
        pub near: bool,
        pub created: i64,
        /// a name for people (a task's name)
        pub label: String,
        /// it goes before every waiting job that is not urgent (ORDER_URGENT; it stops none)
        pub urgent: bool,
        /// A shared job (ORDER_SHARED): the ids of the workers it was offered to.  The first
        /// that has room for it takes it (taken.rs) and runs it.  Empty: this worker's alone.
        pub shared: Vec<String>,
        /// How long this worker leaves a shared job to the others once it has room for it (ms):
        /// always, and where it does not hold the project's files yet, but another one does.
        pub head: u64,
        pub head_cold: u64,
        /// (the worker's own note: the order in which its jobs came)
        pub arrived: u64,
    }
}

/// The waiting jobs a status names.  The relay takes a status of 256 KiB at the most, and with
/// hundreds of jobs that wait at every worker a list of all of them would be more than that.
pub const STATUS_QUEUED: usize = 200;
/// A shared job nobody had room for in so many days ends with an error instead of waiting on:
/// a worker that finds one that old in its inbox (it was switched off) does not start it.
pub const SHARED_DAYS: i64 = 7;
/// the project id of commands that run outside a project: they share a folder, but none of them
/// counts on what another one left there
pub const ADHOC: &str = "p-adhoc";
record! {
    /// A project's [setup] for one system: a script that brings what its jobs need there --
    /// into the worker's folders, as everything a job writes.
    pub struct Setup {
        /// as JobSpec::shell and JobSpec::script ("" as the script: there is nothing to set up)
        pub shell: String,
        pub script: String,
        /// a quick script in the same shell that ends with 0 when all of it is there already
        pub check: String,
        /// seconds until the script is stopped (0: SETUP_SECS)
        pub timeout: u64,
    }
}

/// how long a project's setup may take when it names no limit, and its check at most (seconds;
/// jobs run below the normal priority: on a machine in full use even a quick one can take long)
pub const SETUP_SECS: u64 = 1800;
pub const SETUP_CHECK_SECS: u64 = 300;

/// light jobs that run at once on a worker, beside the others
pub const LIGHT_AT_ONCE: usize = 2;
/// how long a light job may run at most (seconds)
pub const LIGHT_SECS: u64 = 600;

impl JobSpec {
    /// the command on one line, for lists and logs
    pub fn command_text(&self) -> String {
        if !self.shell.is_empty() {
            return format!("[{}] {}", self.shell, self.script.lines().next().unwrap_or(""));
        }
        self.argv.iter().map(|a| if a.contains(' ') { format!("\"{}\"", a) } else { a.clone() }).collect::<Vec<_>>().join(" ")
    }
}

/// the channel a worker reads its orders from
pub fn inbox(worker: &str) -> String {
    format!("{}/in", worker)
}

/// the channel a job's events go to
pub fn job_channel(main: &str, job: &str) -> String {
    format!("{}/job/{}", main, job)
}

/// an order to a worker: {"t": kind, ...fields}
pub fn order(kind: &str, fields: Value) -> Value {
    let mut v = j::obj([("t", j::s(kind))]);
    if let Some(m) = fields.as_object() {
        for (k, x) in m {
            v.insert(k, x.clone());
        }
    }
    v
}

pub const ORDER_START: &str = "job.start";
/// A job for the first of several workers that has room for it: {"job": JobSpec with `shared`}.
/// Known from 0.1.16 on; a worker before drops it, so it can never run one nobody gave it.
pub const ORDER_SHARED: &str = "job.shared";
/// Another worker has a shared job: {"id", "by": its device id}.  From worker to worker, sealed
/// with taken::seal.
pub const ORDER_TAKEN: &str = "job.taken";
/// A job that waits goes before those that are not urgent: {"id"}.  Known from 0.1.16 on.
pub const ORDER_URGENT: &str = "job.urgent";
pub const ORDER_CANCEL: &str = "job.cancel";
pub const ORDER_WS_REMOVE: &str = "ws.remove";
/// bring the worker's programs up to the newest release and start again (when that cuts no job off)
pub const ORDER_UPDATE: &str = "update";
/// lend something else: {"change": OfferChange} (where the worker's owner lets the main machine)
pub const ORDER_OFFER: &str = "offer.set";
/// The main machine calls this worker by another name now: {"id": names the order, "name"}.
/// The worker takes it as its own (Config::name), unless its owner keeps its settings to
/// itself (WorkerStatus::offer_locked).  Known from 0.1.16 on.
pub const ORDER_NAME: &str = "name.set";
/// Someone looks at the worker's load: measure and report every two seconds for the next
/// WATCH_SECS (asked again while the look lasts), instead of every ten.
pub const ORDER_WATCH: &str = "watch";
pub const WATCH_SECS: u64 = 30;
/// Take a picture of the screen: {"id": the picture's id}.  The worker answers in its status
/// (WorkerStatus::shot, with that id) -- where its owner lets it (WorkerStatus::shots).
pub const ORDER_SHOT: &str = "screenshot";
/// The live view of the screen: {"session", "seen": the last frame the main machine has,
/// "run": that frame's LiveFrame::run, "events": [Input], "stop": true at its end}.  The
/// worker sends a LiveFrame to its live_channel whenever its screen changed, LIVE_AHEAD at
/// most beyond `seen`, for LIVE_SECS after the last order of the session; it does what
/// `events` say first (where its owner lets it: WorkerStatus::control, and only when `run`
/// is its own: an order read again after the worker started anew uses nothing twice) and
/// answers with a frame after them.  Pictures of the screen switched off there
/// (WorkerStatus::shots) switch this off too.  From 0.1.13 on: "inline": true asks for the
/// tiles in the messages (live_message) instead of at the relay, and "screen": n for the n-th
/// of the frame's `screens` only (0: all); a worker before passes both over.  From 0.1.14 on:
/// "fluid": true asks for a fluid view (LiveFrame::fluid), and "again": a number that counts up
/// when the main machine's picture is of no use any more (a message was damaged): the next
/// frame brings all of it.
pub const ORDER_LIVE: &str = "screen.live";
/// The folder the worker shares (WorkerStatus::files): {"id": the answers' channel
/// (files_channel), "op", "path": a folder below the shared one ("": itself)} and
///   "list"                     what is in it
///   "put"    "tree", "replace" write the tree's files there; one that is there already stops
///                              all of it unless "replace" is true
///   "get"    "names", "most"   the files and folders of these names in it, as a tree of so many
///                              bytes at the most (0: any); "near": true -- it may stay at the
///                              worker (FilesReply::near), the main machine reaches it directly
///   "mkdir"  "names"           make the folders
///   "stop"                     the order `id` is given up
/// Known from 0.1.14 on.
pub const ORDER_FILES: &str = "files";
/// The main machine's terminal on the worker, where its owner switched that on
/// (WorkerStatus::terminal): a shell::ShellOrder.  Known from 0.1.16 on.
pub const ORDER_SHELL: &str = "shell";
/// What lies at the worker for the main machine to fetch directly (Done::near): {"op", "tree":
/// TreeRef, "job": whose outputs they are ("": none's)} and
///   "push"    bring it to the relay: the direct way is gone
///   "taken"   it arrived, nobody needs it here any more
/// Known from 0.1.16 on.
pub const ORDER_BLOBS: &str = "blobs";

/// a job's states, in the order it passes through them
pub const ST_SUBMITTED: &str = "submitted"; // sent to the relay, the worker has not answered yet
pub const ST_QUEUED: &str = "queued"; // the worker has it and waits for room
pub const ST_SYNCING: &str = "syncing"; // the worker fetches the project's files
pub const ST_SETUP: &str = "setup"; // the worker sets the project up, before its first job there
pub const ST_RUNNING: &str = "running";
pub const ST_COLLECTING: &str = "collecting"; // the worker uploads the outputs
/// the ends
pub const ST_DONE: &str = "done"; // exit code 0
pub const ST_FAILED: &str = "failed"; // the command ended with another exit code
pub const ST_CANCELLED: &str = "cancelled"; // stopped on request
pub const ST_KILLED: &str = "killed"; // stopped by a limit: time, memory, disk
pub const ST_ERROR: &str = "error"; // it never ran or its result is lost: refused, sync failed, no such program

/// whether a state is an end
pub fn is_final(state: &str) -> bool {
    matches!(state, ST_DONE | ST_FAILED | ST_CANCELLED | ST_KILLED | ST_ERROR)
}

/// every state a job can have (bb jobs --state takes them)
pub const STATES: &[&str] = &[ST_SUBMITTED, ST_QUEUED, ST_SYNCING, ST_SETUP, ST_RUNNING, ST_COLLECTING, ST_DONE, ST_FAILED, ST_CANCELLED, ST_KILLED, ST_ERROR];

record! {
    /// how a job ended
    pub struct Done {
        pub state: String,
        /// the command's exit code (-1 when it never ran)
        pub exit: i64,
        /// what went wrong, for "killed" and "error"
        pub error: String,
        pub duration_ms: u64,
        /// the most memory the job's processes held together (0: not measured)
        pub peak_ram: u64,
        /// the outputs it sent back
        pub artifacts: TreeRef,
        /// ... which lie at the worker, not (all of them) at the relay: the main machine fetches
        /// them there, or has them brought to the relay (ORDER_BLOBS).  Nobody does either for a
        /// while: the worker brings them there by itself.
        pub near: bool,
        /// what the sync before it had to fetch
        pub sync_files: u64,
        pub sync_bytes: u64,
        pub time: i64,
    }
}

/// what happens to a job
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// it entered a state; `detail` says more ("waiting for the workspace", "312 files")
    State { state: String, detail: String, time: i64 },
    /// output: `err` for standard error
    Log { err: bool, data: String },
    Done(Done),
}

impl Event {
    pub fn to_json(&self) -> Value {
        match self {
            Event::State { state, detail, time } => j::obj([("t", j::s("state")), ("state", j::s(state)), ("detail", j::s(detail)), ("time", Value::i64(*time))]),
            Event::Log { err, data } => j::obj([("t", j::s(if *err { "err" } else { "out" })), ("d", j::s(data))]),
            Event::Done(d) => {
                let mut v = d.to_json();
                v.insert("t", j::s("done"));
                v
            }
        }
    }

    pub fn from_json(v: &Value) -> Option<Event> {
        match j::str_of(v, "t") {
            "state" => Some(Event::State { state: String::from(j::str_of(v, "state")), detail: String::from(j::str_of(v, "detail")), time: v.get("time").and_then(Value::as_i64).unwrap_or(0) }),
            "out" | "err" => Some(Event::Log { err: j::str_of(v, "t") == "err", data: String::from(j::str_of(v, "d")) }),
            "done" => Done::from_json(v).map(Event::Done),
            _ => None,
        }
    }
}
