// notify_cmd -- bb notify: the address messages go to besides the screen, and what is told
//
// The address is a secret (whoever has it reads along): it is never printed, neither as text
// nor with --json -- only which service it belongs to.

use alloc::format;
use alloc::string::String;

use bb_core::j::{self, Value};
use bb_main::notify::{self, Settings};

use crate::{ctx, parse, CmdResult, Reply};

/// bb notify [--url URL [--kind ntfy|discord]] [--test] [--off]
pub fn notify(args: &[String]) -> CmdResult {
    let cli = parse(args, &["--url", "--kind"], &["--test", "--off"], &[], false)?;
    // (the settings are the main machine's: elsewhere this says so)
    let dir = ctx(&cli)?.dir;
    if !cli.pos.is_empty() || (cli.flag("--off") && (cli.flag("--test") || cli.value("--url").is_some())) || (cli.value("--kind").is_some() && cli.value("--url").is_none()) {
        return Err(String::from("bb notify [--url URL [--kind ntfy|discord]] [--test] | --off"));
    }
    let mut text = String::new();
    if cli.flag("--off") {
        let s = notify::change(&dir, &mut |s| {
            s.url.clear();
            s.kind.clear();
        })?;
        return Ok(Reply::ok("The address is forgotten: nothing goes to your phone any more.\n", doc(&s)));
    }
    if let Some(url) = cli.value("--url") {
        let kind = cli.value("--kind").unwrap_or("");
        let t = notify::target(url, kind)?;
        notify::change(&dir, &mut |s| {
            s.url = String::from(url.trim());
            s.kind = String::from(kind);
        })?;
        text += &format!("Messages go to {} from now on.  `bb notify --test` sends one.\nOnly the project, the task or the job's number, the machine and how it ended are sent -- never the command,\nits output, paths, or anything of the relay.\n", t.shown());
    }
    let s = notify::load(&dir);
    if cli.flag("--test") {
        if s.url.is_empty() {
            return Err(String::from("there is no address yet: bb notify --url URL (https://ntfy.sh/TOPIC, or a Discord webhook)"));
        }
        let t = notify::target(&s.url, &s.kind)?;
        notify::send(&t, "Build Balancer", "This is how a message looks.").map_err(|e| e.why)?;
        text += &format!("Sent to {}.\n", t.shown());
    }
    if text.is_empty() {
        text = told(&s);
    }
    if !s.background {
        text += "Nobody tells anything yet: switch on \"Im Hintergrund weiterlaufen und benachrichtigen\" (\"Keep running in the\nbackground and notify me\") in the settings of the Build Balancer app on this machine.\n";
    }
    Ok(Reply::ok(text, doc(&s)))
}

fn jobs(s: &Settings) -> &str {
    match s.which.as_str() {
        _ if s.no_jobs => "off",
        "" => "own",
        which => which,
    }
}

/// what is told, for people
fn told(s: &Settings) -> String {
    let jobs = match jobs(s) {
        "off" => "nothing",
        "failed" => "those you started in the app or sent with --notify, and every one that failed",
        "all" => "every one that ended",
        _ => "those you started in the app or sent with --notify",
    };
    let yes = |no: bool| if no { "no" } else { "yes" };
    let phone = match notify::target(&s.url, &s.kind) {
        _ if s.url.is_empty() => String::from("no address (bb notify --url URL)"),
        Ok(t) => t.shown(),
        Err(e) => e,
    };
    format!("jobs                   {}\nmachines gone or back  {}\nroom that runs out     {}\nto the phone           {}\n{}", jobs, yes(s.no_machines), yes(s.no_space), phone, if s.background && s.muted { "Muted right now (the menu of the app's symbol).\n" } else { "" })
}

fn doc(s: &Settings) -> Value {
    let kind = notify::target(&s.url, &s.kind).map_or("", |t| t.kind.name());
    j::obj([
        ("ok", Value::Bool(true)),
        ("background", Value::Bool(s.background)),
        ("muted", Value::Bool(s.muted)),
        ("jobs", j::s(jobs(s))),
        ("machines", Value::Bool(!s.no_machines)),
        ("space", Value::Bool(!s.no_space)),
        ("phone", j::obj([("set", Value::Bool(!s.url.is_empty())), ("kind", j::s(kind))])),
    ])
}
