//! relite: relic5-lite. relic5's read commands for ONE session, read straight from its JSONL transcript.
//!
//! No hub, no database, no network. Turns follow relic5's own pipeline, so `relite conversation` counts what
//! `relic5 conversation` counts:
//!   relic4-scan  engine.rs extract (role + text per line), parse/mod.rs (a line without a time takes the file's
//!                last one; a row belongs to the sessionId written on its line)
//!   relic-extract clean.rs (strip <system-reminder>, slash commands -> "/x args", drop tags / prefixes / texts)
//!   msgkey dedupe (role, ts, text) and relic5 recap.py _fold_repeats (a prompt's second copy within 30 min)
//! Read-only: nothing under ~/.claude or ~/.codex is ever written.

use chrono::{DateTime, FixedOffset, TimeZone, Utc};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const HELP: &str = "relite: relic5-lite, one session straight from its JSONL (no hub, no database, no network)

  relite tail [<session>...] [--role user|assistant] [--human] [--since 2h] [--n 50] [-f] [--full]
                                  the newest messages; -f keeps following the file as it is written.
                                  No session: every session on this machine written in the last day
                                  (--since), merged by time, like `relic5 tail`; narrow it with --oracle,
                                  --path, --here; -f also picks up sessions that start later
  relite find <words>... [--n 20] [--since 30d] [--role user|assistant|tool] [--tools] [--self] [--human] [--full] [--oracle NAME] [--path WORDS] [--here]
                                  the newest turns on this machine holding every word (case-blind; Thai as is). No
                                  index: it goes back in time, newest file first, and stops once it has --n turns
                                  that no older file can beat. The session it is typed in is left out (--self keeps it).
                                  --tools also matches tool calls (the whole command, path or query), shown as tool:<name>
  relite chain <session> [--before 3] [--after 3] [--scope auto|worktree|repo] [--gap-hours 6]
                                  time travel: the sessions before and after one in the same worktree
                                  (repo when it is alone there), each with its first ask and last reply;
                                  gaps and sessions that ran side by side are marked
  relite conversation <session> [--tools] [--role user] [--human] [--offset 0] [--limit 0] [--json]
                                  the whole session, every turn in full (same turns relic5 counts)
  relite recap <session> [--limit 20|0]   turns asked, tools, files edited, how it ended
  relite handoff <session> [--role user]   paste-ready block for a new session's first prompt
  relite show <session> <seq> [--before 2] [--after 2]   turn <seq> of `conversation` (1 = first) in full
  relite where <session>          the file a session id resolves to
  relite last [tail options]       the previous session in this folder, printed like `relite tail` (default
                                  --n 20): the newest other session with a typed turn that no other Claude Code
                                  is still running; inside a session, that session itself is skipped
  relite hook [--n 10] [--max 9000]   a Claude Code hook (SessionStart, matcher compact): reads the hook
                                  JSON on stdin, prints the session's last turns as additionalContext, so
                                  the exact words come back after a compaction
                                  --last  for matcher startup|clear: the previous session in this folder instead
                                  as a PreCompact hook: prints instructions for the summary (not the turns)
  relite sessions [--oracle NAME] [--path WORDS] [--here] [--since 2d] [--n 20]
                                  newest sessions first: time, id, size, repo, worktree/path, title (alias: ls)
                                  --oracle NAME   the repo is NAME or NAME-oracle (--oracle neo, --oracle purrbot)
                                  --path WORDS    every word is in the session's folder (--path book12, --path /opt/Code/x)
                                  --here          this folder's sessions only
                                  --since 2d      written in the last 2 days (m, h, d, w)
                                  --group         one line per checkout (the same oracle cloned in many places),
                                                  each with the `relite ls --path …` that picks it

<session>: a full session id, a prefix (8 chars is enough), or a path to a .jsonl file. A prefix matching more
than one file prints every candidate and exits 2. Looked for in $RELITE_CLAUDE (default ~/.claude/projects/*/)
and $RELITE_CODEX (default ~/.codex/sessions/YYYY/MM/DD/). Subagent files (<id>/subagents/) count with their
parent, as on the hub; --no-subagents reads the main file only. --human takes Claude Code's mid-turn wrapper
off a typed message and drops agent traffic from user turns.
Times are Bangkok (+07), like relic5.";

const SAME_WINDOW_MS: i64 = 1_800_000;
/// where read_back starts: a file's last 2 MB, grown until the turns it needs are in
const TAIL_BYTES: u64 = 2 * 1024 * 1024;
/// the most read_back reads of one file, about 1 s; on 80 recent sessions the farthest turn needed was 13.5 MB back
const MOST_BYTES: u64 = 256 * 1024 * 1024;
const EDITS: [&str; 5] = ["Edit", "Write", "MultiEdit", "NotebookEdit", "apply_patch"];
const DROP_TAGS: [&str; 13] = [
    "task-notification", "subagent_notification", "goal_context", "hook_prompt", "local-command-stdout",
    "local-command-stderr", "local-command-caveat", "bash-input", "bash-stdout", "bash-stderr",
    "environment_context", "user_instructions", "teammate-message",
];
const DROP_PREFIXES: [&str; 17] = [
    "Stop hook feedback:", "Base directory for this skill:", "[Request interrupted by user",
    "Caveat: The messages below were generated", "# AGENTS.md instructions", "API Error:",
    "No response requested.", "[Image: original ", "Tool loaded.", "[Workflow harness — user request]",
    "# /loop — schedule a recurring", "Warning: The maximum number of unified exec processes",
    "This session is being continued from a previous conversation", "A session-scoped Stop hook is now active",
    "(Re-invocation of /", "[Image: source: ", "Another Claude session sent a message:",
];
const DROP_TEXTS: [&str; 11] = [
    "(holding)", "Holding, unchanged.", "Unchanged. Re-arming.", "No change since last check.", "Idle.",
    "(silent — home)", "⏳", "_(quiet — codex parked, board unchanged)_ 🌱", "Prompt is too long",
    "health-check-ping", "Continue from where you left off.",
];
/// a "user" turn that is agent traffic, not a person typing (--human drops these)
const AGENT_TRAFFIC: [&str; 6] = ["[from ", "<pasted_content", "<channel ", "<task-notification", "[relite-", "Back: "];

struct Fail(String, i32);
type R<T> = Result<T, Fail>;
fn fail<T>(msg: impl Into<String>, code: i32) -> R<T> {
    Err(Fail(msg.into(), code))
}

fn rx(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("regex"))
}
fn strip_rx() -> &'static Regex {
    static C: OnceLock<Regex> = OnceLock::new();
    rx(&C, r"(?s)<system-reminder>.*?(?:</system-reminder>|\z)")
}
fn wrapper_rx() -> &'static Regex {
    // relic5 search._WRAPPER: the mid-turn wrapper around a typed message
    static C: OnceLock<Regex> = OnceLock::new();
    rx(&C, r"the user sent a new message while you were working:|this is how claude code surfaces messages the user sends mid-turn.*?(?:conversation turn\.|$)|address the message above as you continue this turn\.")
}
fn bare_rx() -> &'static Regex {
    static C: OnceLock<Regex> = OnceLock::new();
    rx(&C, r"(?is)the user sent a new message while you were working:\s*|\s*this is how claude code surfaces messages the user sends mid-turn.*?(?:conversation turn\.|\z)|\s*address the message above as you continue this turn\.")
}
fn image_rx() -> &'static Regex {
    static C: OnceLock<Regex> = OnceLock::new();
    rx(&C, r"(?m)^\[Image: source: [^\]]*\]$")
}
fn uuid_rx() -> &'static Regex {
    static C: OnceLock<Regex> = OnceLock::new();
    rx(&C, r"([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\.jsonl$")
}
fn file_rx() -> &'static Regex {
    static C: OnceLock<Regex> = OnceLock::new();
    rx(&C, r#""file_path"\s*:\s*"([^"]+)""#)
}

// ---------- small text helpers (relic5 py.rs) ----------

fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn invisible(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FEFF}' | '\u{00AD}' | '\u{180E}')
}
fn ljust(s: &str, n: usize) -> String {
    let l = s.chars().count();
    if l >= n { s.to_string() } else { format!("{s}{}", " ".repeat(n - l)) }
}

// ---------- resolve ----------

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}
fn root(var: &str, default: &str) -> PathBuf {
    match std::env::var(var) {
        Ok(v) if !v.is_empty() => PathBuf::from(v.replacen('~', &home().to_string_lossy(), 1)),
        _ => home().join(default),
    }
}
fn dirs(p: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    v.sort();
    v
}
fn files(p: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> =
        fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    v.sort();
    v
}

pub fn sid_of(path: &Path) -> String {
    let s = path.to_string_lossy();
    match uuid_rx().captures(&s) {
        Some(c) => c[1].to_string(),
        None => path.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default(),
    }
}

/// A session id, prefix or path -> the one file. Globs the two roots only (fleet rule: never sweep ~).
fn resolve_in(ident: &str, claude: &Path, codex: &Path) -> R<PathBuf> {
    if ident.ends_with(".jsonl") || ident.contains('/') {
        let p = PathBuf::from(ident.replacen('~', &home().to_string_lossy(), 1));
        if !p.is_file() {
            return fail(format!("relite: no such file: {}\n  ls {}", p.display(), p.parent().map(|x| x.display().to_string()).unwrap_or(".".into())), 2);
        }
        return Ok(p);
    }
    if ident.len() < 4 || !ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return fail(format!("relite: '{ident}' is not a session id or a .jsonl path\n  relite where 840b12d9"), 2);
    }
    let mut hits = vec![];
    for d in dirs(claude) {
        for f in files(&d) {
            let n = f.file_name().unwrap().to_string_lossy().to_string();
            if n.starts_with(ident) && n.ends_with(".jsonl") {
                hits.push(f);
            }
        }
    }
    for y in dirs(codex) {
        for m in dirs(&y) {
            for d in dirs(&m) {
                for f in files(&d) {
                    let n = f.file_name().unwrap().to_string_lossy().to_string();
                    if n.starts_with("rollout-") && n.ends_with(".jsonl") && n.contains(&format!("-{ident}")) {
                        hits.push(f);
                    }
                }
            }
        }
    }
    hits.sort();
    hits.dedup();
    match hits.len() {
        0 => fail(
            format!("relite: no session file matches '{ident}' under {} or {}\n  relite <command> /path/to/<session>.jsonl", claude.display(), codex.display()),
            1,
        ),
        1 => Ok(hits.remove(0)),
        n => {
            let list = hits.iter().map(|h| format!("  {}  {}", sid_of(h), h.display())).collect::<Vec<_>>().join("\n");
            fail(format!("relite: '{ident}' matches {n} sessions; give more of the id, or the path:\n{list}"), 2)
        }
    }
}

fn resolve(ident: &str) -> R<PathBuf> {
    resolve_in(ident, &root("RELITE_CLAUDE", ".claude/projects"), &root("RELITE_CODEX", ".codex/sessions"))
}

// ---------- time ----------

fn ms_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => {
            let f = n.as_f64()?;
            Some(if f > 1e12 { f as i64 } else { (f * 1000.0) as i64 })
        }
        Value::String(t) if t.chars().nth(10) == Some('T') => DateTime::parse_from_rfc3339(t)
            .or_else(|_| DateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S%.f%z"))
            .ok()
            .map(|d| d.timestamp_millis()),
        _ => None,
    }
}
fn bkk() -> FixedOffset {
    FixedOffset::east_opt(7 * 3600).unwrap()
}
/// 'YYYY-MM-DDTHH:MM' in Bangkok time (relic5 py::th)
fn th(ms: Option<i64>) -> String {
    ms.and_then(|m| Utc.timestamp_millis_opt(m).single()).map(|d| d.with_timezone(&bkk()).format("%Y-%m-%dT%H:%M").to_string()).unwrap_or_default()
}
fn when(ms: Option<i64>) -> String {
    th(ms).replace('T', " ")
}

// ---------- read ----------

fn s<'a>(v: Option<&'a Value>) -> &'a str {
    v.and_then(Value::as_str).unwrap_or("")
}

/// relic4-scan engine.rs content_text
fn content_text(c: Option<&Value>) -> String {
    match c {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter(|it| matches!(s(it.get("type")), "text" | "input_text" | "output_text"))
            .map(|it| s(it.get("text")).to_string())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn tag_body<'a>(t: &'a str, tag: &str) -> &'a str {
    let open = format!("<{tag}>");
    let Some(a) = t.find(&open).map(|a| a + open.len()) else { return "" };
    let z = t[a..].find(&format!("</{tag}>")).map_or(t.len(), |z| a + z);
    t[a..z].trim()
}

/// relic-extract clean.rs Clean::apply with its defaults: the text kept, or None when the message is dropped
pub fn clean(raw: &str) -> Option<String> {
    let mut t = strip_rx().replace_all(raw, "").into_owned();
    let h = t.trim_start_matches(invisible);
    if h.starts_with("<command-message>") || h.starts_with("<command-name>") {
        let args = tag_body(h, "command-args");
        if args.is_empty() {
            return None;
        }
        t = format!("{} {args}", tag_body(h, "command-name")).trim().to_string();
    }
    let t = t.trim_matches(invisible);
    if t.is_empty() {
        return None;
    }
    let tagged = DROP_TAGS.iter().any(|g| {
        t.strip_prefix('<').and_then(|r| r.strip_prefix(g)).is_some_and(|r| r.starts_with('>') || r.starts_with(char::is_whitespace))
    });
    if tagged || DROP_PREFIXES.iter().any(|p| t.starts_with(p)) || DROP_TEXTS.contains(&t) || t.len() > 1_000_000 {
        return None;
    }
    Some(t.to_string())
}

/// relic5 recap._call: what the agent said it was doing, and the command or file it ran on
fn call_line(args: &Value) -> String {
    call_text(args, 400, 600)
}

/// a tool call as one line: its description and its input (command, path, pattern, url, query or prompt); `raw` and
/// `how` cap the characters kept (usize::MAX = all of it, what `relite find --tools` matches against)
fn call_text(args: &Value, raw: usize, cap: usize) -> String {
    let parsed;
    let a = match args {
        Value::String(x) => match serde_json::from_str::<Value>(x) {
            Ok(v) => {
                parsed = v;
                &parsed
            }
            Err(_) => return head(&squash(x), raw),
        },
        v => v,
    };
    let Some(o) = a.as_object() else { return head(&a.to_string(), raw) };
    let what = s(o.get("description"));
    let how = ["command", "file_path", "pattern", "url", "query", "prompt"]
        .iter()
        .find_map(|k| o.get(*k).filter(|v| !v.is_null() && v.as_str() != Some("")))
        .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
        .unwrap_or_default();
    [what.to_string(), head(&squash(&how), cap)].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ")
}

#[derive(Clone, Debug)]
pub struct Row {
    pub role: String, // user | assistant | tool
    pub ms: Option<i64>,
    pub text: String,
    pub name: String, // tool name
    pub args: Value,  // tool input
    pub line: usize,
    pub path: String,
}

struct Src {
    pos: u64,
    line: usize,
    buf: Vec<u8>,
    last_ms: Option<i64>, // relic-scan: a line without its own time takes the file's last one
    session: String,      // the first session id written in the file (Codex: session_meta)
    mid: bool,            // began mid-file (Session::back): the first, partial line is dropped
}

/// One session, read incrementally: read() again picks up what was appended. Like relic-scan, a row belongs to the
/// session id written on its line: the session's file and its subagents (whose lines carry the parent's id) are read,
/// and lines of another session (a resumed or forked file begins with the one it came from) are left out.
pub struct Session {
    pub path: PathBuf,
    pub sid: String,
    pub name: String,
    pub cwd: String,
    pub first: Option<i64>,
    pub last: Option<i64>,
    pub msgs: Vec<Row>,
    pub tools: Vec<Row>,
    subagents: bool,
    /// read only each file's last `back` bytes (0 = whole file); read_back grows it until the turns needed are in
    pub back: u64,
    /// read only each file's first `cap` bytes (0 = whole file): chain wants the first ask
    pub cap: u64,
    keys: HashSet<(String, Option<i64>, String)>,
    srcs: HashMap<PathBuf, Src>,
}

fn walk(p: &Path, out: &mut Vec<PathBuf>) {
    for d in dirs(p) {
        walk(&d, out);
    }
    out.extend(files(p).into_iter().filter(|f| f.extension().is_some_and(|e| e == "jsonl")));
}

impl Session {
    pub fn new(path: PathBuf, subagents: bool) -> Session {
        let sid = sid_of(&path);
        Session {
            path, sid, name: String::new(), cwd: String::new(), first: None, last: None, msgs: vec![], tools: vec![],
            subagents, back: 0, cap: 0, keys: HashSet::new(), srcs: HashMap::new(),
        }
    }

    fn files(&self) -> Vec<PathBuf> {
        let mut out = vec![self.path.clone()];
        if self.subagents {
            let ps = self.path.to_string_lossy();
            walk(&PathBuf::from(&ps[..ps.len() - ".jsonl".len()]).join("subagents"), &mut out);
        }
        out
    }

    /// Parse the lines added since the last read, in every file of the session; return the new text rows.
    pub fn read(&mut self) -> std::io::Result<Vec<Row>> {
        let mut new = vec![];
        for path in self.files() {
            let mut f = fs::File::open(&path)?;
            let mut src = self.srcs.remove(&path).unwrap_or_else(|| {
                let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                let mid = self.back > 0 && len > self.back;
                Src { pos: if mid { len - self.back } else { 0 }, line: 0, buf: vec![], last_ms: None, session: String::new(), mid }
            });
            f.seek(SeekFrom::Start(src.pos))?;
            let mut data = vec![];
            if self.cap > 0 {
                (&mut f).take(self.cap.saturating_sub(src.pos)).read_to_end(&mut data)?;
            } else {
                f.read_to_end(&mut data)?;
            }
            src.pos += data.len() as u64;
            let mut all = std::mem::take(&mut src.buf);
            all.extend(data);
            if src.mid {
                match all.iter().position(|&b| b == b'\n') {
                    Some(i) => {
                        all.drain(..=i);
                        src.mid = false;
                    }
                    None => all.clear(),
                }
            }
            // only whole lines: the one still being written waits for the next read
            match all.iter().rposition(|&b| b == b'\n') {
                None => src.buf = all,
                Some(cut) => {
                    src.buf = all[cut + 1..].to_vec();
                    for raw in all[..cut].split(|&b| b == b'\n') {
                        src.line += 1;
                        if let Ok(v @ Value::Object(_)) = serde_json::from_slice::<Value>(raw) {
                            if let Some(r) = self.take(&v, &mut src, &path) {
                                new.push(r);
                            }
                        }
                    }
                }
            }
            self.srcs.insert(path, src);
        }
        Ok(new)
    }

    fn take(&mut self, r: &Value, src: &mut Src, path: &Path) -> Option<Row> {
        let typ = s(r.get("type"));
        let p = r.get("payload").filter(|x| x.is_object());
        let ms = match ms_of(r.get("timestamp")) {
            Some(m) => {
                src.last_ms = Some(m);
                Some(m)
            }
            None => src.last_ms,
        };
        let mut own = s(r.get("sessionId")).to_string();
        if own.is_empty() && typ == "session_meta" {
            own = s(p.and_then(|p| p.get("id"))).to_string();
        }
        if !own.is_empty() && src.session.is_empty() {
            src.session = own.clone();
        }
        let line_sid = if own.is_empty() { src.session.clone() } else { own };
        if !line_sid.is_empty() && line_sid != self.sid {
            return None;
        }
        if let Some(m) = ms {
            self.first = Some(self.first.map_or(m, |f| f.min(m)));
            self.last = Some(self.last.map_or(m, |l| l.max(m)));
        }
        if self.cwd.is_empty() {
            self.cwd = s(r.get("cwd")).to_string();
            if self.cwd.is_empty() && matches!(typ, "session_meta" | "turn_context") {
                self.cwd = s(p.and_then(|p| p.get("cwd"))).to_string();
            }
        }
        match typ {
            "custom-title" if !s(r.get("customTitle")).is_empty() => self.name = s(r.get("customTitle")).to_string(),
            "ai-title" if self.name.is_empty() => self.name = s(r.get("aiTitle")).to_string(),
            _ => {}
        }
        let (role, c) = if let Some(m) = r.get("message").filter(|m| m.is_object()) {
            (s(m.get("role")), m.get("content"))
        } else if typ == "response_item" && s(p.and_then(|p| p.get("type"))) == "message" {
            (s(p.and_then(|p| p.get("role"))), p.and_then(|p| p.get("content")))
        } else if typ == "user" || typ == "assistant" {
            (typ, r.get("content"))
        } else {
            ("", None)
        };
        let at = |name: &str, args: Value| Row {
            role: "tool".into(), ms, text: String::new(), name: name.to_string(), args, line: src.line,
            path: path.display().to_string(),
        };
        // tool calls: Claude tool_use blocks, Codex function_call / custom_tool_call
        if role == "assistant" {
            for b in c.and_then(Value::as_array).into_iter().flatten() {
                if s(b.get("type")) == "tool_use" {
                    let name = s(b.get("name"));
                    self.tools.push(at(if name.is_empty() { "?" } else { name }, b.get("input").cloned().unwrap_or(Value::Null)));
                }
            }
        }
        if let Some(p) = p.filter(|_| typ == "response_item") {
            if matches!(s(p.get("type")), "function_call" | "custom_tool_call") {
                let args = p.get("arguments").or(p.get("input")).cloned().unwrap_or(Value::Null);
                let name = s(p.get("name"));
                self.tools.push(at(if name.is_empty() { "?" } else { name }, args));
            }
        }
        if role != "user" && role != "assistant" {
            return None;
        }
        let raw = content_text(c);
        let raw = raw.trim_matches(|c: char| c == ' ' || c == '\t' || c == '\n' || c == '\r');
        if raw.is_empty() {
            return None;
        }
        let text = clean(raw)?;
        // msgkey = md5([s, role, ts, text]): the same message written twice is one row
        if !self.keys.insert((role.to_string(), ms, raw.to_string())) {
            return None;
        }
        let row = Row { role: role.into(), ms, text, name: String::new(), args: Value::Null, line: src.line, path: path.display().to_string() };
        self.msgs.push(row.clone());
        Some(row)
    }

    /// what relic5 prints as `repo`: a Claude session's project folder (the encoded cwd); else from the cwd
    pub fn repo(&self) -> String {
        let proj = self.path.parent().and_then(|p| p.file_name()).map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        if proj.starts_with('-') {
            return proj;
        }
        let parts: Vec<&str> = self.cwd.split('/').filter(|x| !x.is_empty()).collect();
        match parts.iter().position(|x| *x == "github.com") {
            Some(i) => parts[i + 1..(i + 3).min(parts.len())].join("/"),
            None => parts.last().map(|x| x.to_string()).unwrap_or_default(),
        }
    }

    /// the turns relic5 shows: ordered by time, a prompt's second copy folded away
    pub fn turns(&self) -> Vec<Row> {
        let mut rows = self.msgs.clone();
        rows.sort_by_key(|t| (t.ms.is_none(), t.ms.unwrap_or(0)));
        fold_repeats(rows)
    }
}

/// A user turn as the human typed it: no mid-turn wrapper, no [Image: source: ...] line, whitespace collapsed
fn said(text: &str) -> String {
    let t = image_rx().replace_all(text, " ");
    squash(&wrapper_rx().replace_all(&squash(&t).to_lowercase(), " "))
}

/// relic5 recap._fold_repeats: a user turn saying what the previous user turn said, within 30 min, is its copy
pub fn fold_repeats(turns: Vec<Row>) -> Vec<Row> {
    let mut out = vec![];
    let mut last: Option<(String, Option<i64>)> = None;
    for t in turns {
        if t.role == "user" {
            let (sd, at) = (said(&t.text), t.ms);
            if let Some((ls, Some(lat))) = &last {
                if !sd.is_empty() && sd == *ls && at.is_some_and(|a| a - lat <= SAME_WINDOW_MS) {
                    continue;
                }
            }
            last = Some((sd, at));
        }
        out.push(t);
    }
    out
}

fn is_agent(t: &Row) -> bool {
    t.role == "user" && AGENT_TRAFFIC.iter().any(|p| t.text.trim_start().starts_with(p))
}

/// a user turn without Claude Code's mid-turn wrapper ("The user sent a new message while you were working: ...")
pub fn bare(text: &str) -> String {
    let t = bare_rx().replace_all(text, "");
    let t = t.trim();
    if t.is_empty() { text.trim().to_string() } else { t.to_string() }
}

/// --human: the wrapper taken off, then agent traffic dropped (counts without --human are relic5's)
fn pick(turns: Vec<Row>, role: Option<&str>, human: bool) -> Vec<Row> {
    turns
        .into_iter()
        .filter(|t| role.is_none_or(|r| t.role == r))
        .map(|t| if human && t.role == "user" { Row { text: bare(&t.text), ..t } } else { t })
        .filter(|t| !(human && is_agent(t)))
        .collect()
}

// ---------- args ----------

struct Args(Vec<String>);

impl Args {
    fn opt(&mut self, name: &str) -> R<Option<String>> {
        match self.0.iter().position(|a| a == name) {
            Some(i) if i + 1 < self.0.len() => {
                let v = self.0[i + 1].clone();
                self.0.drain(i..i + 2);
                Ok(Some(v))
            }
            Some(_) => fail(format!("relite: {name} needs a value"), 2),
            None => Ok(None),
        }
    }
    fn flag(&mut self, name: &str) -> bool {
        match self.0.iter().position(|a| a == name) {
            Some(i) => {
                self.0.remove(i);
                true
            }
            None => false,
        }
    }
    fn num(&mut self, name: &str, default: i64) -> R<i64> {
        match self.opt(name)? {
            None => Ok(default),
            Some(v) if v.is_empty() => Ok(default),
            Some(v) => v.parse().or_else(|_| fail(format!("relite: {name} must be a number, got '{v}'"), 2)),
        }
    }
    fn rest(&self, n: usize, usage: &str) -> R<Vec<String>> {
        if let Some(bad) = self.0.iter().find(|x| x.starts_with('-')) {
            return fail(format!("relite: unknown option {bad}\n  {usage}"), 2);
        }
        if self.0.len() < n {
            return fail(format!("usage: {usage}"), 2);
        }
        Ok(self.0.clone())
    }
}

fn load(ident: &str, subagents: bool) -> R<Session> {
    let mut s = Session::new(resolve(ident)?, subagents);
    s.read().map_err(|e| Fail(format!("relite: cannot read {}: {e}", s.path.display()), 1))?;
    Ok(s)
}

// ---------- commands ----------

fn header(s: &Session, tail: &str) -> String {
    format!("{}  {}\n{}  {} .. {} +07  {tail}", s.sid, s.name, s.repo(), th(s.first), th(s.last))
}

fn conversation(mut a: Args) -> R<()> {
    let (tools, human, json_out, sub) = (a.flag("--tools"), a.flag("--human"), a.flag("--json"), !a.flag("--no-subagents"));
    let role = a.opt("--role")?.filter(|r| !r.is_empty());
    let (off, lim) = (a.num("--offset", 0)?.max(0) as usize, a.num("--limit", 0)?.max(0) as usize);
    let id = &a.rest(1, "relite conversation <session> [--tools] [--role user] [--human] [--offset 0] [--limit 0] [--json]")?[0];
    let s = load(id, sub)?;
    let mut turns = s.turns();
    if tools {
        let mut seen = HashSet::new();
        for x in &s.tools {
            let line = call_line(&x.args);
            if seen.insert((x.ms, line.clone())) {
                turns.push(Row { text: line, ..x.clone() });
            }
        }
        turns.sort_by_key(|t| (t.ms.unwrap_or(0), t.role == "tool"));
    }
    let turns = pick(turns, role.as_deref(), human);
    let page: Vec<&Row> = turns.iter().skip(off).take(if lim == 0 { usize::MAX } else { lim }).collect();
    if json_out {
        let rows: Vec<Value> = page
            .iter()
            .map(|t| json!({"role": t.role, "name": t.name, "ts_th": th(t.ms), "text": t.text, "path": t.path, "line": t.line}))
            .collect();
        println!("{}", json!({"uuid": s.sid, "name": s.name, "repo": s.repo(), "path": s.path, "total": turns.len(), "offset": off, "turns": rows}));
        return Ok(());
    }
    println!("{}\n", header(&s, &format!("{} turns", turns.len())));
    for t in page {
        if t.role == "tool" {
            println!("   {} {}: {}", th(t.ms).get(11..16).unwrap_or(""), t.name, t.text);
        } else {
            println!("── {} {}\n{}\n", when(t.ms), t.role, t.text.trim_end());
        }
    }
    Ok(())
}

fn ranked(d: &HashMap<String, usize>) -> Vec<(String, usize)> {
    let mut v: Vec<(String, usize)> = d.iter().map(|(k, n)| (k.clone(), *n)).collect();
    v.sort_by(|x, y| y.1.cmp(&x.1).then(x.0.cmp(&y.0)));
    v
}

fn recap(mut a: Args) -> R<()> {
    let sub = !a.flag("--no-subagents");
    let limit = a.num("--limit", 20)?.max(0) as usize;
    let id = &a.rest(1, "relite recap <session> [--limit 20|0]")?[0];
    let s = load(id, sub)?;
    let turns = s.turns();
    let user: Vec<&Row> = turns.iter().filter(|t| t.role == "user").collect();
    let shown = if limit == 0 { &user[..] } else { &user[user.len().saturating_sub(limit)..] };
    println!("{}", header(&s, &format!("{} turns asked, {} shown", user.len(), shown.len())));
    for t in shown {
        println!("  {}  {}", th(t.ms), head(&squash(&t.text), 160));
    }
    let (mut tools, mut files) = (HashMap::new(), HashMap::new());
    for x in &s.tools {
        *tools.entry(x.name.clone()).or_insert(0) += 1;
        if EDITS.contains(&x.name.as_str()) {
            let body = x.args.as_str().map(str::to_string).unwrap_or_else(|| x.args.to_string());
            for c in file_rx().captures_iter(&body) {
                *files.entry(c[1].to_string()).or_insert(0) += 1;
            }
        }
    }
    println!("tools: {}", ranked(&tools).iter().take(12).map(|(k, n)| format!("{k} {n}")).collect::<Vec<_>>().join(", "));
    let f = ranked(&files).into_iter().take(12).map(|x| x.0).collect::<Vec<_>>().join(", ");
    println!("files edited: {}", if f.is_empty() { "none".into() } else { f });
    if let Some(l) = turns.iter().rev().find(|t| t.role == "assistant") {
        println!("ended {}: {}", th(l.ms), head(&squash(&head(&l.text, 1200)), 300));
    }
    if limit > 0 && user.len() > limit {
        println!("relite recap {} --limit 0   ({} earlier turns)", head(&s.sid, 8), user.len() - limit);
    }
    Ok(())
}

fn handoff(mut a: Args) -> R<()> {
    let sub = !a.flag("--no-subagents");
    let user_only = a.opt("--role")?.is_some();
    let id = &a.rest(1, "relite handoff <session> [--role user]")?[0];
    let s = load(id, sub)?;
    let turns = s.turns();
    let user: Vec<usize> = (0..turns.len()).filter(|&i| turns[i].role == "user").collect();
    if user.is_empty() {
        println!();
        return Ok(());
    }
    let mut lines = vec![];
    for (n, &i) in user.iter().enumerate() {
        if let Some(prev) = turns[..i].iter().rev().find(|t| t.role == "assistant").filter(|_| !user_only) {
            let p = squash(&prev.text);
            let cut = 80.max(p.chars().count() / 2);
            let more = if p.chars().count() > cut { "…" } else { "" };
            lines.push(format!("  agent: {}{more}", head(&p, cut)));
        }
        let stamp = if n == 0 || n == user.len() - 1 { format!("[{}] ", when(turns[i].ms)) } else { String::new() };
        lines.push(format!("{stamp}me: {}", turns[i].text.trim()));
    }
    let times: Vec<Option<i64>> = user.iter().map(|&i| turns[i].ms).collect();
    let mut gaps: Vec<f64> =
        times.windows(2).filter_map(|w| Some((w[1]? - w[0]?) as f64 / 1000.0)).collect();
    let span = match (times[0], times[times.len() - 1]) {
        (Some(a), Some(b)) => (b - a) as f64 / 1000.0,
        _ => 0.0,
    };
    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = match gaps.len() {
        0 => 0.0,
        n if n % 2 == 1 => gaps[n / 2],
        n => (gaps[n / 2 - 1] + gaps[n / 2]) / 2.0,
    };
    let longest = gaps.last().copied().unwrap_or(0.0);
    println!(
        "Handoff from session {} ({}), {} turns over {:.1} h; median gap {:.0} min, longest {:.1} h.\n",
        s.sid, s.name, user.len(), span / 3600.0, median / 60.0, longest / 3600.0
    );
    println!("{}", lines.join("\n"));
    Ok(())
}

fn show(mut a: Args) -> R<()> {
    let sub = !a.flag("--no-subagents");
    let (before, after) = (a.num("--before", 2)?.max(0) as usize, a.num("--after", 2)?.max(0) as usize);
    let r = a.rest(2, "relite show <session> <seq> [--before 2] [--after 2]")?;
    let s = load(&r[0], sub)?;
    let turns = s.turns();
    let n: usize = r[1].parse().or_else(|_| fail(format!("relite: <seq> is a turn number (1..{}), got '{}'", turns.len(), r[1]), 2))?;
    if n == 0 || n > turns.len() {
        return fail(format!("relite: turn {n} is out of range: this session has {} turns\n  relite show {} {}", turns.len(), r[0], turns.len()), 2);
    }
    let i = n - 1;
    let near = |t: &Row| format!("   {} {}: {}", when(t.ms), t.role, head(&squash(&t.text), 200));
    for t in &turns[i.saturating_sub(before)..i] {
        println!("{}", near(t));
    }
    let t = &turns[i];
    println!("── {} {}  {}  {}:{}", when(t.ms), t.role, s.sid, t.path, t.line);
    println!("{}\n", t.text.trim_end());
    for t in turns.iter().skip(i + 1).take(after) {
        println!("{}", near(t));
    }
    Ok(())
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "local".into())
}

/// the label tail prints for a session: its title, else its repo, else its id
fn label(s: &Session) -> String {
    if !s.name.is_empty() {
        return s.name.clone();
    }
    let r = repo_place(&s.cwd).0;
    if r.is_empty() { s.sid.clone() } else { r }
}

/// one message is often written twice (a queued prompt, a re-sent block, Claude Code's api-request-blob copy of an
/// earlier reply, undated so it lands at a later time): tail and hook show it once
fn once_key(sid: &str, x: &Row) -> (String, String, String) {
    (sid.to_string(), x.role.clone(), if x.role == "user" { said(&x.text) } else { squash(&x.text) })
}

/// the front of a tail line, relic5 tail's columns: time, machine, role, session title
fn tail_head(host: &str, s: &Session, x: &Row) -> String {
    format!("{} {} {} {}", th(x.ms), ljust(host, 9), ljust(&x.role, 9), ljust(&head(&label(s), 24), 24))
}

/// The all-session tail's windows, one per file, grown together four times each round. Only the newest n rows over
/// all files are shown, so a file needs more only while its window starts after the n-th newest row (after the cut
/// while there are fewer): a busy session's last 2 MB can hold a handful of turns, and the merge must not skip its
/// older ones. `shown` is what tail shows of a file's rows.
fn grow_together(paths: &[PathBuf], sub: bool, n: usize, cut: Option<i64>, shown: &dyn Fn(&Session, &[Row]) -> Vec<Row>) -> Vec<(Session, Vec<Row>)> {
    let read_at = |p: &Path, back: u64| {
        let mut s = Session { back, ..Session::new(p.to_path_buf(), sub) };
        let rows = s.read().unwrap_or_default();
        (s, rows)
    };
    let mut back = vec![TAIL_BYTES; paths.len()];
    let mut cur: Vec<(Session, Vec<Row>)> = paths.iter().map(|p| read_at(p, TAIL_BYTES)).collect();
    while n > 0 {
        let mut times: Vec<i64> = cur.iter().flat_map(|(s, r)| shown(s, r)).filter_map(|r| r.ms).collect();
        times.sort_unstable_by(|x, y| y.cmp(x));
        let line = if times.len() >= n { times[n - 1] } else { cut.unwrap_or(i64::MIN) };
        let mut grew = false;
        for (i, p) in paths.iter().enumerate() {
            let len = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            // the window's own start time: any timestamped line counts, so a window of tool output with no turn in it
            // still says how far back it reaches
            let reaches = cur[i].0.first.is_some_and(|m| m <= line);
            if reaches || back[i] >= len || back[i] >= MOST_BYTES {
                continue;
            }
            back[i] = (back[i] * 4).min(MOST_BYTES);
            cur[i] = read_at(p, back[i]);
            grew = true;
        }
        if !grew {
            break;
        }
    }
    cur
}

fn tail(mut a: Args) -> R<()> {
    let (follow, full, human, sub) = (a.flag("-f"), a.flag("--full"), a.flag("--human"), !a.flag("--no-subagents"));
    let role = a.opt("--role")?.filter(|r| !r.is_empty());
    let n = a.num("--n", 50)?.max(0) as usize;
    let most = a.num("--sessions", 30)?.max(1) as usize;
    let every = a.opt("--interval")?.and_then(|x| x.parse::<f64>().ok()).unwrap_or(1.0);
    let mut filter = Filter::from(&mut a)?;
    let usage = "relite tail [<session>] [--oracle NAME] [--path WORDS] [--here] [--since 1d] [--role user|assistant] [--human] [--n 50] [-f] [--full]";
    let ids = a.rest(0, usage)?;
    let cut = filter.since.map(|t| DateTime::<Utc>::from(t).timestamp_millis());
    // no session: every session on this machine written in the window (default the last day), like `relic5 tail`
    let many = ids.is_empty();
    let start = std::time::SystemTime::now();
    if many && filter.since.is_none() {
        filter.since = Some(start - std::time::Duration::from_secs(86_400));
    }
    let keep = |rows: Vec<Row>| -> Vec<Row> {
        pick(rows, role.as_deref(), human).into_iter().filter(|r| cut.is_none_or(|c| r.ms.is_some_and(|m| m >= c))).collect()
    };
    // a file's rows as tail shows them: by time, repeats folded, filtered, each turn once (a later copy dropped)
    let shown = |s: &Session, rows: &[Row]| -> Vec<Row> {
        let mut v = rows.to_vec();
        v.sort_by_key(|t| t.ms.unwrap_or(0));
        let mut once = HashSet::new();
        keep(fold_repeats(v)).into_iter().filter(|r| once.insert(once_key(&s.sid, r))).collect()
    };
    let (mut ss, mut got): (Vec<Session>, Vec<Vec<Row>>) = (vec![], vec![]);
    if many {
        let hits = scan(&filter);
        if hits.is_empty() && !follow {
            return fail(format!("relite: no session written in the window for {}\n  relite tail --since 7d", filter.what()), 1);
        }
        let paths: Vec<PathBuf> = hits.into_iter().take(most).map(|h| h.path).collect();
        let cur = grow_together(&paths, sub, n, cut, &shown);
        for (s, rows) in cur {
            ss.push(s);
            got.push(rows);
        }
    } else {
        for id in &ids {
            let mut s = Session::new(resolve(id)?, sub);
            got.push(s.read().unwrap_or_default());
            ss.push(s);
        }
    }
    let mut first: Vec<(usize, Row)> = vec![];
    for (i, rows) in got.iter().enumerate() {
        first.extend(shown(&ss[i], rows).into_iter().map(|r| (i, r)));
    }
    first.sort_by_key(|(_, t)| t.ms.unwrap_or(0));
    // copies are dropped before the newest n are taken, so --n rows print; an older turn's key counts as seen, so a
    // copy of it appended later is not shown as news
    let skip = first.len().saturating_sub(n);
    let host = hostname();
    let mut seen: HashSet<_> = first[..skip].iter().map(|(i, r)| once_key(&ss[*i].sid, r)).collect();
    let mut emit = |rows: Vec<(usize, Row)>, ss: &[Session]| {
        let mut out = std::io::stdout().lock();
        for (i, x) in rows {
            let s = &ss[i];
            let sq = squash(&x.text);
            if !seen.insert(once_key(&s.sid, &x)) {
                continue;
            }
            let h = tail_head(&host, s, &x);
            let r = if full {
                writeln!(out, "── {}  {}\n{}\n", h.trim_end(), head(&s.sid, 8), x.text.trim_end())
            } else {
                writeln!(out, "{h} {}", head(&sq, 110))
            };
            if r.is_err() {
                std::process::exit(0); // the reader went away (| head)
            }
        }
        let _ = out.flush();
    };
    emit(if n == 0 { vec![] } else { first.split_off(skip) }, &ss);
    let mut polls = 0u64;
    while follow {
        std::thread::sleep(std::time::Duration::from_secs_f64(every));
        polls += 1;
        // every ~30 s look for sessions that started after the tail did
        if many && polls % (30.0 / every).ceil().max(1.0) as u64 == 0 {
            let known: HashSet<PathBuf> = ss.iter().map(|s| s.path.clone()).collect();
            let fresh = Filter { since: Some(start), oracle: filter.oracle.clone(), words: filter.words.clone(), here: filter.here };
            for h in scan(&fresh) {
                if !known.contains(&h.path) {
                    let mut s = Session { back: TAIL_BYTES, ..Session::new(h.path, sub) };
                    let _ = s.read(); // what it wrote before we saw it counts as already shown
                    ss.push(s);
                }
            }
        }
        let mut rows: Vec<(usize, Row)> = vec![];
        for (i, s) in ss.iter_mut().enumerate() {
            if let Ok(r) = s.read() {
                rows.extend(keep(r).into_iter().map(|r| (i, r)));
            }
        }
        if !rows.is_empty() {
            rows.sort_by_key(|(_, t)| t.ms.unwrap_or(0));
            emit(rows, &ss);
        }
    }
    Ok(())
}

/// The title a session last gave itself (custom-title, else ai-title), read from the file's last 256 KB only
fn title_of(path: &Path) -> String {
    let Ok(mut f) = fs::File::open(path) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(SeekFrom::Start(len.saturating_sub(256 * 1024)));
    let mut buf = vec![];
    let _ = f.read_to_end(&mut buf);
    let (mut custom, mut ai) = (String::new(), String::new());
    for raw in buf.split(|&b| b == b'\n') {
        if !raw.windows(6).any(|w| w == b"-title") {
            continue;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(raw) {
            match s(v.get("type")) {
                "custom-title" if !s(v.get("customTitle")).is_empty() => custom = s(v.get("customTitle")).into(),
                "ai-title" if !s(v.get("aiTitle")).is_empty() => ai = s(v.get("aiTitle")).into(),
                _ => {}
            }
        }
    }
    if custom.is_empty() { ai } else { custom }
}

/// Claude Code's project folder name for a cwd: '/' and '.' become '-'
fn project_key(cwd: &Path) -> String {
    cwd.to_string_lossy().chars().map(|c| if c == '/' || c == '.' { '-' } else { c }).collect()
}

/// The cwd a session started in: the first `cwd` in the file's first 64 KB (Claude lines, Codex session_meta)
fn cwd_of(path: &Path) -> String {
    let Ok(f) = fs::File::open(path) else { return String::new() };
    let mut buf = vec![];
    let _ = f.take(64 * 1024).read_to_end(&mut buf);
    for raw in buf.split(|&b| b == b'\n') {
        if !raw.windows(5).any(|w| w == b"\"cwd\"") {
            continue;
        }
        if let Ok(v) = serde_json::from_slice::<Value>(raw) {
            let c = s(v.get("cwd"));
            let c = if c.is_empty() { s(v.get("payload").and_then(|p| p.get("cwd"))) } else { c };
            if !c.is_empty() {
                return c.to_string();
            }
        }
    }
    String::new()
}

/// cwd -> (repo, place): '/x/github.com/org/neo-oracle/wt/slug/sub' -> ("neo-oracle", "wt/slug/sub");
/// not under github.com: (last folder, "")
pub fn repo_place(cwd: &str) -> (String, String) {
    let parts: Vec<&str> = cwd.split('/').filter(|x| !x.is_empty()).collect();
    let at = match parts.iter().rposition(|x| *x == "github.com") {
        Some(i) if parts.len() > i + 2 => Some(i + 2),
        // ~/.herdr/worktrees/neo-oracle/<wt>, ~/orca/workspaces/neo-oracle/<x>: the first "*-oracle" folder
        _ => parts.iter().position(|x| x.ends_with("-oracle")),
    };
    match at {
        Some(i) => (parts[i].to_string(), parts[i + 1..].join("/")),
        None => (parts.last().map(|x| x.to_string()).unwrap_or_default(), String::new()),
    }
}

/// the checkout a cwd is in: everything up to and including the repo folder
pub fn checkout_of(cwd: &str) -> String {
    let (repo, place) = repo_place(cwd);
    if repo.is_empty() {
        return cwd.to_string();
    }
    let c = cwd.trim_end_matches('/');
    let c = if place.is_empty() { c } else { c.strip_suffix(&format!("/{place}")).unwrap_or(c) };
    c.to_string()
}

/// --oracle NAME: the repo is NAME or NAME-oracle (neo = neo-oracle, purrbot = purrbot)
fn is_oracle(repo: &str, name: &str) -> bool {
    let (r, n) = (repo.to_lowercase(), name.to_lowercase());
    r == n || r == format!("{n}-oracle") || n == format!("{r}-oracle")
}

/// a word as the shell needs it: as is when plain, else in single quotes
fn shell_word(w: &str) -> String {
    if !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-~".contains(c)) {
        w.to_string()
    } else {
        format!("'{}'", w.replace('\'', "'\"'\"'"))
    }
}

struct Hit {
    at: std::time::SystemTime,
    size: u64,
    path: PathBuf,
    cwd: Option<String>,
}

/// which sessions: --oracle, --path (all words), --here, --since (file written within)
#[derive(Default)]
struct Filter {
    oracle: Option<String>,
    words: Vec<String>,
    here: bool,
    since: Option<std::time::SystemTime>,
}

impl Filter {
    fn from(a: &mut Args) -> R<Filter> {
        let mut f = Filter { here: a.flag("--here"), oracle: a.opt("--oracle")?.filter(|x| !x.is_empty()), ..Default::default() };
        // --path may be given more than once; every value must be in the path
        while let Some(w) = a.opt("--path")? {
            // a path word matches the encoded folder name: "/opt/x.y" and "opt-x-y" both work
            f.words.extend(w.split_whitespace().map(|w| project_key(Path::new(w)).to_lowercase()));
        }
        if let Some(d) = a.opt("--since")? {
            f.since = Some(std::time::SystemTime::now() - std::time::Duration::from_millis(dur_ms(&d)? as u64));
        }
        Ok(f)
    }
    fn what(&self) -> String {
        let mut w = vec![];
        if let Some(o) = &self.oracle {
            w.push(format!("--oracle {o}"));
        }
        if !self.words.is_empty() {
            w.push(format!("--path '{}'", self.words.join(" ")));
        }
        if self.here {
            w.push("--here".into());
        }
        if w.is_empty() { "any folder".into() } else { w.join(" ") }
    }
}

/// '30m', '2h', '7d', '2w' (a bare number is hours) -> milliseconds
fn dur_ms(d: &str) -> R<i64> {
    let d = d.trim();
    let (num, unit) = d.split_at(d.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(d.len()));
    let n: f64 = num.parse().or_else(|_| fail(format!("relite: '{d}' is not a duration\n  --since 2h   (m, h, d, w)"), 2))?;
    let k = match unit {
        "m" | "min" => 60_000.0,
        "" | "h" => 3_600_000.0,
        "d" => 86_400_000.0,
        "w" => 604_800_000.0,
        _ => return fail(format!("relite: '{d}': the unit is m, h, d or w\n  --since 2h"), 2),
    };
    Ok((n * k) as i64)
}

/// every session file the filter lets through, newest first (main files only; subagents belong to their parent)
fn scan(f: &Filter) -> Vec<Hit> {
    let (claude, codex) = (root("RELITE_CLAUDE", ".claude/projects"), root("RELITE_CODEX", ".codex/sessions"));
    let want = if f.here { std::env::current_dir().map(|d| project_key(&d)).unwrap_or_default().to_lowercase() } else { String::new() };
    let fresh = |m: &fs::Metadata| f.since.is_none_or(|s| m.modified().is_ok_and(|t| t >= s));
    let jsonl = |d: &Path| files(d).into_iter().filter(|f| f.extension().is_some_and(|e| e == "jsonl")).collect::<Vec<_>>();
    let hit = |p: PathBuf, cwd: Option<String>| {
        p.metadata().ok().filter(|m| fresh(m)).map(|m| Hit { at: m.modified().unwrap_or(std::time::UNIX_EPOCH), size: m.len(), path: p, cwd })
    };
    let mut all: Vec<Hit> = vec![];
    for d in dirs(&claude) {
        let key = d.file_name().unwrap().to_string_lossy().to_lowercase();
        if (f.here && key != want) || !f.words.iter().all(|w| key.contains(w.as_str())) {
            continue;
        }
        if f.oracle.as_ref().is_some_and(|o| !key.contains(&o.to_lowercase())) {
            continue; // cheap first cut on the folder name; the cwd decides below
        }
        all.extend(jsonl(&d).into_iter().filter_map(|p| hit(p, None)));
    }
    if !f.here {
        for y in dirs(&codex) {
            for m in dirs(&y) {
                for d in dirs(&m) {
                    for p in jsonl(&d) {
                        let Some(h) = hit(p, None) else { continue };
                        if f.words.is_empty() && f.oracle.is_none() {
                            all.push(h);
                            continue;
                        }
                        let cwd = cwd_of(&h.path);
                        let key = project_key(Path::new(&cwd)).to_lowercase();
                        if f.words.iter().all(|w| key.contains(w.as_str())) {
                            all.push(Hit { cwd: Some(cwd), ..h });
                        }
                    }
                }
            }
        }
    }
    if let Some(o) = &f.oracle {
        for h in all.iter_mut().filter(|h| h.cwd.is_none()) {
            h.cwd = Some(cwd_of(&h.path));
        }
        all.retain(|h| is_oracle(&repo_place(h.cwd.as_deref().unwrap_or("")).0, o));
    }
    all.sort_by(|x, y| y.at.cmp(&x.at));
    all
}

fn sessions(mut a: Args) -> R<()> {
    let group = a.flag("--group");
    let n = a.num("--n", 20)?.max(0) as usize;
    let filter = Filter::from(&mut a)?;
    let usage = "relite sessions [--oracle NAME] [--path WORDS] [--here] [--since 2d] [--group] [--n 20]";
    if let Some(x) = a.rest(0, usage)?.first() {
        return fail(format!("relite: sessions takes no bare words, got '{x}'\n  relite sessions --path {x}\n  relite sessions --oracle {x}"), 2);
    }
    let oracle = filter.oracle.clone();
    let mut all = scan(&filter);
    if all.is_empty() {
        return fail(format!("relite: no sessions for {}{}\n  relite sessions --n 20", filter.what(), filter.since.map_or("", |_| " in that --since window")), 1);
    }
    let total = all.len();
    if group {
        // one line per checkout: how many sessions, the newest, and the command that lists only that one
        let mut by: Vec<(String, usize, std::time::SystemTime)> = vec![];
        for h in all.iter_mut() {
            let root = checkout_of(h.cwd.get_or_insert_with(|| cwd_of(&h.path)));
            match by.iter_mut().find(|x| x.0 == root) {
                Some(x) => x.1 += 1,
                None => by.push((root, 1, h.at)),
            }
        }
        by.sort_by(|x, y| y.1.cmp(&x.1).then(y.2.cmp(&x.2)));
        let o = oracle.as_deref().map(|o| format!("--oracle {o} ")).unwrap_or_default();
        for (root, k, at) in &by {
            let at: DateTime<Utc> = (*at).into();
            println!("{k:>6}  newest {}  {}", at.with_timezone(&bkk()).format("%Y-%m-%d %H:%M"), if root.is_empty() { "(no cwd)" } else { root });
            if !root.is_empty() {
                println!("        relite ls {o}--path {}", shell_word(root));
            }
        }
        println!("{total} sessions in {} checkouts", by.len());
        return Ok(());
    }
    for h in all.iter_mut().take(if n == 0 { usize::MAX } else { n }) {
        let cwd = h.cwd.get_or_insert_with(|| cwd_of(&h.path)).clone();
        let (repo, place) = repo_place(&cwd);
        let at: DateTime<Utc> = h.at.into();
        let mb = h.size as f64 / 1_048_576.0;
        let size = if mb >= 1.0 { format!("{mb:.1} MB") } else { format!("{} KB", h.size / 1024) };
        let line = format!(
            "{}  {}  {:>8}  {}  {}  {}",
            at.with_timezone(&bkk()).format("%Y-%m-%d %H:%M"),
            head(&sid_of(&h.path), 8),
            size,
            ljust(&head(&repo, 22), 22),
            ljust(&head(&place, 36), 36),
            head(&title_of(&h.path), 48)
        );
        if writeln!(std::io::stdout(), "{}", line.trim_end()).is_err() {
            return Ok(());
        }
    }
    println!("{total} sessions{}", if n > 0 && total > n { format!(" (newest {n}; --n 0 for all)") } else { String::new() });
    Ok(())
}

/// the first time written in a file (its first 64 KB)
fn first_ms(path: &Path) -> Option<i64> {
    let f = fs::File::open(path).ok()?;
    let mut buf = vec![];
    let _ = f.take(64 * 1024).read_to_end(&mut buf);
    buf.split(|&b| b == b'\n').find_map(|raw| serde_json::from_slice::<Value>(raw).ok().and_then(|v| ms_of(v.get("timestamp"))))
}

/// a session in one line pair: what the human first asked, how the agent last answered
fn brief(path: &Path) -> (String, String, Option<i64>) {
    let mut h = Session { cap: 512 * 1024, ..Session::new(path.to_path_buf(), false) };
    let _ = h.read();
    let turns = h.turns();
    let asked = pick(turns.clone(), Some("user"), true)
        .first()
        .or(turns.iter().find(|t| t.role == "user"))
        .map(|t| {
            let x = bare(&t.text);
            // a pasted brief: show its text, not the tag
            let x = x.strip_prefix("<pasted_content").and_then(|r| r.split_once('>')).map_or(x.as_str(), |(_, r)| r);
            head(&squash(x), 150)
        })
        .unwrap_or_default();
    let (z, _) = read_back(path, false, |s, _| s.turns().iter().any(|t| t.role == "assistant"));
    let last = z.last;
    let ended = z.turns().iter().rev().find(|t| t.role == "assistant").map(|t| head(&squash(&t.text), 150)).unwrap_or_default();
    (asked, ended, last)
}

fn hours(ms: i64) -> String {
    let h = ms as f64 / 3_600_000.0;
    if h >= 48.0 { format!("{:.1} days", h / 24.0) } else { format!("{h:.1} h") }
}

/// relic5 chain: the sessions before and after one in the same worktree (or repo), oldest first;
/// gaps longer than --gap-hours and sessions that ran side by side are marked
fn chain(mut a: Args) -> R<()> {
    let (before, after) = (a.num("--before", 3)?.max(0) as usize, a.num("--after", 3)?.max(0) as usize);
    let gap = a.opt("--gap-hours")?.map(|g| g.parse::<f64>().or_else(|_| fail(format!("relite: --gap-hours is a number, got '{g}'"), 2))).transpose()?.unwrap_or(6.0);
    let scope = a.opt("--scope")?.unwrap_or_else(|| "auto".into());
    let id = &a.rest(1, "relite chain <session> [--before 3] [--after 3] [--scope auto|worktree|repo] [--gap-hours 6]")?[0];
    let path = resolve(id)?;
    let cwd = cwd_of(&path);
    if cwd.is_empty() {
        return fail(format!("relite: {} has no cwd in its first 64 KB, so it has no worktree to follow\n  relite recap {id}", path.display()), 1);
    }
    let here: Vec<Hit> = scan(&Filter { words: vec![project_key(Path::new(&cwd)).to_lowercase()], ..Default::default() })
        .into_iter()
        .filter_map(|mut h| (h.cwd.get_or_insert_with(|| cwd_of(&h.path)).as_str() == cwd).then_some(h))
        .collect();
    let repo = repo_place(&cwd).0;
    let (what, mut list) = match scope.as_str() {
        "worktree" => ("worktree", here),
        "auto" if here.len() >= 2 => ("worktree", here),
        "auto" | "repo" => ("repo", scan(&Filter { oracle: Some(repo.clone()), ..Default::default() })),
        x => return fail(format!("relite: --scope is auto, worktree or repo, got '{x}'\n  relite chain {id} --scope repo"), 2),
    };
    let mut rows: Vec<(Option<i64>, PathBuf)> = list.drain(..).map(|h| (first_ms(&h.path), h.path)).collect();
    rows.sort_by_key(|r| r.0.unwrap_or(i64::MAX));
    let Some(at) = rows.iter().position(|r| r.1 == path) else {
        return fail(format!("relite: {} is not among the {what}'s sessions\n  relite chain {id} --scope worktree", sid_of(&path)), 1);
    };
    let (lo, hi) = (at.saturating_sub(before), (at + after + 1).min(rows.len()));
    println!("{} sessions in this {what} ({}), {} before and {} after {}\n", rows.len(), if what == "repo" { &repo } else { &cwd }, at - lo, hi - at - 1, head(&sid_of(&path), 8));
    let mut prev_last: Option<i64> = None;
    for (i, (first, p)) in rows[lo..hi].iter().enumerate() {
        let (asked, ended, last) = brief(p);
        if let (Some(pl), Some(f)) = (prev_last, *first) {
            if f < pl {
                println!("   ∥ started while the one above was still running");
            } else if (f - pl) as f64 > gap * 3_600_000.0 {
                println!("   ·· {} later ··", hours(f - pl));
            }
        }
        let me = lo + i == at;
        let (f, l) = (when(*first), when(last));
        let l = if f.get(..10) == l.get(..10) { l.get(11..).unwrap_or("").to_string() } else { l };
        println!("{} {f} .. {l}  {}  {}", if me { "▶" } else { " " }, head(&sid_of(p), 8), head(&title_of(p), 60));
        if what == "repo" {
            let c = cwd_of(p);
            let place = repo_place(&c).1;
            println!("      in: {}", if place.is_empty() { checkout_of(&c) } else { place });
        }
        if !asked.is_empty() {
            println!("      asked: {asked}");
        }
        if !ended.is_empty() {
            println!("      ended: {ended}");
        }
        prev_last = last.max(prev_last);
    }
    println!("\n  relite recap {}   (one of them in short)", head(&sid_of(&path), 8));
    Ok(())
}

/// the newest session file in a project folder other than `me` (by id or path) that has a turn in it and that no
/// other Claude Code is still running (`busy`: ids from running_elsewhere)
fn previous(dir: &Path, me: &str, me_path: &str, busy: &HashSet<String>) -> Option<PathBuf> {
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter(|p| p.display().to_string() != me_path && (me.is_empty() || !p.display().to_string().contains(me)))
        .filter(|p| !p.file_stem().is_some_and(|x| busy.contains(x.to_string_lossy().as_ref())))
        .filter_map(|p| Some((fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().take(5).map(|(_, p)| p).find(|p| {
        let typed = |s: &Session| !pick(s.turns(), Some("user"), true).is_empty();
        typed(&read_back(p, false, |s, _| typed(s)).0)
    })
}

/// Read a session from its end: the last TAIL_BYTES, then four times more each round, until `enough` holds, the whole
/// file is in, or MOST_BYTES. A byte window is not a turn window. On one real session, user and assistant text was
/// 0.6% of the bytes; hook_success lines (three per tool call), api-request-blob copies and inline screenshots were
/// the rest, so the last turns can sit any number of megabytes back. Returns the session, positioned at the end for
/// later reads, and the rows of the read that was kept.
fn read_back(path: &Path, sub: bool, enough: impl Fn(&Session, &[Row]) -> bool) -> (Session, Vec<Row>) {
    let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut back = TAIL_BYTES;
    loop {
        let mut s = Session { back, ..Session::new(path.to_path_buf(), sub) };
        let rows = s.read().unwrap_or_default();
        if back >= len || back >= MOST_BYTES || enough(&s, &rows) {
            return (s, rows);
        }
        back = (back * 4).min(MOST_BYTES);
    }
}

/// every live process and its parent, from one `ps`; empty when there is no ps
fn procs() -> HashMap<u32, u32> {
    let Ok(out) = std::process::Command::new("ps").args(["-A", "-o", "pid=,ppid="]).output() else {
        return HashMap::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
        })
        .collect()
}

/// the session ids in `files` (~/.claude/sessions/<pid>.json: {pid, sessionId, cwd, startedAt}) whose pid is alive
/// and is neither `me` nor an ancestor of it. The ancestor is this hook's own claude: after /clear its file may still
/// name the session just cleared, and that one is the previous session to show.
fn held_elsewhere(files: &[Value], live: &HashMap<u32, u32>, me: u32) -> HashSet<String> {
    let mut mine = HashSet::new();
    let mut p = me;
    while p > 1 && mine.insert(p) {
        p = live.get(&p).copied().unwrap_or(0);
    }
    files
        .iter()
        .filter(|v| v.get("pid").and_then(Value::as_u64).and_then(|x| u32::try_from(x).ok()).is_some_and(|pid| live.contains_key(&pid) && !mine.contains(&pid)))
        .map(|v| s(v.get("sessionId")).to_string())
        .filter(|id| !id.is_empty())
        .collect()
}

/// ~/.claude/sessions/<pid>.json, parsed
fn session_files(dir: &Path) -> Vec<Value> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_str(&fs::read_to_string(e.path()).ok()?).ok())
        .collect()
}

/// sessions another Claude Code on this machine is running now: `--last` must not call one of them "over"
fn running_elsewhere(dir: &Path) -> HashSet<String> {
    let files = session_files(dir);
    if files.is_empty() {
        return HashSet::new();
    }
    held_elsewhere(&files, &procs(), std::process::id())
}

/// the session ids held by `me`'s own Claude Code (an ancestor's sessions/<pid>.json): typed as `! relite last`
/// inside a session, "the last session" is the one before it
fn held_by_me(files: &[Value], live: &HashMap<u32, u32>, me: u32) -> HashSet<String> {
    let mut mine = HashSet::new();
    let mut p = me;
    while p > 1 && mine.insert(p) {
        p = live.get(&p).copied().unwrap_or(0);
    }
    files
        .iter()
        .filter(|v| v.get("pid").and_then(Value::as_u64).and_then(|x| u32::try_from(x).ok()).is_some_and(|pid| mine.contains(&pid)))
        .map(|v| s(v.get("sessionId")).to_string())
        .filter(|id| !id.is_empty())
        .collect()
}

/// `relite last`: the pick `hook --last` makes, printed by `tail`
fn last(a: Args) -> R<()> {
    let files = session_files(&root("RELITE_CLAUDE_SESSIONS", ".claude/sessions"));
    let (live, me) = (procs(), std::process::id());
    let skip: HashSet<String> = held_elsewhere(&files, &live, me).union(&held_by_me(&files, &live, me)).cloned().collect();
    let cwd = std::env::current_dir().unwrap_or_default();
    let dir = root("RELITE_CLAUDE", ".claude/projects").join(project_key(&cwd));
    let Some(p) = previous(&dir, "", "", &skip) else {
        return fail(format!("relite last: no earlier session with a typed turn in {} (running ones skipped)\n  relite ls --here", cwd.display()), 1);
    };
    eprintln!("relite last: {}  {}", sid_of(&p), p.display());
    let mut v = vec![p.display().to_string()];
    if !a.0.iter().any(|x| x == "--n") {
        v.extend(["--n".to_string(), "20".to_string()]);
    }
    v.extend(a.0);
    tail(Args(v))
}

/// a word as it sits in a JSONL line: inside a JSON string, so `"` and `\` come escaped (Thai is written as is)
fn needle(word: &str) -> regex::bytes::Regex {
    let j = serde_json::to_string(word).unwrap_or_default();
    let j = j.get(1..j.len().saturating_sub(1)).unwrap_or("");
    regex::bytes::RegexBuilder::new(&regex::escape(j)).case_insensitive(true).build().expect("an escaped literal compiles")
}

/// the lines of a file that hold every word. Read `chunk` bytes at a time, whole lines only (a line still cut waits for
/// the next read), each piece searched for the longest word; a line it is in is kept when the other words are in that
/// same line. There is no index: a file without the words costs one read of it, and that is all it costs.
fn lines_with_all(path: &Path, rx: &[regex::bytes::Regex], drive: usize, chunk: usize) -> Vec<Vec<u8>> {
    let mut out = vec![];
    let Ok(mut f) = fs::File::open(path) else { return out };
    // one buffer per file, no bigger than the file: a read fills it after the cut line kept from the
    // last read; it grows only for a line longer than it
    let size = f.metadata().map_or(chunk, |m| (m.len() as usize).saturating_add(1)).clamp(1, chunk.max(1));
    let (mut buf, mut have, mut eof) = (vec![0u8; size], 0usize, false);
    while !eof {
        if have == buf.len() {
            buf.resize(buf.len() * 2, 0);
        }
        match f.read(&mut buf[have..]) {
            Ok(0) | Err(_) => eof = true,
            Ok(k) => have += k,
        }
        let data = &buf[..have];
        // whole lines only, until the file ends (its last line may have no newline)
        let end = match data.iter().rposition(|&b| b == b'\n') {
            _ if eof => have,
            Some(i) => i + 1,
            None => continue,
        };
        let mut at = 0;
        while let Some(m) = rx[drive].find_at(&data[..end], at) {
            let start = data[at..m.start()].iter().rposition(|&b| b == b'\n').map_or(at, |i| at + i + 1);
            let stop = data[m.end()..end].iter().position(|&b| b == b'\n').map_or(end, |i| m.end() + i);
            let line = &data[start..stop];
            if rx.iter().enumerate().all(|(i, r)| i == drive || r.is_match(line)) {
                out.push(line.to_vec());
            }
            at = (stop + 1).min(end);
            if at >= end {
                break;
            }
        }
        buf.copy_within(end..have, 0);
        have -= end;
    }
    out
}

/// the turns of one file whose own text holds every word: only the lines that hold them all are parsed
fn turns_with_all(path: &Path, rx: &[regex::bytes::Regex], drive: usize, low: &[String], keep: &Keep<'_>, chunk: usize) -> Vec<Found> {
    let lines = lines_with_all(path, rx, drive, chunk);
    if lines.is_empty() {
        return vec![];
    }
    let mut s = Session::new(path.to_path_buf(), false);
    let mut src = Src { pos: 0, line: 0, buf: vec![], last_ms: None, session: String::new(), mid: false };
    for raw in &lines {
        if let Ok(v @ Value::Object(_)) = serde_json::from_slice::<Value>(raw) {
            s.take(&v, &mut src, path);
        }
    }
    if s.name.is_empty() {
        s.name = title_of(path);
    }
    let (name, mut once) = (label(&s), HashSet::new());
    // tool calls ride along as role "tool" (text = the whole call); `keep` drops them unless `find --tools`
    let mut rows = s.turns();
    rows.extend(s.tools.iter().map(|x| Row { text: call_text(&x.args, usize::MAX, usize::MAX), ..x.clone() }));
    keep(rows)
        .into_iter()
        .filter(|r| {
            let t = r.text.to_lowercase();
            low.iter().all(|w| t.contains(w.as_str()))
        })
        .filter(|r| once.insert(once_key(&s.sid, r)))
        .map(|r| Found { sid: s.sid.clone(), label: name.clone(), row: r })
        .collect()
}

/// which turns `relite find` shows (role, --human); shared by its threads
type Keep<'a> = dyn Fn(Vec<Row>) -> Vec<Row> + Sync + 'a;

/// a turn `relite find` found
pub struct Found {
    pub sid: String,
    pub label: String,
    pub row: Row,
}

/// how far back `relite find` went
#[derive(Default)]
pub struct Went {
    pub files: usize,
    pub bytes: u64,
    /// when the oldest file searched was last written
    pub back_to: Option<i64>,
}

/// relite find's core. `files` newest first: (path, last written ms, size). It goes back in time `batch` files at a
/// time, searched in parallel; only lines holding every word are parsed, and a turn counts when its own text holds
/// every word (case-blind). It stops once it has n turns and the next file was last written before the n-th newest of
/// them: no file written earlier can hold a newer turn. Returns the newest n, oldest first.
fn find_back(files: &[(PathBuf, i64, u64)], words: &[String], n: usize, keep: &Keep<'_>, chunk: usize, batch: usize, tick: &mut dyn FnMut(&Went)) -> (Vec<Found>, Went) {
    let rx: Vec<_> = words.iter().map(|w| needle(w)).collect();
    // the longest word drives the search: the longer, the fewer places it is
    let drive = (0..words.len()).max_by_key(|&i| words[i].len()).unwrap_or(0);
    let low: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let threads = std::thread::available_parallelism().map_or(4, |x| x.get()).clamp(1, 32);
    let (mut got, mut went, mut i) = (Vec::<Found>::new(), Went::default(), 0);
    while i < files.len() {
        if got.len() >= n {
            let mut t: Vec<i64> = got.iter().map(|f| f.row.ms.unwrap_or(0)).collect();
            t.sort_unstable_by(|a, b| b.cmp(a));
            if files[i].1 < t[n - 1] {
                break;
            }
        }
        let part = &files[i..(i + batch.max(1)).min(files.len())];
        let found: Vec<Vec<Found>> = std::thread::scope(|sc| {
            let (rx, low) = (&rx, &low);
            let hs: Vec<_> = (0..threads)
                .map(|t| {
                    sc.spawn(move || {
                        part.iter()
                            .enumerate()
                            .filter(|(j, _)| j % threads == t)
                            .map(|(j, f)| (j, turns_with_all(&f.0, rx, drive, low, keep, chunk)))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            let mut v: Vec<Vec<Found>> = (0..part.len()).map(|_| vec![]).collect();
            for h in hs {
                for (j, x) in h.join().unwrap_or_default() {
                    v[j] = x;
                }
            }
            v
        });
        for (f, hits) in part.iter().zip(found) {
            went.files += 1;
            went.bytes += f.2;
            went.back_to = Some(f.1);
            got.extend(hits);
        }
        tick(&went);
        i += part.len();
    }
    got.sort_by_key(|f| std::cmp::Reverse(f.row.ms.unwrap_or(0)));
    got.truncate(n);
    got.reverse();
    (got, went)
}

/// `width` characters of `text` from `before` characters ahead of the first place `word` is (case-blind), … where cut
fn around(text: &str, word: &str, before: usize, width: usize) -> String {
    let low = text.to_lowercase();
    let at = low.find(&word.to_lowercase()).map_or(0, |b| low[..b].chars().count());
    let chars: Vec<char> = text.chars().collect();
    let from = at.saturating_sub(before).min(chars.len());
    let to = (from + width).min(chars.len());
    let cut: String = chars[from..to].iter().collect();
    format!("{}{cut}{}", if from > 0 { "…" } else { "" }, if to < chars.len() { "…" } else { "" })
}

/// a tool call's text that runs `relite find` (or a built copy: `target/release/relite find`)
fn is_find_call(text: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || c == ';' || c == '&' || c == '|' || c == '(')
        .collect::<Vec<_>>()
        .windows(2)
        .any(|w| (w[0] == "relite" || w[0].ends_with("/relite")) && w[1] == "find")
}

/// `relite find WORDS`: the newest turns on this machine that hold every word, looked for from now back in time
fn find_cmd(mut a: Args) -> R<()> {
    let (human, full, me_too) = (a.flag("--human"), a.flag("--full"), a.flag("--self"));
    let role = a.opt("--role")?.filter(|r| !r.is_empty());
    // tool calls are searched with --tools, or when only they are asked for (--role tool)
    let tools = a.flag("--tools") || role.as_deref() == Some("tool");
    let n = a.num("--n", 20)?.max(1) as usize;
    let filter = Filter::from(&mut a)?;
    let usage = "relite find <words>... [--n 20] [--since 30d] [--role user|assistant|tool] [--tools] [--self] [--human] [--full] [--oracle NAME] [--path WORDS] [--here]";
    let words: Vec<String> = a.rest(1, usage)?.iter().flat_map(|w| w.split_whitespace()).map(String::from).collect();
    if words.is_empty() {
        return fail(format!("usage: {usage}"), 2);
    }
    // typed inside a session, that session is where the words were just said: leave it out (--self keeps it)
    let me = if me_too { HashSet::new() } else { held_by_me(&session_files(&root("RELITE_CLAUDE_SESSIONS", ".claude/sessions")), &procs(), std::process::id()) };
    let ms = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let files: Vec<(PathBuf, i64, u64)> = scan(&filter)
        .into_iter()
        .filter(|h| !h.path.file_stem().is_some_and(|x| me.contains(x.to_string_lossy().as_ref())))
        .map(|h| (h.path, ms(h.at), h.size))
        .collect();
    let gb = |b: u64| b as f64 / 1e9;
    let total: u64 = files.iter().map(|f| f.2).sum();
    let start = std::time::Instant::now();
    let live = std::io::IsTerminal::is_terminal(&std::io::stderr());
    let mut shown = start;
    let mut tick = |w: &Went| {
        if live && shown.elapsed().as_millis() >= 250 {
            shown = std::time::Instant::now();
            eprint!("\r\x1b[Kgoing back: {} · {} files · {:.1} of {:.1} GB", when(w.back_to), w.files, gb(w.bytes), gb(total));
        }
    };
    // a tool call that is itself a `relite find` is the search, not what it looks for (with --self the running one
    // would always be the newest hit)
    let keep = |rows: Vec<Row>| {
        let rows = rows.into_iter().filter(|r| r.role != "tool" || (tools && !is_find_call(&r.text))).collect();
        pick(rows, role.as_deref(), human)
    };
    let (got, went) = find_back(&files, &words, n, &keep, 8 << 20, 64, &mut tick);
    if live {
        eprint!("\r\x1b[K");
    }
    for f in &got {
        let body = squash(&f.row.text);
        let text = if full { body } else { around(&body, &words[0], 40, 160) };
        let who = if f.row.role == "tool" { format!("tool:{}", f.row.name) } else { f.row.role.clone() };
        println!("{} {} {} {} {text}", th(f.row.ms), head(&f.sid, 8), ljust(&head(&who, 9), 9), ljust(&head(&f.label, 24), 24));
    }
    let q = words.iter().map(|w| shell_word(w)).collect::<Vec<_>>().join(" ");
    // the flags that change what counts as a hit go along in the hints
    let q = [q, if tools { " --tools".into() } else { String::new() }, if me_too { " --self".into() } else { String::new() },
        role.as_deref().map(|r| format!(" --role {r}")).unwrap_or_default()].concat();
    let secs = start.elapsed().as_secs_f64();
    let skipped = if me.is_empty() { "" } else { "; the session it was typed in is left out" };
    if got.is_empty() {
        let next = if words.len() > 1 { format!("relite find {}", shell_word(&words[0])) } else { format!("relite find {q} --human") };
        return fail(
            format!("relite find: no turn holds {q} in {} session files ({:.1} GB, {secs:.1} s){skipped}\n  {next}", went.files, gb(went.bytes)),
            1,
        );
    }
    let mut seen = HashSet::new();
    let sids: Vec<&str> = got.iter().rev().map(|f| f.sid.as_str()).filter(|s| seen.insert(*s)).collect();
    eprintln!(
        "relite find: {} turn{} in {} session{}; went back to {}: {} of {} session files ({:.1} of {:.1} GB) in {secs:.1} s{skipped}",
        got.len(), if got.len() == 1 { "" } else { "s" }, sids.len(), if sids.len() == 1 { "" } else { "s" }, when(went.back_to), went.files, files.len(), gb(went.bytes), gb(total)
    );
    if got.len() >= n && went.files < files.len() {
        eprintln!("  further back: relite find {q} --n {}", n * 3);
    }
    eprintln!("  read one:     relite tail {} --human", head(sids[0], 8));
    Ok(())
}

/// PreCompact: what the summary should spend its words on, since `relite hook` puts up to 2n turns back verbatim
fn precompact(n: usize) -> String {
    format!(
        "After this compaction a SessionStart hook (relite hook) puts up to the last {} turns back word for word, \
so do not spend the summary quoting the recent conversation. Spend it on what those turns will not carry: \
every open task and what is left of it; each decision with its reason; the user's rules and corrections, in their words; \
exact file paths, commit ids, branch, PR and issue numbers; commands that worked and errors that are still open; \
anything the user asked not to do.",
        n * 2
    )
}

/// A Claude Code hook: reads the hook's JSON on stdin and prints a session's last turns as
/// hookSpecificOutput.additionalContext. SessionStart "compact": the turns the summary squeezed come back word for
/// word. SessionStart "startup|clear" with --last: the previous session's. PreCompact: instructions for the summary.
/// Never fails the session: any problem prints nothing and exits 0.
fn hook(mut a: Args) -> R<()> {
    let n = a.num("--n", 10)?.max(1) as usize;
    let max = a.num("--max", 9000)?.clamp(1000, 9800) as usize;
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let v: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
    let event = s(v.get("hook_event_name"));
    let event = if event.is_empty() { "SessionStart" } else { event };
    if event == "PreCompact" {
        // stdout becomes instructions for the summary; the turns themselves come back through SessionStart compact
        println!("{}", precompact(n));
        return Ok(());
    }
    let last = a.flag("--last");
    let path = s(v.get("transcript_path"));
    let path = if last {
        // a new session: the newest other session in this folder, whose words the new one never saw
        let cwd = s(v.get("cwd"));
        let cwd = if cwd.is_empty() { std::env::current_dir().unwrap_or_default() } else { PathBuf::from(cwd) };
        let busy = running_elsewhere(&root("RELITE_CLAUDE_SESSIONS", ".claude/sessions"));
        previous(&root("RELITE_CLAUDE", ".claude/projects").join(project_key(&cwd)), s(v.get("session_id")), path, &busy)
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    } else if path.is_empty() {
        match a.0.first() {
            Some(id) => resolve(id).map(|p| p.display().to_string()).unwrap_or_default(),
            None => String::new(),
        }
    } else {
        path.to_string()
    };
    if path.is_empty() || !Path::new(&path).is_file() {
        return Ok(());
    }
    // from the end, grown until n * 2 distinct turns are in: an 849 MB transcript is still read in under a second
    let distinct = |s: &Session| {
        let mut seen = HashSet::new();
        pick(s.turns(), None, true).into_iter().filter(|t| seen.insert(once_key(&s.sid, t))).count()
    };
    let (ss, _) = read_back(Path::new(&path), false, |s, _| distinct(s) >= n * 2);
    let mut seen = HashSet::new();
    let ended = ss.turns().last().and_then(|t| t.ms);
    let turns: Vec<Row> = pick(ss.turns(), None, true).into_iter().filter(|t| seen.insert(once_key(&ss.sid, t))).collect();
    let host = hostname();
    // the newest turns that fit, oldest first, as `relite tail` prints them; a long one is cut, its full text one command away
    let mut picked: Vec<String> = vec![];
    let mut used = 0;
    for t in turns.iter().rev().take(n * 2) {
        let cap = if t.role == "user" { 1500 } else { 1000 };
        let body = squash(&t.text);
        let more = if body.chars().count() > cap { " …" } else { "" };
        let line = format!("{} {}{more}", tail_head(&host, &ss, t), head(&body, cap));
        if used + line.len() > max {
            break;
        }
        used += line.len() + 1;
        picked.push(line);
    }
    if picked.is_empty() {
        return Ok(());
    }
    picked.reverse();
    let id8 = head(&ss.sid, 8);
    let ctx = if last {
        format!(
            "relite: the last {} turns of the previous session in this folder, {} (ended {}), word for word from {}, printed as `relite tail {id8} --human` prints them. This is a new session; that one is over. Long turns are cut at …; the full text: relite tail {id8} --n 40 --full --human\n\n{}",
            picked.len(), ss.sid, when(ended), path, picked.join("\n")
        )
    } else { format!(
        "relite: the last {} turns of session {} before compaction, word for word from {} (the summary above is a paraphrase; these are the exact words), printed as `relite tail {id8} --human` prints them. Long turns are cut at …; the full text: relite tail {id8} --n 40 --full --human\n\n{}",
        picked.len(), ss.sid, path, picked.join("\n")
    ) };
    println!("{}", json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": ctx}}));
    Ok(())
}

fn where_(a: Args) -> R<()> {
    let p = resolve(&a.rest(1, "relite where <session>")?[0])?;
    println!("{}  {}", sid_of(&p), p.display());
    Ok(())
}

fn main() {
    // `relite conversation x | head`: the reader went away, which is not an error
    let quiet = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if info.to_string().contains("Broken pipe") {
            std::process::exit(0);
        }
        quiet(info)
    }));
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = argv.first().map(String::as_str) else {
        println!("{HELP}");
        return;
    };
    let a = Args(argv[1..].to_vec());
    let r = match cmd {
        "-h" | "--help" | "help" => {
            println!("{HELP}");
            Ok(())
        }
        "tail" => tail(a),
        "conversation" => conversation(a),
        "recap" => recap(a),
        "handoff" => handoff(a),
        "show" => show(a),
        "sessions" | "ls" => sessions(a),
        "where" => where_(a),
        "chain" => chain(a),
        "hook" => hook(a),
        "last" => last(a),
        "find" => find_cmd(a),
        x => fail(format!("relite: unknown command '{x}' (sessions, tail, last, find, chain, conversation, recap, handoff, show, where)\n  relite --help"), 2),
    };
    if let Err(Fail(msg, code)) = r {
        eprintln!("{msg}");
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests;
