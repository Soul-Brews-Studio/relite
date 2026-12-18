//! Tests on hand-written fixtures (fixtures/): never copied from a real transcript.
use super::*;

const MAIN: &str = "aaaaaaaa-1111-1111-1111-111111111111";

fn fx(p: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(p)
}
fn find(ident: &str) -> R<PathBuf> {
    resolve_in(ident, &fx("claude"), &fx("codex"))
}
fn open(ident: &str, sub: bool) -> Session {
    let mut s = Session::new(find(ident).ok().unwrap(), sub);
    s.read().unwrap();
    s
}
fn roles(t: &[Row]) -> Vec<String> {
    t.iter().map(|r| format!("{}:{}", r.role, r.text)).collect()
}

#[test]
fn resolves_full_id_prefix_and_path() {
    let p = find(MAIN).ok().unwrap();
    assert!(p.ends_with(format!("-proj-demo/{MAIN}.jsonl")));
    assert_eq!(find("aaaaaaaa-1111").ok().unwrap(), p);
    assert_eq!(find(&p.display().to_string()).ok().unwrap(), p);
    let codex = find("cccccccc").ok().unwrap();
    assert!(codex.to_string_lossy().contains("rollout-"));
}

#[test]
fn a_colliding_prefix_exits_2_with_every_candidate() {
    let Err(Fail(msg, code)) = find("aaaaaaaa") else { panic!("must not pick one") };
    assert_eq!(code, 2);
    assert!(msg.contains("aaaaaaaa-1111") && msg.contains("aaaaaaaa-2222"), "{msg}");
    let Err(Fail(_, code)) = find("ffffffff") else { panic!() };
    assert_eq!(code, 1);
}

#[test]
fn conversation_turns_follow_the_relic5_pipeline() {
    let s = open(MAIN, true);
    assert_eq!(s.name, "demo session");
    assert_eq!(s.repo(), "-proj-demo");
    assert_eq!(
        roles(&s.turns()),
        [
            "user:fix the bug please",       // system-reminder stripped; the undated blob copy folded away
            "assistant:Looking.",
            "assistant:subagent report",     // a subagent line carries the parent's sessionId
            "user:/goal ship it",            // slash command -> "/x args"; task-notification dropped
            "user:[from pulse] status?",
            "assistant:Done.",               // written twice at one ts: one row; "Idle." dropped; half line unread
        ]
    );
    assert_eq!(open(MAIN, false).turns().len(), 5);
}

#[test]
fn an_undated_line_takes_the_last_time() {
    let s = open(MAIN, false);
    let blob = s.msgs.iter().find(|r| r.line == 6).expect("the blob line is a row before folding");
    assert_eq!(th(blob.ms), "2026-12-01T08:00"); // 01:00:06Z, the line before it, in Bangkok time
}

#[test]
fn role_and_human_filters() {
    let t = open(MAIN, true).turns();
    assert_eq!(pick(t.clone(), Some("user"), false).len(), 3);
    assert_eq!(pick(t.clone(), Some("assistant"), false).len(), 3);
    assert_eq!(pick(t, Some("user"), true).len(), 2);
}

#[test]
fn a_resumed_file_leaves_out_the_lines_of_the_session_it_came_from() {
    assert_eq!(roles(&open("bbbbbbbb", true).turns()), ["user:resumed: new work"]);
}

#[test]
fn codex_rollout() {
    let s = open("cccccccc", true);
    assert_eq!(roles(&s.turns()), ["user:hello codex", "assistant:hi there"]);
    assert_eq!(s.tools.len(), 1);
    assert_eq!(s.tools[0].name, "shell");
    assert_eq!(s.repo(), "acme/gadget");
}

#[test]
fn tools_and_files_edited() {
    let s = open(MAIN, true);
    let names: Vec<&str> = s.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["Bash", "Edit"]);
    assert_eq!(call_line(&s.tools[0].args), "list files · ls -la");
    assert_eq!(call_line(&s.tools[1].args), "/src/a.txt");
}

#[test]
fn follow_reads_only_what_was_appended() {
    let dir = std::env::temp_dir().join(format!("relite-test-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join(format!("{MAIN}.jsonl"));
    fs::copy(find(MAIN).ok().unwrap(), &p).unwrap();
    let mut s = Session::new(p.clone(), false);
    assert_eq!(s.read().unwrap().len(), 6); // the half-written last line is not read yet
    let mut f = fs::OpenOptions::new().append(true).open(&p).unwrap();
    f.write_all(b"ten\"}}\n").unwrap();
    let rows = s.read().unwrap();
    assert_eq!(roles(&rows), ["user:half a line still being written"]);
    assert!(s.read().unwrap().is_empty());
    fs::remove_file(&p).unwrap();
    fs::remove_dir(&dir).unwrap();
}

#[test]
fn clean_rules() {
    assert_eq!(clean("<system-reminder>only</system-reminder>"), None);
    assert_eq!(clean("hi <system-reminder>never closed").as_deref(), Some("hi"));
    assert_eq!(clean("<command-name>/clear</command-name>"), None);
    assert_eq!(clean("<local-command-stdout>x</local-command-stdout>"), None);
    assert_eq!(clean("Stop hook feedback: no"), None);
    assert_eq!(clean("\u{200B}"), None);
    assert_eq!(clean("  keep me  ").as_deref(), Some("keep me"));
}

#[test]
fn fold_keeps_the_first_copy_within_30_minutes_only() {
    let r = |ms: i64, t: &str| Row { role: "user".into(), ms: Some(ms), text: t.into(), name: String::new(), args: Value::Null, line: 0, path: String::new() };
    let t = fold_repeats(vec![r(0, "Go"), r(60_000, "go"), r(4_000_000, "go")]);
    assert_eq!(t.len(), 2);
}

#[test]
fn project_key_encodes_like_claude_code() {
    assert_eq!(project_key(Path::new("/opt/Code/github.com/a/b")), "-opt-Code-github-com-a-b");
}

#[test]
fn title_from_the_tail_of_the_file() {
    assert_eq!(title_of(&find(MAIN).ok().unwrap()), "demo session");
}

#[test]
fn repo_and_place_from_a_cwd() {
    assert_eq!(repo_place("/opt/Code/github.com/laris-co/neo-oracle/wt/relite-x"), ("neo-oracle".into(), "wt/relite-x".into()));
    assert_eq!(repo_place("/opt/Code/github.com/nat/purrbot"), ("purrbot".into(), "".into()));
    assert_eq!(repo_place("/tmp/scratch"), ("scratch".into(), "".into()));
    assert!(is_oracle("neo-oracle", "neo") && is_oracle("purrbot", "purrbot") && !is_oracle("neo-oracle", "ne"));
}

#[test]
fn cwd_from_the_head_of_the_file() {
    assert_eq!(cwd_of(&find(MAIN).ok().unwrap()), "/src/github.com/acme/widget");
    assert_eq!(cwd_of(&find("cccccccc").ok().unwrap()), "/src/github.com/acme/gadget");
}

#[test]
fn checkouts_outside_github_com() {
    assert_eq!(repo_place("/Users/x/.herdr/worktrees/neo-oracle/worktree-a"), ("neo-oracle".into(), "worktree-a".into()));
    assert_eq!(checkout_of("/Users/x/.herdr/worktrees/neo-oracle/worktree-a"), "/Users/x/.herdr/worktrees/neo-oracle");
    assert_eq!(checkout_of("/opt/Code/github.com/laris-co/neo-oracle/wt/a/b"), "/opt/Code/github.com/laris-co/neo-oracle");
    assert_eq!(checkout_of("/opt/Code/github.com/laris-co/neo-oracle"), "/opt/Code/github.com/laris-co/neo-oracle");
}

#[test]
fn human_takes_off_the_mid_turn_wrapper() {
    let w = "The user sent a new message while you were working:\nfix the tail\n\nThis is how Claude Code surfaces messages the user sends mid-turn — within the running turn, rather than as a separate conversation turn. Address the message above as you continue this turn.";
    assert_eq!(bare(w), "fix the tail");
    assert_eq!(bare("plain words"), "plain words");
    let row = |text: &str| Row { role: "user".into(), ms: None, text: text.into(), name: String::new(), args: Value::Null, line: 1, path: String::new() };
    let agent = "The user sent a new message while you were working:\n[from lead] go";
    let kept = pick(vec![row(w), row(agent)], None, true);
    assert_eq!(roles(&kept), ["user:fix the tail"]); // the wrapped agent message is agent traffic once unwrapped
    assert_eq!(pick(vec![row(w)], None, false)[0].text, w); // without --human the text is relic5's
}

#[test]
fn durations() {
    assert_eq!(dur_ms("30m").ok(), Some(1_800_000));
    assert_eq!(dur_ms("2h").ok(), Some(7_200_000));
    assert_eq!(dur_ms("1d").ok(), Some(86_400_000));
    assert_eq!(dur_ms("3").ok(), Some(10_800_000));
    assert!(dur_ms("2y").is_err());
    assert!(dur_ms("soon").is_err());
}

#[test]
fn back_reads_the_end_and_cap_the_start() {
    let p = find(MAIN).ok().unwrap();
    let mut whole = Session::new(p.clone(), false);
    let all = whole.read().unwrap();
    let mut end = Session { back: 600, ..Session::new(p.clone(), false) };
    let tail = end.read().unwrap();
    assert!(!tail.is_empty() && tail.len() < all.len());
    assert_eq!(roles(&tail), roles(&all[all.len() - tail.len()..])); // the end, in order, no torn first line
    let mut start = Session { cap: 900, ..Session::new(p, false) };
    let head_rows = start.read().unwrap();
    assert!(!head_rows.is_empty() && head_rows.len() < all.len());
    assert_eq!(roles(&head_rows), roles(&all[..head_rows.len()]));
}

#[test]
fn a_reply_copied_later_is_shown_once() {
    // Claude Code's api-request-blob copy of an earlier reply has no time, so it lands at a later one
    let row = |role: &str, ms: i64, text: &str| Row {
        role: role.into(), ms: Some(ms), text: text.into(), name: String::new(), args: Value::Null, line: 0, path: String::new(),
    };
    let a = row("assistant", 1_000, "Added --group.\n  one line per checkout");
    let b = row("assistant", 9_000_000, "Added --group. one line per checkout");
    assert_eq!(once_key("s", &a), once_key("s", &b));
    assert_ne!(once_key("s", &a), once_key("t", &b));
    assert_ne!(once_key("s", &a), once_key("s", &row("assistant", 1_000, "something else")));
}

#[test]
fn previous_is_the_newest_other_session_with_a_turn() {
    let dir = fx("claude").join("-proj-demo");
    let none = HashSet::new();
    let p = previous(&dir, "", "", &none).expect("a session");
    assert!(p.starts_with(&dir));
    // the session itself is never its own previous one
    let me = sid_of(&p);
    assert_ne!(previous(&dir, &me, "", &none).map(|q| sid_of(&q)), Some(me.clone()));
    // nor one another Claude Code is still running: the next newest is picked instead
    let busy = HashSet::from([me.clone()]);
    let q = previous(&dir, "", "", &busy).expect("the next newest session");
    assert_ne!(sid_of(&q), me);
}

/// A synthetic session under target/ (never from a real transcript): `pairs` typed turns, each answered, each pair
/// followed by `filler` bytes of hook_success lines, which are not turns. Real ones are ~3.9 KB, three per tool call.
fn far_session(name: &str, id: &str, pairs: usize, filler: usize) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-fixtures").join(name);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{id}.jsonl"));
    let mut f = std::io::BufWriter::new(fs::File::create(&path).unwrap());
    let blob = "x".repeat(100_000);
    for i in 0..pairs {
        let ts = |s: usize| format!("2026-12-04T{:02}:{:02}:{:02}.000Z", i / 60, i % 60, s);
        writeln!(f, "{}", json!({"type": "user", "timestamp": ts(0), "sessionId": id, "message": {"role": "user", "content": format!("ask {i}")}})).unwrap();
        writeln!(f, "{}", json!({"type": "assistant", "timestamp": ts(1), "sessionId": id,
            "message": {"role": "assistant", "content": [{"type": "text", "text": format!("answer {i}")}]}})).unwrap();
        for _ in 0..filler / blob.len() {
            writeln!(f, "{}", json!({"type": "attachment", "timestamp": ts(2), "sessionId": id,
                "attachment": {"type": "hook_success", "hookEvent": "PostToolUse", "stdout": blob}})).unwrap();
        }
    }
    path
}

#[test]
fn previous_finds_a_human_turn_far_from_the_end() {
    // one typed turn, then 12 MB that is not a turn: past tail's 2 MB and past the 8 MB the hook once read
    let p = far_session("-proj-far", "dddddddd-4444-4444-4444-444444444444", 1, 12_000_000);
    let p = previous(p.parent().unwrap(), "", "", &HashSet::new()).expect("the typed turn is 12 MB back, still found");
    assert_eq!(sid_of(&p), "dddddddd-4444-4444-4444-444444444444");
}

#[test]
fn read_back_grows_until_the_turns_are_in_and_stops_there() {
    // 12 pairs, 0.9 MB apart: the last 20 turns span ~9 MB, more than any fixed window relite used
    let p = far_session("-proj-spread", "eeeeeeee-5555-5555-5555-555555555555", 12, 900_000);
    let mut fixed = Session { back: 8 * 1024 * 1024, ..Session::new(p.clone(), false) };
    fixed.read().unwrap();
    assert!(fixed.turns().len() < 20, "a fixed 8 MB window misses some: {}", fixed.turns().len());
    let (s, _) = read_back(&p, false, |s, _| s.turns().len() >= 20);
    assert!(s.turns().len() >= 20, "{}", s.turns().len());
    assert_eq!(s.turns().last().map(|t| t.text.clone()), Some("answer 11".to_string()));
    // and it stops as soon as it has enough: one turn needs one 2 MB read, not the whole 11 MB
    let (one, _) = read_back(&p, false, |s, _| !s.turns().is_empty());
    assert!(!one.turns().is_empty() && one.turns().len() < 24, "{}", one.turns().len());
}

#[test]
fn the_all_session_tail_merges_the_true_newest_rows() {
    // a busy session whose last 20 turns span ~5 MB, and a quiet one that is older: the newest 20 rows over both
    // are all the busy one's, and 2 MB windows alone would have let the quiet one's rows in
    let busy = far_session("-proj-busy", "ffffffff-6666-6666-6666-666666666666", 30, 500_000);
    let quiet = far_session("-proj-quiet", "abababab-7777-7777-7777-777777777777", 3, 0);
    let shown = |_: &Session, rows: &[Row]| -> Vec<Row> { rows.to_vec() };
    let newest = |grown: &[(Session, Vec<Row>)]| -> Vec<String> {
        let mut all: Vec<&Row> = grown.iter().flat_map(|(_, r)| r).collect();
        all.sort_by_key(|r| r.ms);
        all[all.len().saturating_sub(20)..].iter().map(|r| r.text.clone()).collect()
    };
    let grown = grow_together(&[busy.clone(), quiet.clone()], false, 20, None, &shown);
    let want: Vec<String> = (20..30).flat_map(|i| [format!("ask {i}"), format!("answer {i}")]).collect();
    assert_eq!(newest(&grown), want);
    // what one fixed 2 MB window per file gave: the quiet session's older rows slip into the newest 20
    let fixed: Vec<(Session, Vec<Row>)> = [busy, quiet]
        .iter()
        .map(|p| {
            let mut s = Session { back: TAIL_BYTES, ..Session::new(p.clone(), false) };
            let rows = s.read().unwrap();
            (s, rows)
        })
        .collect();
    assert_ne!(newest(&fixed), want);
}

#[test]
fn a_session_held_by_a_live_claude_elsewhere_is_busy() {
    // pid -> parent: 50 herdr; 60 this hook's own claude; 61 sh; 62 the hook; 70 another claude
    let live = HashMap::from([(1, 0), (50, 1), (60, 50), (61, 60), (62, 61), (70, 50)]);
    let files = [
        json!({"pid": 60, "sessionId": "mine-before-clear"}),
        json!({"pid": 70, "sessionId": "other-running"}),
        json!({"pid": 80, "sessionId": "ended"}),
        json!({"pid": 70}),
    ];
    assert_eq!(held_elsewhere(&files, &live, 62), HashSet::from(["other-running".to_string()]));
}

#[test]
fn relite_last_typed_inside_a_session_skips_that_session() {
    // the same tree: `! relite last` (62) runs under claude 60; 70 is another claude
    let live = HashMap::from([(1, 0), (50, 1), (60, 50), (61, 60), (62, 61), (70, 50)]);
    let files = [
        json!({"pid": 60, "sessionId": "this-one"}),
        json!({"pid": 70, "sessionId": "other-running"}),
        json!({"pid": 80, "sessionId": "ended"}),
    ];
    assert_eq!(held_by_me(&files, &live, 62), HashSet::from(["this-one".to_string()]));
    // outside any claude, nothing is its own
    assert!(held_by_me(&files, &live, 50).is_empty());
}

#[test]
fn liveness_comes_from_the_real_process_table() {
    let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("sleep");
    let (me, kid) = (std::process::id(), child.id());
    let files = [json!({"pid": kid, "sessionId": "child"}), json!({"pid": me, "sessionId": "me"})];
    // a live child is someone else; this process (and its ancestors) never is
    assert_eq!(held_elsewhere(&files, &procs(), me), HashSet::from(["child".to_string()]));
    child.kill().ok();
    child.wait().ok();
    // once it has exited, its session is no longer held
    assert!(held_elsewhere(&files, &procs(), me).is_empty());
}

#[test]
fn precompact_text_fits_and_names_the_hook() {
    let t = precompact(10);
    assert!(t.len() < 10_000 && t.contains("relite hook"));
    // the hook prints up to 2n rows, and the text says so
    assert!(t.contains("up to the last 20 turns"), "{t}");
    assert!(precompact(5).contains("up to the last 10 turns"));
}

fn turns_file(name: &str, id: &str, turns: &[(&str, &str, &str)], noise: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-fixtures").join(name);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{id}.jsonl"));
    let mut f = fs::File::create(&path).unwrap();
    for (ts, role, text) in turns {
        let line = if *role == "user" {
            json!({"type": "user", "timestamp": ts, "sessionId": id, "message": {"role": "user", "content": text}})
        } else {
            json!({"type": "assistant", "timestamp": ts, "sessionId": id, "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}})
        };
        writeln!(f, "{line}").unwrap();
    }
    if !noise.is_empty() {
        writeln!(f, "{}", json!({"type": "attachment", "timestamp": turns[0].0, "sessionId": id,
            "attachment": {"type": "hook_success", "hookEvent": "PostToolUse", "stdout": noise}})).unwrap();
    }
    path
}
fn at(ts: &str) -> i64 {
    ms_of(Some(&json!(ts))).unwrap()
}
fn texts(got: &[Found]) -> Vec<&str> {
    got.iter().map(|f| f.row.text.as_str()).collect()
}

#[test]
fn lines_with_all_sees_words_cut_by_a_read_in_any_case_and_inside_json_escapes() {
    let p = turns_file("-proj-find-bytes", "f1f1f1f1-6666-6666-6666-666666666666",
        &[("2026-12-01T00:00:00.000Z", "user", "ถอดเสียง on the ANE with WhisperKit, say \"hi\""), ("2026-12-01T00:01:00.000Z", "assistant", "parakeet")], "");
    let rx = |ws: &[&str]| ws.iter().map(|w| needle(w)).collect::<Vec<_>>();
    // 1-, 3- and 7-byte reads cut every word somewhere, Thai (3 bytes a letter) included
    for chunk in [1, 3, 7, 8 << 20] {
        assert_eq!(lines_with_all(&p, &rx(&["whisperkit", "ane", "ถอดเสียง", "say \"hi\""]), 2, chunk).len(), 1, "chunk {chunk}");
        // both words are in the file, never in one line
        assert!(lines_with_all(&p, &rx(&["whisperkit", "parakeet"]), 0, chunk).is_empty(), "chunk {chunk}");
    }
}

#[test]
fn find_goes_back_only_as_far_as_it_must() {
    let a = turns_file("-proj-find-a", "a0a0a0a0-7777-7777-7777-777777777777", &[("2026-12-03T00:00:00.000Z", "user", "the ANE run")], "");
    let b = turns_file("-proj-find-b", "b0b0b0b0-7777-7777-7777-777777777777", &[("2026-12-02T00:00:00.000Z", "assistant", "ANE again")], "");
    let c = turns_file("-proj-find-c", "c0c0c0c0-7777-7777-7777-777777777777", &[("2026-12-01T00:00:00.000Z", "user", "ane first")], "");
    // newest first, each last written an hour after its turn
    let files = vec![(a, at("2026-12-03T01:00:00.000Z"), 1), (b, at("2026-12-02T01:00:00.000Z"), 1), (c, at("2026-12-01T01:00:00.000Z"), 1)];
    let keep = |r: Vec<Row>| pick(r, None, false);
    let words = vec!["ane".to_string()];
    // n = 1: b was last written before a's turn, so it cannot hold a newer one and is never opened
    let (got, went) = find_back(&files, &words, 1, &keep, 8 << 20, 1, &mut |_| {});
    assert_eq!((texts(&got), went.files), (vec!["the ANE run"], 1));
    let (got, went) = find_back(&files, &words, 2, &keep, 8 << 20, 1, &mut |_| {});
    assert_eq!((texts(&got), went.files), (vec!["ANE again", "the ANE run"], 2)); // oldest first, like tail
    // fewer turns than n: it goes all the way back
    let (got, went) = find_back(&files, &words, 10, &keep, 8 << 20, 1, &mut |_| {});
    assert_eq!((got.len(), went.files), (3, 3));
}

#[test]
fn a_find_hit_is_one_turn_holding_every_word_not_bytes_elsewhere() {
    let p = turns_file("-proj-find-turn", "d0d0d0d0-8888-8888-8888-888888888888",
        &[("2026-12-01T00:00:00.000Z", "user", "make the ANE fast"), ("2026-12-01T00:01:00.000Z", "assistant", "WhisperKit is slow")],
        "WhisperKit on the ANE");
    let files = vec![(p, at("2026-12-01T01:00:00.000Z"), 1)];
    let keep = |r: Vec<Row>| pick(r, None, false);
    let w = |ws: &[&str]| ws.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    // the file holds both words (a hook's output has them together), but no one turn does
    assert!(find_back(&files, &w(&["whisperkit", "ane"]), 5, &keep, 8 << 20, 1, &mut |_| {}).0.is_empty());
    let (got, _) = find_back(&files, &w(&["ane", "FAST"]), 5, &keep, 8 << 20, 1, &mut |_| {});
    assert_eq!(texts(&got), ["make the ANE fast"]);
    assert_eq!(around("a long line that says make the ANE fast and more", "ane", 4, 7), "…the ANE…");
}

#[test]
fn find_tools_matches_a_whole_tool_call_only_when_asked() {
    let id = "e0e0e0e0-9999-9999-9999-999999999999";
    let p = turns_file("-proj-find-tools", id, &[("2026-12-01T00:00:00.000Z", "user", "start the worker")], "");
    // a Bash call whose words sit past char 600 of its command
    let cmd = format!("{}herdr pane run \"$PANE\" claude", "x ".repeat(400));
    let call = json!({"type": "assistant", "timestamp": "2026-12-01T00:01:00.000Z", "sessionId": id, "message": {"role": "assistant",
        "content": [{"type": "tool_use", "name": "Bash", "input": {"command": cmd, "description": "spawn"}}]}});
    writeln!(fs::OpenOptions::new().append(true).open(&p).unwrap(), "{call}").unwrap();
    let files = vec![(p, at("2026-12-01T01:00:00.000Z"), 1)];
    let w = |ws: &[&str]| ws.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let prose = |r: Vec<Row>| pick(r.into_iter().filter(|r| r.role != "tool").collect(), None, false);
    let tools = |r: Vec<Row>| pick(r, None, false);
    let only = |r: Vec<Row>| pick(r, Some("tool"), false);
    let words = w(&["pane", "run", "claude"]);
    assert!(find_back(&files, &words, 5, &prose, 8 << 20, 1, &mut |_| {}).0.is_empty(), "without --tools a call is not a hit");
    let (got, _) = find_back(&files, &words, 5, &tools, 8 << 20, 1, &mut |_| {});
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].row.role.as_str(), got[0].row.name.as_str()), ("tool", "Bash"));
    assert!(got[0].row.text.starts_with("spawn · ") && got[0].row.text.ends_with("claude"), "the whole command, not cut at 600");
    assert!(find_back(&files, &w(&["worker"]), 5, &only, 8 << 20, 1, &mut |_| {}).0.is_empty(), "--role tool leaves the prose out");
}

#[test]
fn a_relite_find_call_is_never_its_own_hit() {
    assert!(is_find_call("search · relite find pane run --tools --self"));
    assert!(is_find_call("cd x && ./target/release/relite find a b"));
    assert!(!is_find_call("herdr pane run \"$PANE\" claude"));
    assert!(!is_find_call("relite tail 75399327 --human; echo find"));
}
