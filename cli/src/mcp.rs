// mcp -- `bb mcp`: Build Balancer as tools for an AI agent (Model Context Protocol, JSON-RPC
// 2.0 over standard input and output, one message per line)
//
//   bb_workers   who is there and what each lends and does
//   bb_run       run a command (or script) of a project on a worker
//   bb_task      run a task of buildbalancer.ini
//   bb_tasks     the project's tasks
//   bb_job       a job's state; can wait for its end
//   bb_logs      a job's output, in pieces
//   bb_jobs      the newest jobs
//   bb_cancel    stop a job
//   bb_urgent    have a job that waits go before the others
//   bb_fetch     bring a job's outputs into a folder
//
// Every tool answers with one JSON document (as text and as structuredContent).  A failure
// of a tool is an answer with isError, not a protocol error, so the agent can read why.
// Register it with an agent as the command `bb mcp` (e.g. `claude mcp add build-balancer -- bb mcp`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use bb_core::j::{self, Value};
use bb_core::proto::{self, EnvVar};
use bb_core::util::tick_ms;

use crate::conf::{Ctx, JobRec, Project};
use crate::jobs::{self, Request};
use crate::{each, fleet, guide, records};

/// the newest protocol revision this server was written against; an older client's own
/// revision is answered with that one
const MCP_VERSION: &str = "2025-06-18";

pub fn serve(dir: &str) -> i32 {
    agent_io::serve_stdio(|line| handle(dir, line))
}

fn response(id: Value, result: Result<Value, (i64, String)>) -> Option<String> {
    let mut v = j::obj([("jsonrpc", j::s("2.0")), ("id", id)]);
    match result {
        Ok(r) => v.insert("result", r),
        Err((code, message)) => v.insert("error", j::obj([("code", Value::i64(code)), ("message", j::s(&message))])),
    };
    let text = j::text(&v);
    if text.is_empty() {
        // (an empty line would leave the client waiting for its answer)
        let id = v.get("id").cloned().unwrap_or(Value::Null);
        let e = j::obj([("code", Value::i64(-32603)), ("message", j::s("the answer cannot be written as JSON"))]);
        return Some(format!("{}\n", j::text(&j::obj([("jsonrpc", j::s("2.0")), ("id", id), ("error", e)]))));
    }
    Some(format!("{}\n", text))
}

fn handle(dir: &str, line: &[u8]) -> Option<String> {
    let Some(req) = j::parse(line) else { return response(Value::Null, Err((-32700, String::from("not JSON")))) };
    let id = req.get("id").cloned();
    let method = j::str_of(&req, "method");
    let empty = j::obj([]);
    let params = req.get("params").unwrap_or(&empty);
    // a message without an id is a notification: nothing to answer
    let id = id?;
    let result = match method {
        "initialize" => {
            let theirs = j::str_of(params, "protocolVersion");
            Ok(j::obj([
                ("protocolVersion", j::s(if theirs.is_empty() || theirs > MCP_VERSION { MCP_VERSION } else { theirs })),
                ("capabilities", j::obj([("tools", j::obj([]))])),
                ("serverInfo", j::obj([("name", j::s("build-balancer")), ("version", j::s(bb_core::VERSION))])),
                ("instructions", j::s(guide::TEXT)),
            ]))
        }
        "ping" => Ok(j::obj([])),
        "tools/list" => Ok(j::obj([("tools", tools())])),
        "tools/call" => {
            let name = j::str_of(params, "name");
            let args = params.get("arguments").unwrap_or(&empty);
            let (doc, is_error) = match call(dir, name, args) {
                Ok(v) => (v, false),
                Err(e) => (j::obj([("ok", Value::Bool(false)), ("error", j::s(&e))]), true),
            };
            Ok(j::obj([("content", Value::Array(alloc::vec![j::obj([("type", j::s("text")), ("text", j::s(&j::pretty(&doc)))])])), ("structuredContent", doc), ("isError", Value::Bool(is_error))]))
        }
        _ => Err((-32601, format!("method {} is not known here", method))),
    };
    response(id, result)
}

/// a property of a tool's input: (name, JSON type, description)
type Prop = (&'static str, &'static str, &'static str);

fn tool(name: &str, description: &str, props: &[Prop], required: &[&str]) -> Value {
    let properties = Value::Object(
        props
            .iter()
            .map(|(n, ty, d)| {
                let mut p = j::obj([("description", j::s(d))]);
                match *ty {
                    "strings" => {
                        p.insert("type", j::s("array"));
                        p.insert("items", j::obj([("type", j::s("string"))]));
                    }
                    "map" => {
                        p.insert("type", j::s("object"));
                        p.insert("additionalProperties", j::obj([("type", j::s("string"))]));
                    }
                    t => {
                        p.insert("type", j::s(t));
                    }
                }
                (String::from(*n), p)
            })
            .collect(),
    );
    j::obj([("name", j::s(name)), ("description", j::s(description)), ("inputSchema", j::obj([("type", j::s("object")), ("properties", properties), ("required", j::strs(required))]))])
}

const P_DIR: Prop = ("project_dir", "string", "The project's folder on this machine (it or a folder above holds buildbalancer.ini). Default: the folder the server was started in.");
const P_WORKER: Prop = ("worker", "string", "A worker's name. Leave out to let the first fitting worker with room for it run the job (one that has the project's files already goes first).");
const P_NEEDS: Prop = ("needs", "string", "What the worker must have, e.g. \"os=linux cpu>=8 ram>=16G tool=cargo tag=gpu\".");
const P_WAIT: Prop = ("wait_seconds", "integer", "Wait up to this long for the job to end before answering (0: answer at once with the job id). Keep it below your own tool timeout and ask again with bb_job.");
const P_URGENT: Prop = ("urgent", "boolean", "Go before every waiting job that is not urgent (it stops none that runs). Only when a person waits for the result: the queue is shared with everybody else's jobs.");
const P_EACH: Prop = ("each", "string", "Run it on several machines at once instead of one: \"os\" = one fitting machine of each operating system in the fleet, \"worker\" = every fitting machine. Answers with one job per machine, and under `absent` the systems and machines without one; the outputs go to bb-out/SYSTEM/ (or bb-out/MACHINE/) in the project's folder. Not together with `worker`.");
const P_NOTIFY: Prop = ("notify", "boolean", "Tell the user (a message on their screen, and on their phone where they set that up) when this job ended. For a job they wait for, not for every one.");
const P_JOB: Prop = ("job", "string", "A job id, the start of one, or \"last\".");

fn tools() -> Value {
    Value::Array(alloc::vec![
        tool("bb_workers", "List the machines that lend their power: online or not, OS and architecture, processors / memory / disk lent and idle, running and queued jobs, the build tools found there, tags. One with stuck_seconds above 0 answers but starts no job: leave it out and tell the user its hint. Call this before deciding where to run something.", &[], &[]),
        tool(
            "bb_run",
            "Run a command on a worker: the project's files are sent first (only what changed), the command runs in the worker's copy, files matching `outputs` come back into the project folder. Returns the job with state, exit_code and log_tail once it ended, or its id when wait_seconds ran out.",
            &[
                ("command", "strings", "The program and its arguments, run without a shell, e.g. [\"cargo\", \"build\", \"--release\"]. Either this or `script`."),
                ("script", "string", "A script for the worker's shell instead of `command` (sh on Linux, cmd on Windows)."),
                ("shell", "string", "The shell for `script`: sh, bash, cmd, powershell or pwsh."),
                P_WORKER,
                P_EACH,
                P_NEEDS,
                ("cpu", "integer", "Processors the job holds on the worker (default: all it lends, so jobs there run one at a time)."),
                ("ram", "string", "Memory the job holds, like \"8G\"."),
                ("timeout", "string", "Stop the job after this long, like \"30m\"."),
                ("outputs", "strings", "Files to bring back, relative to the project's root: a file, a folder, or a glob like \"build/**/*.exe\"."),
                ("env", "map", "Environment variables for the command."),
                ("cwd", "string", "The folder inside the project to run in (default: its root)."),
                ("slot", "string", "A separate copy of the project on the worker (default \"main\"); jobs of one slot run one after the other."),
                ("sync", "boolean", "Send the project's files first (default true)."),
                ("light", "boolean", "A light job: it holds no processors and starts at once, beside the jobs that do (a screenshot, a look at a log, `ls`). Two at a time per worker, 10 minutes at most."),
                P_URGENT,
                P_NOTIFY,
                ("leave_running", "boolean", "Start the program and leave it running on the worker (an app with a window, a server): the job ends as soon as it has started. Only where the worker's owner allows it (bb-worker config --leave-running yes). Without it, everything a job starts -- also with nohup or & -- ends with the job."),
                P_DIR,
                P_WAIT,
            ],
            &[],
        ),
        tool("bb_task", "Run a task defined in the project's buildbalancer.ini ([task.NAME]).", &[("task", "string", "The task's name."), P_WORKER, P_EACH, P_URGENT, P_NOTIFY, P_DIR, P_WAIT], &["task"]),
        tool("bb_tasks", "List the tasks the project's buildbalancer.ini defines.", &[P_DIR], &[]),
        tool("bb_job", "The state of a job: state, exit_code, error, duration, outputs, the end of its log. With wait_seconds it waits for the job to end. Outputs of a finished job are fetched into the project folder.", &[P_JOB, P_WAIT, ("log_tail_lines", "integer", "Lines of output to include (default 40).")], &["job"]),
        tool("bb_logs", "A job's output from a byte position on (the whole log may be large: read it in pieces, or only its tail).", &[P_JOB, ("from_byte", "integer", "Start here (default 0); use next_byte of the last answer to continue."), ("max_bytes", "integer", "At most this much (default 20000)."), ("tail_lines", "integer", "Instead of a position: the last N lines.")], &["job"]),
        tool(
            "bb_jobs",
            "The newest jobs with their states; `more` says how many older ones fit as well.",
            &[
                ("limit", "integer", "How many (default 20, at most 200)."),
                ("project", "string", "Only this project's jobs (its name)."),
                ("state", "string", "Only jobs in this state: submitted, queued, syncing, setup, running, collecting, done, failed, cancelled, killed, error, or open for every job that has not ended."),
            ],
            &[],
        ),
        tool("bb_cancel", "Stop a job; everything it started on the worker ends.", &[P_JOB], &["job"]),
        tool("bb_urgent", "Have a job that waits go before every waiting job that is not urgent. Only when a person waits for the result.", &[P_JOB], &["job"]),
        tool("bb_fetch", "Bring a finished job's outputs into a folder (default: the project folder, same relative paths).", &[P_JOB, ("to", "string", "Another folder to write them to.")], &["job"]),
    ])
}

fn a_str<'a>(a: &'a Value, k: &str) -> &'a str {
    a.get(k).and_then(Value::as_str).unwrap_or("")
}

fn a_u64(a: &Value, k: &str) -> u64 {
    a.get(k).and_then(Value::as_u64).unwrap_or(0)
}

fn a_strs(a: &Value, k: &str) -> Vec<String> {
    a.get(k).and_then(Value::as_array).map(|v| v.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default()
}

fn project(a: &Value) -> Option<Project> {
    let dir = a_str(a, "project_dir");
    Project::find(&if dir.is_empty() { plat::cwd() } else { bb_core::util::abs_path(dir) })
}

fn no_project() -> String {
    format!("no {} in project_dir or above: run `bb init` in the project's root first", crate::conf::PROJECT_FILE)
}

/// wait for a job's end up to `secs`, fetch its outputs when it ended, and describe it
fn settle(ctx: &Ctx, rec: &mut JobRec, secs: u64, tail: usize) -> Result<Value, String> {
    if secs > 0 {
        jobs::follow(ctx, rec, Some(tick_ms() + secs.min(3600) * 1000), &mut |_| {}, &mut |_| {})?;
    } else {
        jobs::pump(ctx, rec, 0)?;
    }
    let mut files = Vec::new();
    let mut fetch_error = String::new();
    // (as bb run -d --no-fetch / --to sent it)
    let to = (!rec.fetch_to.is_empty()).then(|| rec.fetch_to.clone());
    if proto::is_final(&rec.state) && !rec.artifacts.is_empty() && rec.fetched_to.is_empty() && !rec.no_fetch {
        match jobs::fetch(ctx, rec, to.as_deref()) {
            Ok(f) => files = f,
            Err(e) => fetch_error = e,
        }
    }
    let mut doc = jobs::job_json(ctx, rec, tail);
    if !files.is_empty() {
        doc.insert("output_files", j::strs(&files[..files.len().min(200)]));
    }
    if !fetch_error.is_empty() {
        doc.insert("fetch_error", j::s(&fetch_error));
    }
    // (this server may be all that ever runs here: `bb` looks for old jobs after its answer)
    records::tidy(&ctx.dir);
    if !proto::is_final(&rec.state) {
        doc.insert("hint", j::s("not finished yet: call bb_job with this job id (and wait_seconds) to follow it"));
    }
    Ok(doc)
}

/// settle() for a job that was sent just now: whatever fails then, the answer names the job --
/// who hears of an error only sends it once more
fn sent(ctx: &Ctx, rec: &mut JobRec, secs: u64, tail: usize) -> Value {
    settle(ctx, rec, secs, tail).unwrap_or_else(|e| {
        let mut doc = jobs::job_json(ctx, rec, 0);
        doc.insert("hint", j::s(&format!("the job was sent, but how it stands could not be asked ({}): call bb_job with this job id, and do not send it again", e)));
        doc
    })
}

/// whether a call is to run on several machines (each.rs; "": on one)
fn each_of(a: &Value, task: &'static str) -> Result<&'static str, String> {
    let (named, asked) = (!a_str(a, "worker").is_empty(), each::mode(a_str(a, "each"))?);
    match (named, asked) {
        (true, "") => Ok(""),
        (true, _) => Err(String::from("`each` picks the machines itself: either it or `worker`")),
        (false, "") => Ok(task),
        (false, m) => Ok(m),
    }
}

/// run on several machines and wait for all of them, up to `secs` together
fn run_each(ctx: &Ctx, project: Option<&Project>, req: &Request, each: &str, secs: u64) -> Result<Value, String> {
    let mut views = fleet::fleet(ctx)?;
    let mut notes = Vec::new();
    let mut recs = each::send(ctx, project, req, each, None, false, &mut views, &mut |m| notes.push(String::from(m)))?;
    let absent = each::absent(&recs);
    let end = tick_ms() + secs.min(3600) * 1000;
    let mut docs = Vec::new();
    for r in recs.iter_mut() {
        docs.push(sent(ctx, r, end.saturating_sub(tick_ms()).div_ceil(1000), 40));
    }
    let (over, ok) = each::verdict(&recs, &absent);
    Ok(j::obj([("ok", Value::Bool(ok)), ("finished", Value::Bool(over)), ("jobs", Value::Array(docs)), ("absent", each::absent_json(&absent)), ("notes", j::strs(&notes))]))
}

fn call(dir: &str, name: &str, a: &Value) -> Result<Value, String> {
    let ctx = Ctx::load(dir)?;
    match name {
        "bb_workers" => {
            let mut views = fleet::fleet(&ctx)?;
            bb_main::direct::look(&ctx, &mut views, false);
            Ok(j::obj([("workers", Value::Array(views.iter().map(fleet::view_json).collect()))]))
        }
        "bb_run" => {
            let argv = a_strs(a, "command");
            let script = String::from(a_str(a, "script"));
            if argv.is_empty() == script.is_empty() {
                return Err(String::from("give either `command` (an array: program and arguments) or `script` (text for the worker's shell)"));
            }
            let sync = a.get("sync").and_then(Value::as_bool).unwrap_or(true);
            let project = project(a);
            if project.is_none() && sync {
                return Err(no_project());
            }
            let env: Vec<EnvVar> = a.get("env").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|v| EnvVar { name: k.clone(), value: String::from(v) })).collect()).unwrap_or_default();
            let ram = a_str(a, "ram");
            let timeout = a_str(a, "timeout");
            let req = Request {
                worker: String::from(a_str(a, "worker")),
                needs: String::from(a_str(a, "needs")),
                cpu: a_u64(a, "cpu") as u32,
                ram: if ram.is_empty() { 0 } else { bb_core::util::size_parse(ram).ok_or("ram: a size like \"8G\"")? },
                timeout: if timeout.is_empty() { 0 } else { bb_core::util::dur_parse(timeout).ok_or("timeout: a duration like \"30m\"")? },
                shell: if script.is_empty() { String::new() } else if a_str(a, "shell").is_empty() { String::from("default") } else { String::from(a_str(a, "shell")) },
                argv,
                script,
                cwd: String::from(a_str(a, "cwd")),
                env,
                outputs: a_strs(a, "outputs"),
                slot: String::from(a_str(a, "slot")),
                label: String::new(),
                sync,
                light: a.get("light").and_then(Value::as_bool).unwrap_or(false),
                leave_running: a.get("leave_running").and_then(Value::as_bool).unwrap_or(false),
                notify: a.get("notify").and_then(Value::as_bool).unwrap_or(false),
                urgent: a.get("urgent").and_then(Value::as_bool).unwrap_or(false),
                ..Request::default()
            };
            let each = each_of(a, "")?;
            if !each.is_empty() {
                return run_each(&ctx, project.as_ref(), &req, each, a_u64(a, "wait_seconds"));
            }
            let mut views = fleet::fleet(&ctx)?;
            let mut notes = Vec::new();
            let mut rec = jobs::submit(&ctx, project.as_ref(), &req, &mut views, &mut |m| notes.push(String::from(m)))?;
            let mut doc = sent(&ctx, &mut rec, a_u64(a, "wait_seconds"), 40);
            doc.insert("sync", j::strs(&notes));
            Ok(doc)
        }
        "bb_task" => {
            let project = project(a).ok_or_else(no_project)?;
            let t = project.task(a_str(a, "task"))?;
            let req = Request {
                worker: if a_str(a, "worker").is_empty() { t.worker.clone() } else { String::from(a_str(a, "worker")) },
                needs: t.needs.clone(),
                cpu: t.cpu,
                ram: t.ram,
                timeout: t.timeout,
                argv: t.argv.clone(),
                script: t.script.clone(),
                shell: if t.script.is_empty() { String::new() } else if t.shell.is_empty() { String::from("default") } else { t.shell.clone() },
                systems: t.systems.clone(),
                cwd: t.cwd.clone(),
                env: t.env.clone(),
                outputs: t.outputs.clone(),
                slot: t.slot.clone(),
                label: t.name.clone(),
                urgent: a.get("urgent").and_then(Value::as_bool).unwrap_or(t.urgent),
                sync: true,
                notify: a.get("notify").and_then(Value::as_bool).unwrap_or(false),
                ..Request::default()
            };
            let each = each_of(a, t.each)?;
            if !each.is_empty() {
                return run_each(&ctx, Some(&project), &req, each, a_u64(a, "wait_seconds"));
            }
            let mut views = fleet::fleet(&ctx)?;
            let mut rec = jobs::submit(&ctx, Some(&project), &req, &mut views, &mut |_| {})?;
            Ok(sent(&ctx, &mut rec, a_u64(a, "wait_seconds"), 40))
        }
        "bb_tasks" => {
            let project = project(a).ok_or_else(no_project)?;
            let list: Vec<Value> = project.tasks.iter().map(|t| j::obj([("name", j::s(&t.name)), ("command", j::s(&if t.script.is_empty() { t.argv.join(" ") } else { format!("sh: {}", t.script) })), ("command_per_system", Value::Object(t.systems.iter().map(|c| (c.os.clone(), j::s(&if c.script.is_empty() { c.argv.join(" ") } else { format!("sh: {}", c.script) }))).collect())), ("each", j::s(t.each)), ("needs", j::s(&t.needs)), ("outputs", j::strs(&t.outputs))])).collect();
            Ok(j::obj([("project", j::s(&project.name)), ("dir", j::s(&project.dir)), ("tasks", Value::Array(list))]))
        }
        "bb_job" => {
            let mut rec = ctx.find_job(a_str(a, "job"))?;
            let tail = a.get("log_tail_lines").and_then(Value::as_u64).unwrap_or(40) as usize;
            settle(&ctx, &mut rec, a_u64(a, "wait_seconds"), tail)
        }
        "bb_logs" => {
            let mut rec = ctx.find_job(a_str(a, "job"))?;
            jobs::pump(&ctx, &mut rec, 0)?;
            let fin = Value::Bool(proto::is_final(&rec.state));
            let tail = a_u64(a, "tail_lines") as usize;
            if tail > 0 {
                return Ok(j::obj([("job", j::s(&rec.id)), ("state", j::s(&rec.state)), ("finished", fin), ("text", j::s(&jobs::log_tail(&ctx, &rec, tail))), ("log_bytes", j::n(rec.log_bytes))]));
            }
            let from = a_u64(a, "from_byte");
            let max = a.get("max_bytes").and_then(Value::as_u64).unwrap_or(20_000).clamp(100, 1 << 20) as usize;
            let mut b = jobs::log_part(&ctx, &rec.id, from, max);
            // do not cut a character in two
            while !b.is_empty() && core::str::from_utf8(&b).is_err_and(|e| e.error_len().is_none()) {
                b.pop();
            }
            Ok(j::obj([("job", j::s(&rec.id)), ("state", j::s(&rec.state)), ("finished", fin), ("text", j::s(&String::from_utf8_lossy(&b))), ("next_byte", j::n(from + b.len() as u64)), ("log_bytes", j::n(rec.log_bytes))]))
        }
        "bb_jobs" => {
            let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(20).clamp(1, 200) as usize;
            let filter = records::Filter { project: String::from(a_str(a, "project")), state: String::from(a_str(a, "state")), count: limit };
            filter.check()?;
            let (list, more) = records::pick(&ctx, &filter);
            Ok(j::obj([("jobs", Value::Array(list.iter().map(|r| jobs::job_json(&ctx, r, 0)).collect())), ("more", j::n(more as u64))]))
        }
        "bb_cancel" => {
            let mut rec = ctx.find_job(a_str(a, "job"))?;
            jobs::pump(&ctx, &mut rec, 0)?;
            if !proto::is_final(&rec.state) {
                jobs::cancel(&ctx, &rec)?;
                jobs::follow(&ctx, &mut rec, Some(tick_ms() + 15_000), &mut |_| {}, &mut |_| {})?;
            }
            Ok(jobs::job_json(&ctx, &rec, 10))
        }
        "bb_urgent" => {
            let mut rec = ctx.find_job(a_str(a, "job"))?;
            jobs::pump(&ctx, &mut rec, 0)?;
            bb_main::shared::hurry(&ctx, &rec)?;
            jobs::pump(&ctx, &mut rec, 0)?;
            Ok(jobs::job_json(&ctx, &rec, 0))
        }
        "bb_fetch" => {
            let mut rec = ctx.find_job(a_str(a, "job"))?;
            jobs::pump(&ctx, &mut rec, 0)?;
            let to = a_str(a, "to");
            let files = jobs::fetch(&ctx, &mut rec, (!to.is_empty()).then_some(to))?;
            let mut doc = jobs::job_json(&ctx, &rec, 0);
            doc.insert("output_files", j::strs(&files[..files.len().min(500)]));
            Ok(doc)
        }
        _ => Err(format!("no tool \"{}\"", name)),
    }
}
